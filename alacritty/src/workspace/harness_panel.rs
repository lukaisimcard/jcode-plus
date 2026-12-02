//! Harness details panel: a T3-style inspector on the right of a harness pane showing the
//! pane's jcode session at a glance (context, tokens, queue, swarm, commits, usage limits).
//!
//! Everything that touches the disk or spawns a process (session token report, swarm state,
//! `git log`) runs on one background thread (`jcode-harness-panel`) per process. The UI thread
//! only clones an `Arc<Details>` per frame, reads the live context meter from the pane's screen
//! (rate limited, `try_lock`), and lays the rows out.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::Deserialize;

use alacritty_terminal::event::Event as TerminalEvent;

use crate::display::color::Rgb;
use crate::display::{OverlayTextLine, WorkspaceRenderOverlay};
use crate::event::{EventProxy, EventType};
use crate::workspace::chrome::{self, mix, text_px};
use crate::workspace::ext_views::Meter;
use crate::workspace::icons;
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::theme::StudioPalette;
use crate::workspace::tokens::{self, fmt_tokens, Price, SessionReport};
use crate::workspace::{jconfig, projects, sidebar_geom, threads, usage};

/// Panel width in cells.
pub const PANEL_COLS: usize = 38;
/// Timeline cells kept beside the panel before it auto-hides.
pub const MIN_MAIN_COLS: usize = 64;
/// Commits listed.
pub const COMMITS: usize = 8;

const TICK: Duration = Duration::from_millis(500);
/// Stop refreshing a pane this long after the last frame that showed its panel.
const IDLE_DROP: Duration = Duration::from_secs(10);
/// Token report re-read at most this often (only when the session files changed).
const REPORT_MIN: Duration = Duration::from_secs(3);
const SWARM_EVERY: Duration = Duration::from_secs(2);
const GIT_EVERY: Duration = Duration::from_secs(10);
const CONFIG_EVERY: Duration = Duration::from_secs(30);
const PRICING_EVERY: Duration = Duration::from_secs(600);
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
/// A worker session written this recently counts as active (fallback swarm view).
const ACTIVE_SECS: u64 = 90;

// ---------------------------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub status: String,
    pub label: Option<String>,
    pub role: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Swarm {
    pub members: Vec<Member>,
    pub plan_done: usize,
    pub plan_total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub subject: String,
    /// Commit time, unix seconds (0 = unknown).
    pub time: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commits {
    pub branch: Option<String>,
    pub list: Vec<Commit>,
    pub error: Option<String>,
}

/// Everything the background thread knows about one pane's session.
#[derive(Clone, Default)]
pub struct Details {
    pub report: Option<SessionReport>,
    pub report_loaded: bool,
    pub price: Option<Price>,
    /// `max_context_tokens` from jcode's config (0 = unknown).
    pub budget: u64,
    pub swarm: Option<Swarm>,
    pub commits: Option<Commits>,
    pub cwd: Option<PathBuf>,
}

#[derive(Default)]
struct Entry {
    session: Option<String>,
    launch_cwd: Option<PathBuf>,
    fallback_cwd: Option<PathBuf>,
    wake: Option<EventProxy>,
    last_req: Option<Instant>,
    stamp: Option<(u64, u64, u64)>,
    report_at: Option<Instant>,
    swarm_at: Option<Instant>,
    git_at: Option<Instant>,
    git_cwd: Option<PathBuf>,
    /// Session `working_dir` (looked up once per session).
    session_wd: Option<Option<PathBuf>>,
    details: Arc<Details>,
}

#[derive(Default)]
struct State {
    entries: HashMap<PaneId, Entry>,
    thread: bool,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
    STATE.get_or_init(|| Mutex::new(State::default())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Latest details for `pane` (session `session`, launched in `launch_cwd`). Registers the pane
/// with the background thread, which wakes `wake`'s window on changes. Never blocks on IO.
pub fn details(
    pane: PaneId,
    session: Option<&str>,
    launch_cwd: Option<PathBuf>,
    fallback_cwd: Option<PathBuf>,
    wake: &EventProxy,
) -> Arc<Details> {
    let mut st = state();
    let e = st.entries.entry(pane).or_default();
    let session = session.map(str::to_string);
    if e.session != session {
        // New session in this pane: forget everything session-bound.
        *e = Entry::default();
        e.session = session;
    }
    e.launch_cwd = launch_cwd;
    e.fallback_cwd = fallback_cwd;
    e.wake = Some(wake.clone());
    e.last_req = Some(Instant::now());
    let out = e.details.clone();
    if !st.thread {
        st.thread = std::thread::Builder::new().name("jcode-harness-panel".into()).spawn(worker).is_ok();
    }
    out
}

/// Re-run the slow lookups (git, swarm) for `pane` on the next tick.
pub fn refresh_soon(pane: PaneId) {
    if let Some(e) = state().entries.get_mut(&pane) {
        e.git_at = None;
        e.swarm_at = None;
    }
}

fn file_stamp(path: &Path) -> (u64, u64) {
    std::fs::metadata(path).map_or((0, 0), |m| {
        let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
        (t, m.len())
    })
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Background loop state that is not per pane.
#[derive(Default)]
struct Shared {
    pricing: Option<(Instant, Option<serde_json::Value>)>,
    budget: Option<(Instant, u64)>,
}

fn worker() {
    let mut shared = Shared::default();
    loop {
        std::thread::sleep(TICK);
        let panes: Vec<PaneId> = {
            let mut st = state();
            st.entries.retain(|_, e| e.last_req.is_some_and(|t| t.elapsed() < IDLE_DROP));
            st.entries.keys().copied().collect()
        };
        if panes.is_empty() {
            continue;
        }
        let budget = match shared.budget {
            Some((at, b)) if at.elapsed() < CONFIG_EVERY => b,
            _ => {
                let raw = jconfig::config_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
                let b = jconfig::get_key(&raw, jconfig::ConfigKey::MaxContextTokens)
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                shared.budget = Some((Instant::now(), b));
                b
            },
        };
        for pane in panes {
            refresh(pane, budget, &mut shared);
        }
    }
}

fn refresh(pane: PaneId, budget: u64, shared: &mut Shared) {
    let home = jconfig::jcode_home();
    let (session, launch_cwd, fallback_cwd, old_stamp, report_due, swarm_due, git_due, git_cwd, wd_known, old) = {
        let st = state();
        let Some(e) = st.entries.get(&pane) else { return };
        (
            e.session.clone(),
            e.launch_cwd.clone(),
            e.fallback_cwd.clone(),
            e.stamp,
            e.report_at.is_none_or(|t| t.elapsed() >= REPORT_MIN),
            e.swarm_at.is_none_or(|t| t.elapsed() >= SWARM_EVERY),
            e.git_at.is_none_or(|t| t.elapsed() >= GIT_EVERY),
            e.git_cwd.clone(),
            e.session_wd.clone(),
            e.details.clone(),
        )
    };
    let mut new = (*old).clone();
    new.budget = budget;
    let json = match (&session, &home) {
        (Some(id), Some(h)) => Some(h.join("sessions").join(format!("{id}.json"))),
        _ => None,
    };

    // Token report: only when the session files changed.
    let mut stamp = old_stamp;
    if let Some(json) = json.as_ref().filter(|_| report_due) {
        let (t, l) = file_stamp(json);
        let (_, jl) = file_stamp(&tokens::journal_path(json));
        let now = Some((t, l, jl));
        if now != old_stamp || !new.report_loaded {
            stamp = now;
            new.report = tokens::read_report(json);
            new.report_loaded = true;
            let model = new.report.as_ref().and_then(|r| r.model.clone());
            new.price = model.and_then(|m| {
                let fresh = shared.pricing.as_ref().is_some_and(|(at, _)| at.elapsed() < PRICING_EVERY);
                if !fresh {
                    shared.pricing = Some((Instant::now(), tokens::load_pricing()));
                }
                shared.pricing.as_ref().and_then(|(_, p)| p.as_ref()).and_then(|p| tokens::price_for(p, &m))
            });
        }
    } else if json.is_none() {
        new.report = None;
        new.report_loaded = true;
    }

    // Session working dir (once).
    let wd = match wd_known {
        Some(w) => w,
        None => json.as_ref().and_then(|j| session_working_dir(j)),
    };
    let cwd = launch_cwd.or_else(|| wd.clone()).or(fallback_cwd);
    new.cwd = cwd.clone();

    if swarm_due {
        new.swarm = match (&session, &home) {
            (Some(id), Some(h)) => load_swarm(h, id),
            _ => None,
        };
    }

    let git_due = git_due || git_cwd != cwd;
    if git_due {
        new.commits = cwd.as_deref().map(load_commits);
    }

    let wake = {
        let mut st = state();
        let Some(e) = st.entries.get_mut(&pane) else { return };
        if e.session != session {
            return;
        }
        e.stamp = stamp;
        if report_due {
            e.report_at = Some(Instant::now());
        }
        if swarm_due {
            e.swarm_at = Some(Instant::now());
        }
        if git_due {
            e.git_at = Some(Instant::now());
            e.git_cwd = cwd;
        }
        e.session_wd = Some(wd);
        let changed = !same(&old, &new);
        if changed {
            e.details = Arc::new(new);
        }
        changed.then(|| e.wake.clone()).flatten()
    };
    if let Some(w) = wake {
        w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
    }
}

/// Whether two snapshots render the same (skips redundant wakeups).
fn same(a: &Details, b: &Details) -> bool {
    let rep = |d: &Details| d.report.as_ref().map(|r| (r.totals.clone(), r.model.clone()));
    rep(a) == rep(b)
        && a.report_loaded == b.report_loaded
        && a.price == b.price
        && a.budget == b.budget
        && a.swarm == b.swarm
        && a.commits == b.commits
        && a.cwd == b.cwd
}

fn session_working_dir(json: &Path) -> Option<PathBuf> {
    let (tail, ..) = jconfig::read_tail(json, 64 * 1024)?;
    projects::extract_json_string(&tail, "working_dir", true).map(PathBuf::from)
}

// --- Swarm -------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct RawSwarm {
    #[serde(default)]
    members: Vec<RawMember>,
    #[serde(default)]
    plan: Option<RawPlan>,
}

#[derive(Deserialize, Default)]
struct RawPlan {
    #[serde(default)]
    items: Vec<RawPlanItem>,
}

#[derive(Deserialize, Default)]
struct RawPlanItem {
    #[serde(default)]
    status: String,
}

#[derive(Deserialize, Default)]
struct RawMember {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    friendly_name: Option<String>,
    #[serde(default)]
    task_label: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

/// Members of a jcode swarm state file (`~/.jcode/state/swarm/session_<id>.json`), without
/// session `me`. None when the file is not a swarm state.
pub fn parse_swarm(text: &str, me: &str) -> Option<Swarm> {
    let raw: RawSwarm = serde_json::from_str(text).ok()?;
    let members = raw
        .members
        .into_iter()
        .filter(|m| m.session_id != me)
        .map(|m| Member {
            name: m.friendly_name.filter(|n| !n.is_empty()).unwrap_or_else(|| short_session(&m.session_id)),
            status: m.status.unwrap_or_else(|| "unknown".into()),
            label: m.task_label.filter(|l| !l.is_empty()),
            role: m.role.filter(|r| r != "agent"),
        })
        .collect();
    let items = raw.plan.map(|p| p.items).unwrap_or_default();
    let plan_done = items.iter().filter(|i| matches!(i.status.as_str(), "completed" | "done")).count();
    Some(Swarm { members, plan_done, plan_total: items.len() })
}

/// `session_fox_1796..._ab12` -> `fox`.
fn short_session(id: &str) -> String {
    let rest = id.strip_prefix("session_").unwrap_or(id);
    rest.split('_').next().filter(|s| !s.is_empty()).unwrap_or(rest).to_string()
}

fn swarm_file(home: &Path, id: &str) -> Option<String> {
    std::fs::read_to_string(home.join("state").join("swarm").join(format!("session_{id}.json"))).ok()
}

fn session_parent(home: &Path, id: &str) -> Option<String> {
    let head = jconfig::read_head(&home.join("sessions").join(format!("{id}.json")), 2048)?;
    let header = &head[..head.find("\"messages\":[").unwrap_or(head.len())];
    projects::extract_json_string(header, "parent_id", false)
}

/// The swarm session `id` coordinates, else the one it works in (its parent's), else its child
/// sessions from the thread scan.
fn load_swarm(home: &Path, id: &str) -> Option<Swarm> {
    if let Some(s) = swarm_file(home, id).and_then(|t| parse_swarm(&t, id)).filter(|s| !s.members.is_empty()) {
        return Some(s);
    }
    if let Some(parent) = session_parent(home, id) {
        if let Some(s) = swarm_file(home, &parent).and_then(|t| parse_swarm(&t, id)).filter(|s| !s.members.is_empty())
        {
            return Some(s);
        }
    }
    let now = now_unix();
    let kids = threads::children_of(id);
    (!kids.is_empty()).then(|| Swarm {
        members: kids
            .into_iter()
            .take(12)
            .map(|(sid, _, mtime)| Member {
                name: short_session(&sid),
                status: if now.saturating_sub(mtime) < ACTIVE_SECS { "active".into() } else { "idle".into() },
                label: None,
                role: None,
            })
            .collect(),
        ..Default::default()
    })
}

// --- Git ---------------------------------------------------------------------------------------

/// `git log --format=%h%x1f%ct%x1f%s` output.
pub fn parse_git_log(out: &str) -> Vec<Commit> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\u{1f}');
            let hash = it.next()?.trim();
            let time = it.next()?.trim().parse().unwrap_or(0);
            let subject = it.next()?.trim();
            (!hash.is_empty()).then(|| Commit { hash: hash.to_string(), subject: subject.to_string(), time })
        })
        .take(COMMITS)
        .collect()
}

fn load_commits(cwd: &Path) -> Commits {
    let n = format!("-n{COMMITS}");
    let log = jconfig::run_quiet("git", &["log", "--no-color", &n, "--format=%h%x1f%ct%x1f%s"], Some(cwd), GIT_TIMEOUT);
    let mut c = Commits::default();
    match log {
        Ok((true, out)) => c.list = parse_git_log(&out),
        Ok((false, out)) => {
            c.error = Some(if out.contains("not a git repository") {
                "Not a git repository".into()
            } else if out.contains("does not have any commits") {
                "No commits yet".into()
            } else {
                "git log failed".into()
            })
        },
        Err(e) => c.error = Some(e),
    }
    if c.error.is_none() {
        c.branch = jconfig::run_quiet("git", &["rev-parse", "--abbrev-ref", "HEAD"], Some(cwd), GIT_TIMEOUT)
            .ok()
            .filter(|(ok, _)| *ok)
            .map(|(_, s)| s.lines().next().unwrap_or("").trim().to_string())
            .filter(|s| !s.is_empty());
    }
    c
}

// ---------------------------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Primary,
    Muted,
    Faint,
    Accent,
    Ok,
    Warn,
    Danger,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PRow {
    Section(String),
    /// Label left, value right-aligned.
    Kv { label: String, value: String, tone: Tone },
    /// Label + right text with a fill bar underneath.
    Bar { label: String, right: String, frac: f32, tone: Tone },
    Text { text: String, tone: Tone },
    Commit { hash: String, subject: String, age: String },
}

/// Live jcode state of the pane (from the UI thread).
#[derive(Clone, Debug, Default)]
pub struct QueueInfo {
    pub busy: bool,
    pub queued: u32,
    pub paused: bool,
    pub stopping: bool,
    pub elapsed: String,
    /// Sent from the harness composer but not yet in the transcript.
    pub pending: Option<String>,
}

pub struct PanelInput<'a> {
    pub has_session: bool,
    pub meter: Option<Meter>,
    pub details: Option<&'a Details>,
    pub usage: Option<&'a usage::Snapshot>,
    pub usage_rows: &'a [usage::Row],
    pub queue: QueueInfo,
    pub now: u64,
    /// Show USAGE LIMITS. False while the sidebar already shows its USAGE section (one place
    /// per piece of info); true when the sidebar is hidden, collapsed to the rail, or folded.
    pub show_usage: bool,
}

fn level_tone(pct: f32) -> Tone {
    match usage::level(pct) {
        usage::Level::Ok => Tone::Accent,
        usage::Level::High => Tone::Warn,
        usage::Level::Critical => Tone::Danger,
    }
}

fn status_tone(status: &str) -> Tone {
    match status {
        "running" | "active" | "working" | "busy" => Tone::Accent,
        "ready" | "completed" | "done" | "idle" => Tone::Ok,
        "failed" | "error" | "crashed" => Tone::Danger,
        "stopped" | "cancelled" => Tone::Faint,
        _ => Tone::Muted,
    }
}

pub fn panel_rows(i: &PanelInput<'_>) -> Vec<PRow> {
    let mut out = Vec::new();
    let s = |v: &str| v.to_string();
    let kv = |label: &str, value: String, tone: Tone| PRow::Kv { label: label.to_string(), value, tone };
    let text = |t: String, tone: Tone| PRow::Text { text: t, tone };
    let d = i.details;
    let report = d.and_then(|d| d.report.as_ref());

    // Context.
    out.push(PRow::Section(s("CONTEXT")));
    let budget = d.map_or(0, |d| d.budget);
    let meter = i.meter.or_else(|| report.and_then(|r| r.totals.last).map(|u| Meter { used: u.context(), budget, live: false }));
    match meter {
        Some(m) => {
            let label = if m.budget > 0 {
                format!("{} / {}", fmt_tokens(m.used), fmt_tokens(m.budget))
            } else {
                fmt_tokens(m.used)
            };
            match m.frac() {
                Some(f) => {
                    let pct = (f * 100.0) as f32;
                    out.push(PRow::Bar { label, right: format!("{pct:.0}%"), frac: f as f32, tone: level_tone(pct) })
                },
                None => out.push(kv("Used", label, Tone::Primary)),
            }
            let src = if m.live { "live from jcode's status line" } else { "prompt of the last call" };
            out.push(text(s(src), Tone::Faint));
        },
        None => out.push(text(s(if i.has_session { "No context data yet" } else { "Send a message to start" }), Tone::Faint)),
    }

    // Tokens.
    out.push(PRow::Section(s("TOKENS")));
    match (report, d) {
        (Some(r), _) => {
            let t = &r.totals;
            if let Some(m) = &r.model {
                out.push(kv("Model", m.clone(), Tone::Muted));
            }
            out.push(kv("Input", fmt_tokens(t.input), Tone::Primary));
            out.push(kv("Output", fmt_tokens(t.output), Tone::Primary));
            out.push(kv("Cache read", fmt_tokens(t.cache_read), Tone::Muted));
            out.push(kv("Cache write", fmt_tokens(t.cache_write), Tone::Muted));
            if let Some(h) = t.cache_hit_rate() {
                out.push(kv("Cache hit", format!("{:.0}%", h * 100.0), Tone::Muted));
            }
            out.push(kv("Calls", t.calls.to_string(), Tone::Muted));
            if let Some(p) = d.and_then(|d| d.price) {
                out.push(kv("Cost (approx.)", format!("${:.2}", tokens::cost_usd(t, &p)), Tone::Primary));
            }
            if r.truncated {
                out.push(text(s("recent tail of a large thread"), Tone::Faint));
            }
        },
        (None, Some(d)) if d.report_loaded || !i.has_session => {
            let why = if i.has_session { "No recorded usage yet" } else { "Not linked to a jcode thread" };
            out.push(text(s(why), Tone::Faint));
        },
        _ => out.push(text(s("Loading\u{2026}"), Tone::Faint)),
    }

    // Queue.
    let q = &i.queue;
    out.push(PRow::Section(s("QUEUE")));
    let (status, tone) = if q.stopping {
        (s("Stopping\u{2026}"), Tone::Warn)
    } else if q.busy {
        (if q.elapsed.is_empty() { s("Working") } else { format!("Working \u{00b7} {}", q.elapsed) }, Tone::Accent)
    } else if q.paused {
        (s("Paused"), Tone::Warn)
    } else {
        (s("Ready"), Tone::Ok)
    };
    out.push(kv("Status", status, tone));
    if q.queued > 0 {
        out.push(kv("Queued", format!("{} message{}", q.queued, if q.queued == 1 { "" } else { "s" }), Tone::Accent));
    }
    match &q.pending {
        Some(p) => out.push(text(format!("\u{2191} {}", p.split_whitespace().collect::<Vec<_>>().join(" ")), Tone::Muted)),
        None if q.queued == 0 => out.push(text(s("No queued messages"), Tone::Faint)),
        None => {},
    }

    // Swarm.
    out.push(PRow::Section(s("SWARM")));
    match d.and_then(|d| d.swarm.as_ref()) {
        Some(sw) => {
            if sw.plan_total > 0 {
                out.push(kv("Plan", format!("{}/{} done", sw.plan_done, sw.plan_total), Tone::Muted));
            }
            for m in &sw.members {
                let mut label = m.name.clone();
                if let Some(l) = m.label.as_ref().or(m.role.as_ref()) {
                    label.push_str(" \u{00b7} ");
                    label.push_str(l);
                }
                out.push(PRow::Kv { label, value: m.status.clone(), tone: status_tone(&m.status) });
            }
        },
        None if d.is_none() => out.push(text(s("Loading\u{2026}"), Tone::Faint)),
        None => out.push(text(s("No swarm members"), Tone::Faint)),
    }

    // Commits.
    let commits = d.and_then(|d| d.commits.as_ref());
    let head = match commits.and_then(|c| c.branch.as_deref()) {
        Some(b) => format!("COMMITS \u{00b7} {b}"),
        None => s("COMMITS"),
    };
    out.push(PRow::Section(head));
    match commits {
        Some(c) if c.error.is_some() => out.push(text(c.error.clone().unwrap_or_default(), Tone::Faint)),
        Some(c) if c.list.is_empty() => out.push(text(s("No commits yet"), Tone::Faint)),
        Some(c) => {
            for cm in &c.list {
                let age = if cm.time > 0 { sidebar_geom::short_age(i.now.saturating_sub(cm.time)) } else { String::new() };
                out.push(PRow::Commit { hash: cm.hash.clone(), subject: cm.subject.clone(), age });
            }
        },
        None if d.is_some_and(|d| d.cwd.is_none()) => out.push(text(s("No working folder"), Tone::Faint)),
        None => out.push(text(s("Loading\u{2026}"), Tone::Faint)),
    }

    // Usage limits (unless the sidebar's USAGE section already shows them).
    if !i.show_usage {
        return out;
    }
    out.push(PRow::Section(s("USAGE LIMITS")));
    for row in i.usage_rows {
        match row {
            usage::Row::Provider { name, right } => {
                out.push(PRow::Kv { label: name.clone(), value: right.clone().unwrap_or_default(), tone: Tone::Faint })
            },
            usage::Row::Note(n) => out.push(text(n.clone(), Tone::Warn)),
            usage::Row::Limit { label, pct, resets_unix, reset_in } => {
                let reset = match resets_unix {
                    Some(at) => Some(usage::fmt_countdown(at - i.now as i64)),
                    None => reset_in.clone(),
                };
                let pct_s = format!("{:.0}%", pct.clamp(0.0, 999.0));
                let right = match reset {
                    Some(r) => format!("{pct_s} \u{00b7} {r}"),
                    None => pct_s,
                };
                out.push(PRow::Bar { label: label.clone(), right, frac: pct / 100.0, tone: level_tone(*pct) });
            },
        }
    }
    if i.usage_rows.is_empty() {
        let msg = match i.usage {
            None => s("Loading\u{2026}"),
            Some(u) if u.loading => s("Loading usage\u{2026}"),
            Some(u) if u.report.is_none() => match &u.error {
                Some(e) => format!("Unavailable: {e}"),
                None => s("No usage yet"),
            },
            Some(_) => s("No accounts with limits"),
        };
        out.push(text(msg, Tone::Faint));
    } else if let Some(u) = i.usage.filter(|u| u.fetched_unix > 0) {
        let age = sidebar_geom::short_age(i.now.saturating_sub(u.fetched_unix));
        let age = if age == "now" { s("just now") } else { format!("{age} ago") };
        out.push(text(format!("updated {age}"), Tone::Faint));
    }

    out
}

// ---------------------------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------------------------

fn tone_rgb(t: Tone, pal: &StudioPalette) -> Rgb {
    match t {
        Tone::Primary => pal.text_primary,
        Tone::Muted => pal.text_muted,
        Tone::Faint => pal.text_faint(),
        Tone::Accent => pal.accent,
        Tone::Ok => pal.success,
        Tone::Warn => pal.warning,
        Tone::Danger => pal.danger,
    }
}

/// Height of a row in px.
fn row_h(r: &PRow, lh: f32) -> f32 {
    match r {
        PRow::Section(_) => lh + 10.0,
        PRow::Bar { .. } => lh + 7.0,
        _ => lh,
    }
}

/// Draw `rows` into panel rect `r` scrolled by `scroll` px (clamped and written back).
#[allow(clippy::too_many_arguments)]
pub fn draw(
    rows: &[PRow],
    r: PaneRect,
    scroll: &mut f32,
    cw: f32,
    ch: f32,
    pal: &StudioPalette,
    overlay: &mut WorkspaceRenderOverlay,
) {
    let bg = mix(pal.pane_bg, pal.text_primary, if pal.is_light { 0.025 } else { 0.03 });
    chrome::fill(&mut overlay.rects, r, bg);
    chrome::fill(&mut overlay.rects, PaneRect::new(r.x, r.y, 1.0, r.height), pal.border);
    let lh = (ch + 4.0).round();
    let pad = 14.0;
    let x = (r.x + pad).round();
    let cells = ((r.width - pad * 2.0) / cw).floor().max(6.0) as usize;
    let total: f32 = rows.iter().map(|row| row_h(row, lh)).sum::<f32>() + 16.0;
    let view = r.height - 8.0;
    *scroll = scroll.clamp(0.0, (total - view).max(0.0));
    let top = r.y + 6.0;
    let bottom = r.y + r.height - 4.0;
    let mut y = top - *scroll;
    let push = |overlay: &mut WorkspaceRenderOverlay, x: f32, y: f32, s: String, fg: Rgb| {
        overlay.text.push(OverlayTextLine { x: x.round(), y: y.round(), text: s, fg, bg });
    };
    let right_x = |n: usize| x + text_px(cells.saturating_sub(n), cw);
    let mut first = true;
    for row in rows {
        let h = row_h(row, lh);
        let (y0, y1) = (y, y + h);
        y += h;
        if y0 < top - 0.5 || y1 > bottom + 0.5 {
            first = false;
            continue;
        }
        match row {
            PRow::Section(t) => {
                if !first {
                    chrome::fill(&mut overlay.rects, PaneRect::new(x, y0 + 4.0, text_px(cells, cw), 1.0), pal.border);
                }
                push(overlay, x, y0 + 10.0 + (lh - ch) * 0.5, icons::clip_cells(t, cells), pal.text_faint());
            },
            PRow::Kv { label, value, tone } => {
                let ty = y0 + (lh - ch) * 0.5;
                let v = icons::clip_cells(value, cells.saturating_sub(4).max(1));
                let vw = icons::cells(&v);
                let room = cells.saturating_sub(vw + 1);
                push(overlay, x, ty, icons::clip_cells(label, room.max(1)), pal.text_muted);
                if vw > 0 && room >= 3 {
                    push(overlay, right_x(vw), ty, v, tone_rgb(*tone, pal));
                }
            },
            PRow::Bar { label, right, frac, tone } => {
                let ty = y0 + 1.0;
                let rw = icons::cells(right);
                push(overlay, x, ty, icons::clip_cells(label, cells.saturating_sub(rw + 1).max(1)), pal.text_muted);
                let col = tone_rgb(*tone, pal);
                let rfg = if *tone == Tone::Accent { pal.text_faint() } else { col };
                push(overlay, right_x(rw), ty, right.clone(), rfg);
                let bw = text_px(cells, cw).max(10.0);
                let by = (y0 + ch + 4.0).round();
                chrome::fill(&mut overlay.rects, PaneRect::new(x, by, bw, 3.0), pal.border);
                let fill = (bw * frac.clamp(0.0, 1.0)).round();
                if fill >= 1.0 {
                    chrome::fill(&mut overlay.rects, PaneRect::new(x, by, fill, 3.0), col);
                }
            },
            PRow::Text { text, tone } => {
                push(overlay, x, y0 + (lh - ch) * 0.5, icons::clip_cells(text, cells), tone_rgb(*tone, pal));
            },
            PRow::Commit { hash, subject, age } => {
                let ty = y0 + (lh - ch) * 0.5;
                let hw = icons::cells(hash);
                push(overlay, x, ty, hash.clone(), pal.accent);
                let aw = icons::cells(age);
                let room = cells.saturating_sub(hw + 1 + if aw > 0 { aw + 1 } else { 0 });
                push(overlay, x + text_px(hw + 1, cw), ty, icons::clip_cells(subject, room.max(1)), pal.text_primary);
                if aw > 0 {
                    push(overlay, right_x(aw), ty, age.clone(), pal.text_faint());
                }
            },
        }
        first = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SWARM: &str = r#"{"swarm_id":"session:session_ox_1","plan":{"items":[{"status":"completed"},{"status":"queued"},{"status":"running"}]},"coordinator_session_id":"session_ox_1","members":[
        {"session_id":"session_daisy_2","status":"running","friendly_name":"daisy","role":"agent"},
        {"session_id":"session_ox_1","status":"running","friendly_name":"ox","role":"coordinator"},
        {"session_id":"session_rose_3","status":"ready","task_label":"harness-panel","role":"agent"}]}"#;

    #[test]
    fn swarm_members_without_self_and_plan_progress() {
        let s = parse_swarm(SWARM, "session_ox_1").unwrap();
        assert_eq!(s.plan_done, 1);
        assert_eq!(s.plan_total, 3);
        let names: Vec<_> = s.members.iter().map(|m| (m.name.as_str(), m.status.as_str(), m.label.clone())).collect();
        assert_eq!(names, vec![("daisy", "running", None), ("rose", "ready", Some("harness-panel".into()))]);
        // A worker sees the coordinator, with its role.
        let w = parse_swarm(SWARM, "session_daisy_2").unwrap();
        assert!(w.members.iter().any(|m| m.name == "ox" && m.role.as_deref() == Some("coordinator")));
        assert!(parse_swarm("not json", "x").is_none());
    }

    #[test]
    fn git_log_lines() {
        let out = "abc1234\u{1f}1796000000\u{1f}Fix: a | b\nwarning: noise\ndef5678\u{1f}x\u{1f}Second\n";
        let c = parse_git_log(out);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], Commit { hash: "abc1234".into(), subject: "Fix: a | b".into(), time: 1_796_000_000 });
        assert_eq!(c[1].time, 0);
    }

    fn input<'a>(d: Option<&'a Details>, rows: &'a [usage::Row]) -> PanelInput<'a> {
        PanelInput { has_session: true, meter: None, details: d, usage: None, usage_rows: rows, queue: QueueInfo::default(), now: 1_796_000_100, show_usage: true }
    }

    #[test]
    fn rows_cover_every_section() {
        let mut report = SessionReport { id: "s".into(), model: Some("claude-opus".into()), ..Default::default() };
        report.totals.input = 12_000;
        report.totals.output = 3_400;
        report.totals.calls = 7;
        report.totals.last = Some(tokens::Usage { prompt_tokens: 50_000, ..Default::default() });
        let d = Details {
            report: Some(report),
            report_loaded: true,
            price: Some(Price { input: 1.0, output: 1.0, cache_read: 1.0, cache_write: 1.0 }),
            budget: 200_000,
            swarm: parse_swarm(SWARM, "session_ox_1"),
            commits: Some(Commits {
                branch: Some("main".into()),
                list: vec![Commit { hash: "abc1234".into(), subject: "Fix".into(), time: 1_796_000_000 }],
                error: None,
            }),
            cwd: Some(PathBuf::from(".")),
        };
        let limits = [usage::Row::Limit { label: "5h".into(), pct: 92.0, resets_unix: Some(1_796_003_700), reset_in: None }];
        let mut i = input(Some(&d), &limits);
        i.queue = QueueInfo { busy: true, queued: 2, elapsed: "1m 05s".into(), ..Default::default() };
        let rows = panel_rows(&i);
        let sections: Vec<_> = rows.iter().filter_map(|r| if let PRow::Section(s) = r { Some(s.as_str()) } else { None }).collect();
        assert_eq!(sections, vec!["CONTEXT", "TOKENS", "QUEUE", "SWARM", "COMMITS \u{00b7} main", "USAGE LIMITS"]);
        // Context falls back to the last call's prompt against the config budget.
        assert!(rows.iter().any(|r| matches!(r, PRow::Bar { label, right, .. } if label == "50.0k / 200k" && right == "25%")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Kv { label, value, .. } if label == "Input" && value == "12.0k")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Kv { label, .. } if label == "Cost (approx.)")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Bar { right, tone: Tone::Danger, .. } if right == "92% \u{00b7} 1h 00m")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Kv { value, tone: Tone::Accent, .. } if value == "Working \u{00b7} 1m 05s")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Kv { value, .. } if value == "2 messages")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Kv { label, value, tone: Tone::Ok } if label == "rose \u{00b7} harness-panel" && value == "ready")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Commit { hash, age, .. } if hash == "abc1234" && age == "1m")));
        // Sidebar USAGE section visible: the panel drops its duplicate USAGE LIMITS.
        i.show_usage = false;
        let rows = panel_rows(&i);
        assert!(!rows.iter().any(|r| matches!(r, PRow::Section(s) if s == "USAGE LIMITS")));
        assert!(!rows.iter().any(|r| matches!(r, PRow::Bar { right, .. } if right == "92% \u{00b7} 1h 00m")));
        assert!(rows.iter().any(|r| matches!(r, PRow::Section(s) if s == "CONTEXT")));
    }

    #[test]
    fn rows_before_anything_loaded() {
        let rows = panel_rows(&input(None, &[]));
        let texts: Vec<_> = rows.iter().filter_map(|r| if let PRow::Text { text, .. } = r { Some(text.as_str()) } else { None }).collect();
        assert!(texts.contains(&"No context data yet"));
        assert!(texts.contains(&"No queued messages"));
        assert!(texts.iter().filter(|t| t.starts_with("Loading")).count() >= 3);
        // The live screen meter wins over the recorded call.
        let mut i = input(None, &[]);
        i.meter = Some(Meter { used: 100_000, budget: 400_000, live: true });
        let rows = panel_rows(&i);
        assert!(rows.iter().any(|r| matches!(r, PRow::Text { text, .. } if text.starts_with("live"))));
    }

    #[test]
    fn short_session_names() {
        assert_eq!(short_session("session_fox_1796_ab"), "fox");
        assert_eq!(short_session("weird"), "weird");
    }
}
