//! Sidebar USAGE section: subscription limits for every connected account (Claude, OpenAI,
//! ...) with time until each window resets.
//!
//! Data comes from `jcode usage --json` (the same report as jcode's `/usage`), run on a
//! background thread every few minutes and shared by all windows. The last report is
//! cached on disk so a new window shows usage immediately. Reset countdowns are computed
//! from `resets_at` at draw time, so they tick without refetching.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::event::{EventProxy, EventType};

/// How often to refetch while jcode+ is running.
const REFRESH: Duration = Duration::from_secs(5 * 60);
/// Retry sooner after a failed fetch.
const RETRY: Duration = Duration::from_secs(60);
/// Give up on a hung `jcode usage`.
const FETCH_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Limit {
    pub name: String,
    pub usage_percent: f32,
    #[serde(default)]
    pub resets_at: Option<String>,
    #[serde(default)]
    pub reset_in: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ProviderUsage {
    pub provider_name: String,
    #[serde(default)]
    pub limits: Vec<Limit>,
    #[serde(default)]
    pub extra_info: Vec<(String, String)>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageReport {
    #[serde(default)]
    pub providers: Vec<ProviderUsage>,
}

/// Cached report plus when it was fetched (unix seconds).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DiskCache {
    fetched_unix: u64,
    report: UsageReport,
}

#[derive(Default)]
struct State {
    report: Option<Arc<UsageReport>>,
    fetched_unix: u64,
    error: Option<String>,
    in_flight: bool,
    next_fetch: Option<Instant>,
    generation: u64,
    waiters: Vec<EventProxy>,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(load_disk())).lock().unwrap_or_else(|e| e.into_inner())
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("jcode-plus").join("usage_cache.json")
}

fn load_disk() -> State {
    let cached: Option<DiskCache> =
        std::fs::read(cache_path()).ok().and_then(|b| serde_json::from_slice(&b).ok());
    match cached {
        Some(c) => State {
            report: Some(Arc::new(c.report)),
            fetched_unix: c.fetched_unix,
            generation: 1,
            ..Default::default()
        },
        None => State::default(),
    }
}

fn save_disk(report: &UsageReport, fetched_unix: u64) {
    let path = cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(bytes) = serde_json::to_vec(&DiskCache { fetched_unix, report: report.clone() }) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Snapshot for drawing: the report (if any), its age, and the last fetch error.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub report: Option<Arc<UsageReport>>,
    pub fetched_unix: u64,
    pub error: Option<String>,
    pub loading: bool,
    pub generation: u64,
}

/// Current usage, kicking a background refresh when due. `wake` repaints the caller's window
/// once fresh data lands. Cheap: no IO on the calling thread.
pub fn snapshot(wake: Option<&EventProxy>) -> Snapshot {
    let mut s = state();
    let due = s.next_fetch.is_none_or(|t| Instant::now() >= t);
    if due && !s.in_flight {
        s.in_flight = true;
        if let Some(w) = wake {
            s.waiters.push(w.clone());
        }
        let _ = std::thread::Builder::new().name("jcode-plus-usage".into()).spawn(fetch_job);
    } else if s.in_flight {
        if let Some(w) = wake {
            if s.waiters.len() < 32 {
                s.waiters.push(w.clone());
            }
        }
    }
    Snapshot {
        report: s.report.clone(),
        fetched_unix: s.fetched_unix,
        error: s.error.clone(),
        loading: s.in_flight && s.report.is_none(),
        generation: s.generation,
    }
}

/// Force a refetch on the next `snapshot` call (sidebar refresh click).
pub fn refresh_now() {
    let mut s = state();
    if !s.in_flight {
        s.next_fetch = None;
    }
}

fn fetch_job() {
    let result = run_jcode_usage();
    let waiters = {
        let mut s = state();
        s.in_flight = false;
        match result {
            Ok(report) => {
                let now = now_unix();
                save_disk(&report, now);
                s.report = Some(Arc::new(report));
                s.fetched_unix = now;
                s.error = None;
                s.next_fetch = Some(Instant::now() + REFRESH);
            },
            Err(e) => {
                s.error = Some(e);
                s.next_fetch = Some(Instant::now() + RETRY);
            },
        }
        s.generation += 1;
        std::mem::take(&mut s.waiters)
    };
    for w in waiters {
        w.send_event(EventType::Terminal(alacritty_terminal::event::Event::Wakeup));
    }
}

fn jcode_binary() -> Option<String> {
    match crate::config::jcode::default_program()? {
        crate::config::ui_config::Program::Just(p) => Some(p),
        crate::config::ui_config::Program::WithArgs { program, .. } => Some(program),
    }
}

fn run_jcode_usage() -> Result<UsageReport, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let bin = jcode_binary().ok_or("jcode not found")?;
    let mut cmd = Command::new(bin);
    cmd.args(["usage", "--json"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not run jcode: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no output")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > FETCH_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("jcode usage timed out".into());
            },
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let out = reader.join().map_err(|_| "reader failed".to_string())?;
    parse_report(&out)
}

/// Parse `jcode usage --json`, tolerating log lines before the JSON object.
pub fn parse_report(bytes: &[u8]) -> Result<UsageReport, String> {
    let text = String::from_utf8_lossy(bytes);
    let start = text.find('{').ok_or("no usage report in jcode output")?;
    serde_json::from_str(&text[start..]).map_err(|e| format!("bad usage report: {e}"))
}

/// Parse an RFC 3339 timestamp (`2026-11-30T15:00:00Z`, `+00:00`, fractional seconds) to unix
/// seconds. Hand rolled to avoid a date dependency.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once(['T', ' '])?;
    let mut d = date.split('-');
    let (y, mo, day): (i64, i64, i64) =
        (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    let tz_at = rest.find(['Z', 'z', '+', '-']).unwrap_or(rest.len());
    let (time, tz) = rest.split_at(tz_at);
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next()?.parse().ok()?;
    let sec: f64 = t.next().unwrap_or("0").parse().ok()?;
    let offset = match tz {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let body = &tz[1..];
            let (oh, om) = body.split_once(':').unwrap_or((body.get(..2)?, body.get(2..).unwrap_or("0")));
            sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().unwrap_or(0) * 60)
        },
    };
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + sec as i64 - offset)
}

/// Compact countdown: `now`, `42m`, `3h 12m`, `2d 5h`.
pub fn fmt_countdown(secs: i64) -> String {
    if secs <= 0 {
        return "now".into();
    }
    let (d, h, m) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{}m", m.max(1))
    }
}

/// Time until `limit` resets, from `resets_at` (live) or jcode's preformatted `reset_in`.
pub fn reset_label(limit: &Limit, now_unix: i64) -> Option<String> {
    if let Some(at) = limit.resets_at.as_deref().and_then(parse_rfc3339) {
        return Some(fmt_countdown(at - now_unix));
    }
    limit.reset_in.clone().filter(|s| !s.is_empty())
}

/// Short limit names for the narrow sidebar (`5-hour window` -> `5h`).
pub fn short_limit_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let map: [(&str, &str); 6] = [
        ("5-hour", "5h"),
        ("five hour", "5h"),
        ("7-day", "7d"),
        ("seven day", "7d"),
        ("weekly", "week"),
        ("daily", "day"),
    ];
    for (pat, short) in map {
        if lower.starts_with(pat) {
            let rest = name[pat.len()..].trim_start_matches([' ', '-']);
            let rest = rest.trim_start_matches("window").trim();
            return if rest.is_empty() { short.to_string() } else { format!("{short} {rest}") };
        }
    }
    name.to_string()
}

/// One sidebar line of the USAGE section.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// Account header: name plus a right-aligned plan tag.
    Provider { name: String, right: Option<String> },
    /// A limit window (or group of identical per-model limits).
    Limit { label: String, pct: f32, resets_unix: Option<i64>, reset_in: Option<String> },
    /// Account-level problem (rate limited, auth expired).
    Note(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    High,
    Critical,
}

pub fn level(pct: f32) -> Level {
    if pct >= 90.0 {
        Level::Critical
    } else if pct >= 70.0 {
        Level::High
    } else {
        Level::Ok
    }
}

/// `Gemini 4 Neon (High)` -> `Gemini 4 Neon`.
fn model_base(name: &str) -> &str {
    match name.rfind(" (") {
        Some(i) if name.ends_with(')') => &name[..i],
        _ => name,
    }
}

fn short_error(e: &str) -> String {
    let lower = e.to_ascii_lowercase();
    if lower.contains("429") || lower.contains("too many") || lower.contains("rate limit") {
        "usage API rate limited, retrying".into()
    } else if lower.contains("401") || lower.contains("expired") || lower.contains("unauthor") {
        "sign-in expired, run jcode login".into()
    } else {
        e.trim().to_string()
    }
}

/// Flatten a report into sidebar rows. Per-model limits that share a percentage and reset
/// time collapse into one row (Antigravity reports ~30 models on two shared quotas).
/// Accounts with nothing to show (API keys without limits) are skipped.
pub fn rows(report: &UsageReport) -> Vec<Row> {
    let mut out = Vec::new();
    for p in &report.providers {
        if p.limits.is_empty() && p.error.is_none() {
            continue;
        }
        let plan = p.extra_info.iter().find(|(k, _)| k == "Plan").map(|(_, v)| v.clone());
        out.push(Row::Provider { name: p.provider_name.trim().to_string(), right: plan });
        if let Some(e) = &p.error {
            out.push(Row::Note(short_error(e)));
        }
        // Group by (percent, reset), keeping first-seen order.
        let mut groups: Vec<(i64, Option<&str>, Vec<&Limit>)> = Vec::new();
        for l in &p.limits {
            let key = ((l.usage_percent * 10.0).round() as i64, l.resets_at.as_deref());
            match groups.iter_mut().find(|g| (g.0, g.1) == key) {
                Some(g) => g.2.push(l),
                None => groups.push((key.0, key.1, vec![l])),
            }
        }
        for (_, _, members) in groups {
            let first = members[0];
            let mut bases: Vec<&str> = Vec::new();
            for m in &members {
                let b = model_base(&m.name);
                if !bases.contains(&b) {
                    bases.push(b);
                }
            }
            let label = if members.len() == 1 {
                short_limit_name(&first.name)
            } else if bases.len() == 1 {
                bases[0].to_string()
            } else {
                let word = |b: &str| b.split_whitespace().next().unwrap_or("").to_string();
                let w0 = word(bases[0]);
                if bases.iter().all(|b| word(b) == w0) {
                    format!("{w0} ({} models)", bases.len())
                } else {
                    format!("{} +{}", bases[0], bases.len() - 1)
                }
            };
            out.push(Row::Limit {
                label,
                pct: first.usage_percent,
                resets_unix: first.resets_at.as_deref().and_then(parse_rfc3339),
                reset_in: first.reset_in.clone(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_identical_limits_and_skips_empty_providers() {
        let lim = |name: &str, pct: f32, at: &str| Limit {
            name: name.into(),
            usage_percent: pct,
            resets_at: Some(at.into()),
            reset_in: None,
        };
        let r = UsageReport {
            providers: vec![
                ProviderUsage {
                    provider_name: "Antigravity".into(),
                    limits: vec![
                        lim("Gemini 4 Neon (Low)", 84.1, "2026-12-05T14:57:34Z"),
                        lim("Gemini 4 Neon (High)", 84.1, "2026-12-05T14:57:34Z"),
                        lim("Gemini 3 Flash", 84.1, "2026-12-05T14:57:34Z"),
                        lim("GPT-OSS 120B (Medium)", 0.0, "2026-11-30T16:04:18Z"),
                        lim("Claude Opus 5.5 (High)", 0.0, "2026-11-30T16:04:18Z"),
                        lim("Claude Sonnet 5.5 (Low)", 0.0, "2026-11-30T16:04:18Z"),
                    ],
                    ..Default::default()
                },
                ProviderUsage { provider_name: "OpenCode Go (API key)".into(), ..Default::default() },
                ProviderUsage {
                    provider_name: "OpenAI - fox".into(),
                    limits: vec![lim("5-hour window", 0.0, "2026-11-30T16:04:16+00:00")],
                    extra_info: vec![("Plan".into(), "plus".into())],
                    ..Default::default()
                },
                ProviderUsage {
                    provider_name: "Anthropic".into(),
                    error: Some("Usage API error (429 Too Many Requests)".into()),
                    ..Default::default()
                },
            ],
        };
        let labels: Vec<String> = rows(&r)
            .iter()
            .map(|row| match row {
                Row::Provider { name, right } => format!("P:{name}:{}", right.clone().unwrap_or_default()),
                Row::Limit { label, pct, .. } => format!("L:{label}:{pct}"),
                Row::Note(n) => format!("N:{n}"),
            })
            .collect();
        assert_eq!(
            labels,
            [
                "P:Antigravity:",
                "L:Gemini (2 models):84.1",
                "L:GPT-OSS 120B +2:0",
                "P:OpenAI - fox:plus",
                "L:5h:0",
                "P:Anthropic:",
                "N:usage API rate limited, retrying",
            ]
        );
    }

    /// Real `jcode usage --json` through the same path the sidebar uses.
    /// `cargo test -- --ignored live_jcode_usage`.
    #[test]
    #[ignore]
    fn live_jcode_usage() {
        let report = run_jcode_usage().expect("jcode usage --json");
        assert!(!report.providers.is_empty());
        let rows = rows(&report);
        for r in &rows {
            println!("{r:?}");
        }
        assert!(rows.iter().any(|r| matches!(r, Row::Provider { .. })));
    }

    #[test]
    fn bar_colors_by_level() {
        assert_eq!(level(10.0), Level::Ok);
        assert_eq!(level(75.0), Level::High);
        assert_eq!(level(95.0), Level::Critical);
    }

    const SAMPLE: &str = r#"warn: something
{
  "providers": [
    {
      "provider_name": "Anthropic (Claude Max) - me@x.com",
      "limits": [
        {"name": "5-hour window", "usage_percent": 42.5, "resets_at": "2026-11-30T15:00:00Z", "reset_in": "3h"},
        {"name": "7-day window", "usage_percent": 12.0, "resets_at": "2026-12-04T09:30:00+00:00", "reset_in": null}
      ],
      "extra_info": [["Plan", "Max 20x"]],
      "error": null
    },
    {"provider_name": "OpenAI (ChatGPT)", "limits": [], "extra_info": [], "error": "token expired"}
  ]
}"#;

    #[test]
    fn parses_jcode_usage_json_after_log_noise() {
        let r = parse_report(SAMPLE.as_bytes()).unwrap();
        assert_eq!(r.providers.len(), 2);
        assert_eq!(r.providers[0].limits[0].usage_percent, 42.5);
        assert_eq!(r.providers[0].extra_info[0].1, "Max 20x");
        assert_eq!(r.providers[1].error.as_deref(), Some("token expired"));
        assert!(parse_report(b"no json").is_err());
    }

    #[test]
    fn rfc3339_and_countdowns() {
        let t = parse_rfc3339("2026-11-30T15:00:00Z").unwrap();
        assert_eq!(parse_rfc3339("2026-11-30T16:00:00+01:00"), Some(t));
        assert_eq!(parse_rfc3339("2026-11-30T15:00:00.123456Z"), Some(t));
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(fmt_countdown(0), "now");
        assert_eq!(fmt_countdown(59), "1m");
        assert_eq!(fmt_countdown(3 * 3600 + 5 * 60), "3h 05m");
        assert_eq!(fmt_countdown(2 * 86_400 + 5 * 3600), "2d 5h");
        let lim = Limit { resets_at: Some("2026-11-30T15:00:00Z".into()), ..Default::default() };
        assert_eq!(reset_label(&lim, t - 600).as_deref(), Some("10m"));
        let fallback = Limit { reset_in: Some("in 3 days".into()), ..Default::default() };
        assert_eq!(reset_label(&fallback, 0).as_deref(), Some("in 3 days"));
    }

    #[test]
    fn short_names() {
        assert_eq!(short_limit_name("5-hour window"), "5h");
        assert_eq!(short_limit_name("7-day window"), "7d");
        assert_eq!(short_limit_name("7-day Opus"), "7d Opus");
        assert_eq!(short_limit_name("Credits"), "Credits");
    }
}
