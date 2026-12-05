//! Sidebar USAGE section: subscription limits for every connected account (Claude, OpenAI,
//! ...) with time until each window resets.
//!
//! Data comes from `jcode usage --json` (the same report as jcode's `/usage`), refetched
//! about every 30 seconds by a background ticker and shared by all windows. The ticker runs
//! independently of drawing, so an idle window still gets fresh numbers: every window that
//! draws usage subscribes its event proxy, and the ticker wakes subscribers (repaint) when
//! new data lands and periodically so reset countdowns tick. Windows that stop drawing usage
//! (sidebar hidden, window closed) drop out after a few cycles, and with no subscribers the
//! ticker stops fetching.
//!
//! A failed fetch never blanks the section: the last good report stays, the error is shown
//! beside it, and retries back off. A provider that errors in an otherwise good report keeps
//! its previous limits with the error attached. The last report is cached on disk so a new
//! window shows usage immediately.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::event::{EventProxy, EventType};

/// How often to refetch while a window shows usage.
const REFRESH: Duration = Duration::from_secs(30);
/// First retry after a failed fetch; doubles per consecutive failure up to `MAX_RETRY`.
const RETRY: Duration = Duration::from_secs(30);
const MAX_RETRY: Duration = Duration::from_secs(5 * 60);
/// Repaint subscribers at least this often so countdowns stay current while idle.
const WAKE_INTERVAL: Duration = Duration::from_secs(30);
/// Ticker granularity.
const TICK: Duration = Duration::from_secs(2);
/// Drop subscribers that have not drawn usage for this long.
const SUBSCRIBER_TTL: Duration = Duration::from_secs(3 * 30 + 10);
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

/// Windows to repaint, keyed so repeated registrations from the same proxy collapse.
struct Subscribers<W> {
    map: HashMap<String, (W, Instant)>,
}

impl<W> Default for Subscribers<W> {
    fn default() -> Self {
        Self { map: HashMap::new() }
    }
}

impl<W: Clone> Subscribers<W> {
    fn register(&mut self, key: String, w: &W, now: Instant) {
        if let Some(entry) = self.map.get_mut(&key) {
            entry.1 = now;
        } else if self.map.len() < 64 {
            self.map.insert(key, (w.clone(), now));
        }
    }

    fn prune(&mut self, now: Instant) {
        self.map.retain(|_, (_, seen)| now.saturating_duration_since(*seen) <= SUBSCRIBER_TTL);
    }

    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn all(&self) -> Vec<W> {
        self.map.values().map(|(w, _)| w.clone()).collect()
    }
}

struct State<W = EventProxy> {
    report: Option<Arc<UsageReport>>,
    fetched_unix: u64,
    error: Option<String>,
    in_flight: bool,
    next_fetch: Option<Instant>,
    failures: u32,
    generation: u64,
    subscribers: Subscribers<W>,
    last_wake: Option<Instant>,
    ticker_started: bool,
}

impl<W> Default for State<W> {
    fn default() -> Self {
        Self {
            report: None,
            fetched_unix: 0,
            error: None,
            in_flight: false,
            next_fetch: None,
            failures: 0,
            generation: 0,
            subscribers: Subscribers::default(),
            last_wake: None,
            ticker_started: false,
        }
    }
}

impl<W: Clone> State<W> {
    /// Claim the next fetch if one is due. Caller runs it and then calls `finish_fetch`.
    fn claim_fetch(&mut self, now: Instant) -> bool {
        let due = self.next_fetch.is_none_or(|t| now >= t);
        if due && !self.in_flight {
            self.in_flight = true;
            true
        } else {
            false
        }
    }

    /// Record a fetch result. Returns the report to persist when it succeeded, plus the
    /// subscribers to repaint.
    fn finish_fetch(
        &mut self,
        result: Result<UsageReport, String>,
        now: Instant,
        now_unix: u64,
    ) -> (Option<UsageReport>, Vec<W>) {
        self.in_flight = false;
        let saved = match result {
            Ok(report) => {
                let merged = merge_reports(self.report.as_deref(), report);
                self.report = Some(Arc::new(merged.clone()));
                self.fetched_unix = now_unix;
                self.error = None;
                self.failures = 0;
                self.next_fetch = Some(now + REFRESH);
                Some(merged)
            },
            Err(e) => {
                // Keep the last good report; only surface the error.
                self.error = Some(e);
                self.failures = self.failures.saturating_add(1);
                self.next_fetch = Some(now + retry_delay(self.failures));
                None
            },
        };
        self.generation += 1;
        self.last_wake = Some(now);
        (saved, self.subscribers.all())
    }

    /// Ticker step: prune stale subscribers and decide whether to fetch and/or repaint.
    fn tick(&mut self, now: Instant) -> (bool, Vec<W>) {
        self.subscribers.prune(now);
        if self.subscribers.is_empty() {
            return (false, Vec::new());
        }
        let fetch = self.claim_fetch(now);
        let wake_due = self.last_wake.is_none_or(|t| now.saturating_duration_since(t) >= WAKE_INTERVAL);
        if wake_due {
            self.last_wake = Some(now);
            (fetch, self.subscribers.all())
        } else {
            (fetch, Vec::new())
        }
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            report: self.report.clone(),
            fetched_unix: self.fetched_unix,
            error: self.error.clone(),
            loading: self.in_flight && self.report.is_none(),
            generation: self.generation,
        }
    }
}

/// Backoff after `failures` consecutive failed fetches: 30s, 60s, 120s, ... capped at 5 min.
fn retry_delay(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(8);
    (RETRY * (1u32 << shift)).min(MAX_RETRY)
}

/// Fold a fresh report over the previous one: a provider that now reports only an error
/// (rate limited, transient API failure) keeps its last known limits and plan info, with the
/// error attached, instead of losing its bars until the next good fetch.
fn merge_reports(prev: Option<&UsageReport>, mut new: UsageReport) -> UsageReport {
    let Some(prev) = prev else { return new };
    for p in &mut new.providers {
        if p.error.is_none() || !p.limits.is_empty() {
            continue;
        }
        if let Some(old) = prev.providers.iter().find(|o| o.provider_name == p.provider_name) {
            p.limits = old.limits.clone();
            if p.extra_info.is_empty() {
                p.extra_info = old.extra_info.clone();
            }
        }
    }
    new
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(load_disk())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Stable identity for a proxy: its Debug form carries the target window id.
fn subscriber_key(w: &EventProxy) -> String {
    format!("{w:?}")
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_path() -> PathBuf {
    crate::config::jcode::local_data_dir().join("usage_cache.json")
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

/// Current usage. `wake` subscribes the caller's window to repaints from the background
/// ticker (fresh data, countdown ticks), so it stays live while idle. Kicks a fetch right
/// away when one is due. Cheap: no IO on the calling thread.
pub fn snapshot(wake: Option<&EventProxy>) -> Snapshot {
    let now = Instant::now();
    let mut s = state();
    if let Some(w) = wake {
        s.subscribers.register(subscriber_key(w), w, now);
    }
    if !s.ticker_started {
        s.ticker_started = std::thread::Builder::new()
            .name("jcode-plus-usage-ticker".into())
            .spawn(ticker)
            .is_ok();
    }
    if s.claim_fetch(now) {
        spawn_fetch(&mut s);
    }
    s.snapshot()
}

/// Refetch now (sidebar refresh click). No-op while a fetch is already running.
pub fn refresh_now() {
    let mut s = state();
    s.next_fetch = None;
    if s.claim_fetch(Instant::now()) {
        spawn_fetch(&mut s);
    }
}

/// Run a claimed fetch on its own thread. Takes the held lock so a spawn failure can release
/// the claim without re-locking.
fn spawn_fetch(s: &mut State) {
    let spawned = std::thread::Builder::new().name("jcode-plus-usage".into()).spawn(fetch_job);
    if spawned.is_err() {
        s.in_flight = false;
        s.next_fetch = Some(Instant::now() + RETRY);
    }
}

fn wake_all(waiters: Vec<EventProxy>) {
    for w in waiters {
        w.send_event(EventType::Terminal(alacritty_terminal::event::Event::Wakeup));
    }
}

/// Background loop independent of drawing: refetches when due and repaints subscribers.
fn ticker() {
    loop {
        std::thread::sleep(TICK);
        let (fetch, waiters) = state().tick(Instant::now());
        wake_all(waiters);
        if fetch {
            spawn_fetch(&mut state());
        }
    }
}

fn fetch_job() {
    let result = run_jcode_usage();
    let fetched = now_unix();
    let (saved, waiters) = state().finish_fetch(result, Instant::now(), fetched);
    if let Some(report) = &saved {
        save_disk(report, fetched);
    }
    wake_all(waiters);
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

    fn provider(name: &str, pct: Option<f32>, error: Option<&str>) -> ProviderUsage {
        ProviderUsage {
            provider_name: name.into(),
            limits: pct
                .map(|p| vec![Limit { name: "5-hour window".into(), usage_percent: p, ..Default::default() }])
                .unwrap_or_default(),
            extra_info: if pct.is_some() { vec![("Plan".into(), "max".into())] } else { vec![] },
            error: error.map(Into::into),
        }
    }

    fn report(providers: Vec<ProviderUsage>) -> UsageReport {
        UsageReport { providers }
    }

    #[test]
    fn refresh_is_live_and_failures_back_off() {
        assert_eq!(REFRESH, Duration::from_secs(30));
        assert_eq!(retry_delay(1), Duration::from_secs(30));
        assert_eq!(retry_delay(2), Duration::from_secs(60));
        assert_eq!(retry_delay(3), Duration::from_secs(120));
        assert_eq!(retry_delay(10), MAX_RETRY);
        assert_eq!(retry_delay(u32::MAX), MAX_RETRY);
    }

    #[test]
    fn fetch_claim_is_exclusive_and_scheduled() {
        let t0 = Instant::now();
        let mut s: State<u8> = State::default();
        assert!(s.claim_fetch(t0), "first fetch is due immediately");
        assert!(!s.claim_fetch(t0), "no second fetch while one is in flight");
        let (saved, _) = s.finish_fetch(Ok(report(vec![provider("A", Some(10.0), None)])), t0, 100);
        assert!(saved.is_some());
        assert!(!s.claim_fetch(t0 + Duration::from_secs(29)));
        assert!(s.claim_fetch(t0 + REFRESH), "refetches after ~30s");
    }

    #[test]
    fn failed_fetch_keeps_last_good_report() {
        let t0 = Instant::now();
        let mut s: State<u8> = State::default();
        s.claim_fetch(t0);
        s.finish_fetch(Ok(report(vec![provider("A", Some(42.0), None)])), t0, 100);
        let gen_ok = s.generation;

        s.claim_fetch(t0 + REFRESH);
        let (saved, _) = s.finish_fetch(Err("jcode usage timed out".into()), t0 + REFRESH, 200);
        assert!(saved.is_none(), "errors are not persisted over the cache");
        let snap = s.snapshot();
        assert_eq!(snap.report.unwrap().providers[0].limits[0].usage_percent, 42.0);
        assert_eq!(snap.fetched_unix, 100, "age reflects the last good fetch");
        assert_eq!(snap.error.as_deref(), Some("jcode usage timed out"));
        assert!(!snap.loading);
        assert!(snap.generation > gen_ok, "error bumps generation so the UI repaints");

        // Second failure backs off further; success clears error and failure count.
        let t1 = t0 + REFRESH;
        s.claim_fetch(t1 + retry_delay(1));
        s.finish_fetch(Err("x".into()), t1, 300);
        assert_eq!(s.failures, 2);
        assert!(!s.claim_fetch(t1 + Duration::from_secs(59)));
        assert!(s.claim_fetch(t1 + Duration::from_secs(60)));
        s.finish_fetch(Ok(report(vec![provider("A", Some(50.0), None)])), t1, 400);
        assert_eq!(s.failures, 0);
        assert!(s.error.is_none());
        assert_eq!(s.fetched_unix, 400);
    }

    #[test]
    fn provider_error_keeps_previous_limits() {
        let prev = report(vec![provider("Claude", Some(70.0), None), provider("OpenAI", Some(5.0), None)]);
        let new = report(vec![
            provider("Claude", None, Some("Usage API error (429 Too Many Requests)")),
            provider("OpenAI", Some(6.0), None),
            provider("New", None, Some("token expired")),
        ]);
        let merged = merge_reports(Some(&prev), new);
        assert_eq!(merged.providers[0].limits[0].usage_percent, 70.0);
        assert_eq!(merged.providers[0].extra_info, prev.providers[0].extra_info);
        assert!(merged.providers[0].error.is_some(), "error still shown");
        assert_eq!(merged.providers[1].limits[0].usage_percent, 6.0, "fresh data wins");
        assert!(merged.providers[2].limits.is_empty());
        let rows = rows(&merged);
        assert!(rows.contains(&Row::Note("usage API rate limited, retrying".into())));
        assert!(rows.iter().any(|r| matches!(r, Row::Limit { pct, .. } if *pct == 70.0)));
    }

    #[test]
    fn ticker_wakes_idle_subscribers_and_fetches_without_draws() {
        let t0 = Instant::now();
        let mut s: State<u8> = State::default();
        // No subscribers: ticker neither fetches nor wakes.
        assert_eq!(s.tick(t0), (false, vec![]));

        s.subscribers.register("w1".into(), &1, t0);
        s.subscribers.register("w1".into(), &1, t0);
        s.subscribers.register("w2".into(), &2, t0);
        let (fetch, mut woke) = s.tick(t0);
        woke.sort();
        assert!(fetch);
        assert_eq!(woke, vec![1, 2], "duplicate registrations collapse");

        // Fetch completes: subscribers repainted, next wake is 30s later.
        let (_, mut woke) = s.finish_fetch(Ok(UsageReport::default()), t0, 1);
        woke.sort();
        assert_eq!(woke, vec![1, 2]);
        assert_eq!(s.tick(t0 + Duration::from_secs(10)), (false, vec![]));

        // Idle (no draws) for 30s: ticker refetches and repaints on its own.
        s.subscribers.register("w1".into(), &1, t0 + Duration::from_secs(25));
        let (fetch, woke) = s.tick(t0 + WAKE_INTERVAL);
        assert!(fetch, "refetch is driven by the ticker, not by draws");
        assert_eq!(woke.len(), 2);
        s.finish_fetch(Ok(UsageReport::default()), t0 + WAKE_INTERVAL, 2);

        // w2 stopped drawing usage long ago and is dropped; w1 keeps re-registering.
        let late = t0 + Duration::from_secs(25) + SUBSCRIBER_TTL;
        s.subscribers.register("w1".into(), &1, late - Duration::from_secs(1));
        let (_, woke) = s.tick(late + Duration::from_secs(1));
        assert_eq!(woke, vec![1]);
    }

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
