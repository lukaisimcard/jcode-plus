//! Harness view: a T3 Code-style native chat view of a jcode pane, switchable with the plain
//! terminal view (Ctrl+Shift+H, the status bar pill, the pane header button, or Settings >
//! jcode View for the default).
//!
//! The jcode process keeps running in the pane's PTY either way, so switching is instant and
//! lossless. The timeline is read from the pane's session transcript
//! (`~/.jcode/sessions/<id>.json` plus the append-only `.journal.jsonl`, which jcode writes
//! after every message and tool call) by one background watcher thread: the snapshot is
//! parsed only when it changes and the journal is read incrementally from the last offset.
//! The UI thread only clones an `Arc` and lays out text once per change and width.
//!
//! The composer types into the same jcode prompt the terminal shows (bracketed paste plus
//! Enter, encoded for the pane's keyboard mode), so sending while a turn runs queues exactly
//! like typing in the terminal does.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::de::{Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use winit::event::{KeyEvent, MouseScrollDelta};
use winit::keyboard::{Key, ModifiersState, NamedKey};

use alacritty_terminal::event::Event as TerminalEvent;
use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::term::TermMode;

use crate::display::color::Rgb;
use crate::display::{OverlayTextLine, WorkspaceRenderOverlay};
use crate::event::{EventProxy, EventType};
use crate::workspace::chrome::{self, is_hover, mix, text_px};
use crate::workspace::icons;
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::stop_queue::enter_bytes;
use crate::workspace::theme::StudioPalette;
use crate::workspace::ext_views::{screen_usage, Meter};
use crate::workspace::harness_attach::{self, Clip};
use crate::workspace::harness_panel::{self, MIN_MAIN_COLS, PANEL_COLS};
use crate::workspace::{session_store, usage, PaneKind, Workspace, WorkspaceInputResult};

/// Watcher poll interval (stat only; reads happen on change).
const POLL: Duration = Duration::from_millis(250);
/// Stop watching a session this long after the last frame that showed it.
const IDLE_DROP: Duration = Duration::from_secs(20);
/// Timeline items kept (oldest dropped).
const MAX_ITEMS: usize = 800;
/// Max chars kept per text item.
const MAX_TEXT: usize = 24 * 1024;
const MAX_DRAFT: usize = 32 * 1024;
/// Composer lines shown before it scrolls.
const COMPOSER_MAX_LINES: usize = 8;
/// Timeline column width cap in cells (T3-style centered reading column).
const MAX_COLS: usize = 110;
/// Details panel context meter re-read interval (screen scan of jcode's status line).
const METER_EVERY: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------------------------

/// Default view of jcode panes (Settings "jcode View").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum JcodeView {
    #[default]
    Terminal,
    Harness,
}

impl JcodeView {
    pub fn next(self) -> Self {
        match self {
            Self::Terminal => Self::Harness,
            Self::Harness => Self::Terminal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Harness => "Harness",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Timeline model
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Ok,
    Err,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    User(String),
    Assistant(String),
    /// Model reasoning (Anthropic thinking, OpenAI reasoning summaries, reasoning traces).
    Thinking(String),
    /// System-injected user-role message (background task, DM, reminder): a compact card.
    Notice { label: String, text: String },
    Tool {
        name: String,
        detail: String,
        state: ToolState,
        /// First meaningful line of the result (error line for failures).
        result: String,
        /// Wall time reported by jcode for the result message.
        ms: Option<u64>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub items: Vec<Item>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub provider_key: Option<String>,
    /// Changes whenever `items` does (layout cache key).
    pub rev: u64,
}

/// Compact form of one transcript message.
#[derive(Clone, Debug, Default)]
struct CMsg {
    id: Option<String>,
    role: String,
    texts: Vec<String>,
    images: usize,
    tools: Vec<(String, String, String)>,
    /// (tool_use_id, is_error, snippet)
    results: Vec<(String, bool, String)>,
    thinking: Vec<String>,
    /// `<system-reminder>` bodies (shown only when the message has no real text).
    reminders: Vec<String>,
    display_role: Option<String>,
    ms: Option<u64>,
}

#[derive(Deserialize, Default)]
struct Doc {
    #[serde(default)]
    messages: Vec<RawMsg>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider_key: Option<String>,
}

#[derive(Deserialize, Default)]
struct Meta {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider_key: Option<String>,
}

#[derive(Deserialize, Default)]
struct JournalLine {
    #[serde(default)]
    meta: Option<Meta>,
    #[serde(default)]
    append_messages: Vec<RawMsg>,
}

#[derive(Deserialize, Default)]
struct RawMsg {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    role: String,
    #[serde(default)]
    display_role: Option<String>,
    #[serde(default, deserialize_with = "de_blocks")]
    content: Vec<RawBlock>,
    #[serde(default)]
    tool_duration_ms: Option<u64>,
}

#[derive(Deserialize, Default)]
struct RawBlock {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<serde_json::Value>,
    #[serde(default)]
    tool_use_id: Option<String>,
    #[serde(default)]
    is_error: Option<bool>,
    #[serde(default)]
    content: Option<serde_json::Value>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    summary: Option<serde_json::Value>,
}

/// `content` is normally a block list; accept a bare string (or null) too.
fn de_blocks<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<RawBlock>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Vec<RawBlock>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("message content")
        }

        fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
            Ok(vec![RawBlock { kind: "text".into(), text: Some(s.to_string()), ..Default::default() }])
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(b) = seq.next_element::<RawBlock>()? {
                out.push(b);
            }
            Ok(out)
        }
    }
    d.deserialize_any(V)
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &s[..cut])
}

fn one_line(s: &str, max: usize) -> String {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let joined = line.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&joined, max)
}

/// Short human description of a tool call from its input.
fn tool_detail(input: Option<&serde_json::Value>) -> String {
    let Some(obj) = input.and_then(|v| v.as_object()) else { return String::new() };
    for key in ["intent", "description", "command", "file_path", "path", "query", "pattern", "url", "action", "name"] {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
            return one_line(s, 200);
        }
    }
    String::new()
}

fn result_text(b: &RawBlock) -> &str {
    match b.content.as_ref() {
        Some(serde_json::Value::String(s)) => s.as_str(),
        Some(serde_json::Value::Array(a)) => {
            a.first().and_then(|v| v.get("text")).and_then(|v| v.as_str()).unwrap_or("")
        },
        _ => "",
    }
}

fn result_is_error(b: &RawBlock) -> bool {
    if b.is_error == Some(true) {
        return true;
    }
    let t = result_text(b).trim_start();
    t.starts_with("Error:") || t.starts_with("error:") || t.starts_with("Error executing")
}

/// One-line summary of a tool result: the error line for failures, otherwise the first
/// line that says something (skipping jcode's `[tool timing: ...]` preamble and fences).
fn result_snippet(text: &str, err: bool) -> String {
    let mut lines = text.lines().map(str::trim).filter(|l| {
        !l.is_empty() && !l.starts_with("[tool timing") && !l.starts_with("```") && !l.starts_with("---")
    });
    let pick = if err {
        let all: Vec<&str> = lines.collect();
        all.iter().find(|l| l.to_ascii_lowercase().contains("error")).or(all.first()).copied()
    } else {
        lines.next()
    };
    one_line(pick.unwrap_or(""), 160)
}

/// Strip `<system-reminder>` tags and return the inner text.
fn strip_reminder(t: &str) -> String {
    t.replace("<system-reminder>", "").replace("</system-reminder>", "").trim().to_string()
}

fn compact(m: RawMsg) -> Option<CMsg> {
    let mut c = CMsg { id: m.id, role: m.role, display_role: m.display_role, ms: m.tool_duration_ms, ..Default::default() };
    for b in m.content {
        match b.kind.as_str() {
            "text" => {
                let t = b.text.as_deref().map(str::trim).unwrap_or("");
                if t.starts_with("<system-reminder>") {
                    c.reminders.push(clip(&strip_reminder(t), MAX_TEXT));
                } else if !t.is_empty() {
                    c.texts.push(clip(t, MAX_TEXT));
                }
            },
            "anthropic_thinking" | "thinking" => {
                let t = b.thinking.as_deref().or(b.text.as_deref()).map(str::trim).unwrap_or("");
                if !t.is_empty() {
                    c.thinking.push(clip(t, MAX_TEXT));
                }
            },
            "reasoning" | "reasoning_trace" => {
                let t = b.text.as_deref().map(str::trim).unwrap_or("");
                if !t.is_empty() {
                    c.thinking.push(clip(t, MAX_TEXT));
                }
            },
            "open_a_i_reasoning" | "openai_reasoning" | "open_ai_reasoning" => {
                let parts: Vec<String> = match b.summary.as_ref() {
                    Some(serde_json::Value::Array(a)) => a
                        .iter()
                        .filter_map(|v| v.as_str().or_else(|| v.get("text").and_then(|t| t.as_str())))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                    Some(serde_json::Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
                    _ => Vec::new(),
                };
                if !parts.is_empty() {
                    c.thinking.push(clip(&parts.join("\n\n"), MAX_TEXT));
                }
            },
            "image" => c.images += 1,
            "tool_use" => {
                let detail = tool_detail(b.input.as_ref());
                c.tools.push((b.id.unwrap_or_default(), b.name.unwrap_or_else(|| "tool".into()), detail));
            },
            "tool_result" => {
                let err = result_is_error(&b);
                let snip = result_snippet(result_text(&b), err);
                c.results.push((b.tool_use_id.unwrap_or_default(), err, snip));
            },
            _ => {},
        }
    }
    Some(c)
}

/// Notice card label for a user-role message jcode injected (None: a real user prompt).
fn notice_label(display_role: Option<&str>, text: &str) -> Option<String> {
    match display_role {
        Some("background_task") => return Some("Background task".into()),
        Some("file_activity") => return Some("File activity".into()),
        Some("system") => {},
        _ => {},
    }
    // `[2026-12-02T02:37:45.963Z] DM from ox: ...`
    let body = strip_timestamp(text);
    if let Some(rest) = body.strip_prefix("DM from ") {
        let who = rest.split([':', ' ']).next().unwrap_or("").trim();
        return Some(if who.is_empty() { "DM".into() } else { format!("DM from {who}") });
    }
    let lower = body.trim_start_matches(['*', '_', '[', ' ']).to_ascii_lowercase();
    if lower.starts_with("background task") {
        return Some("Background task".into());
    }
    if lower.starts_with("no output captured yet") {
        return Some("Background task".into());
    }
    if lower.starts_with("you have ") && lower.contains("incomplete todo") {
        return Some("Todo reminder".into());
    }
    if lower.starts_with("attached image associated with") {
        return Some("Tool image".into());
    }
    if lower.starts_with("channel message") || lower.starts_with("broadcast from") || lower.starts_with("swarm ") {
        return Some("Swarm".into());
    }
    if display_role == Some("system") {
        return Some("System".into());
    }
    None
}

/// Drop a leading `[timestamp] ` some injected messages carry.
fn strip_timestamp(t: &str) -> &str {
    let t = t.trim_start();
    if let Some(rest) = t.strip_prefix('[') {
        if let Some(end) = rest.find("] ") {
            let stamp = &rest[..end];
            if stamp.len() >= 10 && stamp.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
                return rest[end + 2..].trim_start();
            }
        }
    }
    t
}

/// Card body: markdown emphasis removed, a little shorter than a bubble.
fn notice_text(text: &str) -> String {
    let t = strip_timestamp(text);
    let t = t.strip_prefix("DM from ").map_or(t, |r| r.split_once(':').map_or(r, |(_, b)| b.trim_start()));
    clip(&t.replace("**", "").replace("`", ""), 4000)
}

/// Build timeline items from transcript messages (deduplicated by message id).
fn build_items<'a>(msgs: impl IntoIterator<Item = &'a CMsg>) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let mut seen = HashSet::new();
    let mut tool_at: HashMap<String, usize> = HashMap::new();
    for m in msgs {
        if let Some(id) = &m.id {
            if !seen.insert(id.as_str()) {
                continue;
            }
        }
        for (id, err, snip) in &m.results {
            if let Some(&i) = tool_at.get(id) {
                if let Some(Item::Tool { state, result, ms, .. }) = items.get_mut(i) {
                    *state = if *err { ToolState::Err } else { ToolState::Ok };
                    *result = snip.clone();
                    // jcode records one duration per result message: exact for single calls.
                    if m.results.len() == 1 {
                        *ms = m.ms;
                    }
                }
            }
        }
        let text = m.texts.join("\n\n");
        match m.role.as_str() {
            "user" => {
                let label = notice_label(m.display_role.as_deref(), &text);
                if let Some(label) = label.filter(|_| !text.is_empty()) {
                    items.push(Item::Notice { label, text: notice_text(&text) });
                } else if !text.is_empty() || m.images > 0 {
                    let mut t = text;
                    if m.images > 0 {
                        let tag = if m.images == 1 { "[image]".to_string() } else { format!("[{} images]", m.images) };
                        t = if t.is_empty() { tag } else { format!("{t}\n{tag}") };
                    }
                    items.push(Item::User(t));
                } else if let Some(r) = m.reminders.iter().find(|r| !r.is_empty()) {
                    // A message that is only injected context (no prompt of its own).
                    items.push(Item::Notice { label: "System reminder".into(), text: notice_text(r) });
                }
            },
            "assistant" => {
                for t in &m.thinking {
                    items.push(Item::Thinking(t.clone()));
                }
                if !text.is_empty() {
                    items.push(Item::Assistant(text));
                }
                for (id, name, detail) in &m.tools {
                    if !id.is_empty() {
                        tool_at.insert(id.clone(), items.len());
                    }
                    items.push(Item::Tool {
                        name: name.clone(),
                        detail: detail.clone(),
                        state: ToolState::Running,
                        result: String::new(),
                        ms: None,
                    });
                }
            },
            _ => {},
        }
    }
    if items.len() > MAX_ITEMS {
        items.drain(..items.len() - MAX_ITEMS);
    }
    items
}

/// Parse a session snapshot plus journal text into a timeline (tests only, the watcher is incremental).
#[cfg(test)]
pub fn parse_timeline(json: &str, journal: Option<&str>) -> Timeline {
    let doc = serde_json::from_str::<Doc>(json).unwrap_or_default();
    let mut title = doc.title;
    let mut model = doc.model;
    let mut provider_key = doc.provider_key;
    let mut msgs: Vec<CMsg> = doc.messages.into_iter().filter_map(compact).collect();
    for line in journal.unwrap_or("").lines() {
        if let Some((m, meta)) = parse_journal_line(line) {
            if let Some(meta) = meta {
                title = meta.title.or(title);
                model = meta.model.or(model);
                provider_key = meta.provider_key.or(provider_key);
            }
            msgs.extend(m);
        }
    }
    Timeline { items: build_items(&msgs), title, model, provider_key, rev: next_rev() }
}

fn parse_journal_line(line: &str) -> Option<(Vec<CMsg>, Option<Meta>)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let j = serde_json::from_str::<JournalLine>(line).ok()?;
    Some((j.append_messages.into_iter().filter_map(compact).collect(), j.meta))
}

static REV: AtomicU64 = AtomicU64::new(1);

fn next_rev() -> u64 {
    REV.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------------------------
// Background watcher
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Watched {
    wake: Option<EventProxy>,
    last_req: Option<Instant>,
    json_stamp: Option<(u64, u64)>,
    journal_off: u64,
    snap: Vec<CMsg>,
    journal: Vec<CMsg>,
    title: Option<String>,
    model: Option<String>,
    provider_key: Option<String>,
    timeline: Option<Arc<Timeline>>,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Watched>,
    thread: bool,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
    STATE.get_or_init(|| Mutex::new(State::default())).lock().unwrap_or_else(|e| e.into_inner())
}

fn sessions_dir() -> PathBuf {
    crate::workspace::jconfig::jcode_home().unwrap_or_else(|| PathBuf::from(".jcode")).join("sessions")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Current timeline of session `id` (None until first loaded). Registers the session with the
/// watcher, which wakes `wake`'s window whenever the transcript changes. Never blocks on IO.
pub fn timeline(id: &str, wake: Option<&EventProxy>) -> Option<Arc<Timeline>> {
    if !valid_id(id) {
        return None;
    }
    let mut st = state();
    let w = st.sessions.entry(id.to_string()).or_default();
    w.last_req = Some(Instant::now());
    if let Some(wake) = wake {
        w.wake = Some(wake.clone());
    }
    let out = w.timeline.clone();
    if !st.thread {
        st.thread = std::thread::Builder::new().name("jcode-harness-watch".into()).spawn(watch_loop).is_ok();
    }
    out
}

fn watch_loop() {
    let dir = sessions_dir();
    loop {
        std::thread::sleep(POLL);
        let ids: Vec<String> = {
            let mut st = state();
            st.sessions.retain(|_, w| w.last_req.is_some_and(|t| t.elapsed() < IDLE_DROP));
            st.sessions.keys().cloned().collect()
        };
        for id in ids {
            refresh(&dir, &id);
        }
    }
}

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let m = fs::metadata(path).ok()?;
    let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
    Some((mtime, m.len()))
}

/// Re-read whatever changed for session `id` and publish a new timeline.
fn refresh(dir: &Path, id: &str) {
    let json = dir.join(format!("{id}.json"));
    let journal = dir.join(format!("{id}.journal.jsonl"));
    let (old_stamp, off, loaded) = {
        let st = state();
        let Some(w) = st.sessions.get(id) else { return };
        (w.json_stamp, w.journal_off, w.timeline.is_some())
    };
    let stamp = file_stamp(&json);
    let jlen = fs::metadata(&journal).map_or(0, |m| m.len());
    let json_changed = stamp != old_stamp;
    let journal_reset = jlen < off;
    if !json_changed && !journal_reset && jlen == off && loaded {
        return;
    }

    let snap = if json_changed {
        let doc = fs::read_to_string(&json).ok().and_then(|t| serde_json::from_str::<Doc>(&t).ok());
        Some(doc.map_or((Vec::new(), None, None, None), |d| {
            (d.messages.into_iter().filter_map(compact).collect(), d.title, d.model, d.provider_key)
        }))
    } else {
        None
    };
    let start = if journal_reset { 0 } else { off };
    let (new_msgs, metas, consumed) = read_journal(&journal, start);

    let wake = {
        let mut st = state();
        let Some(w) = st.sessions.get_mut(id) else { return };
        if let Some((msgs, title, model, provider_key)) = snap {
            w.snap = msgs;
            w.title = title.or(w.title.take());
            w.model = model.or(w.model.take());
            w.provider_key = provider_key.or(w.provider_key.take());
            w.json_stamp = stamp;
        }
        if journal_reset {
            w.journal.clear();
        }
        w.journal.extend(new_msgs);
        w.journal_off = start + consumed;
        for m in metas {
            if m.title.is_some() {
                w.title = m.title;
            }
            if m.provider_key.is_some() {
                w.provider_key = m.provider_key;
            }
            if m.model.is_some() {
                w.model = m.model;
            }
        }
        let items = build_items(w.snap.iter().chain(w.journal.iter()));
        let changed = w.timeline.as_ref().is_none_or(|t| t.items != items || t.title != w.title || t.model != w.model || t.provider_key != w.provider_key);
        if changed {
            w.timeline = Some(Arc::new(Timeline {
                items,
                title: w.title.clone(),
                model: w.model.clone(),
                provider_key: w.provider_key.clone(),
                rev: next_rev(),
            }));
        }
        changed.then(|| w.wake.clone()).flatten()
    };
    if let Some(w) = wake {
        w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
    }
}

/// Complete journal lines from byte `start`: (messages, metas, bytes consumed).
fn read_journal(path: &Path, start: u64) -> (Vec<CMsg>, Vec<Meta>, u64) {
    let mut buf = Vec::new();
    if let Ok(mut f) = fs::File::open(path) {
        if f.seek(SeekFrom::Start(start)).is_ok() {
            let _ = f.read_to_end(&mut buf);
        }
    }
    // Only whole lines: jcode may be mid-write.
    let Some(end) = buf.iter().rposition(|&b| b == b'\n').map(|i| i + 1) else {
        return (Vec::new(), Vec::new(), 0);
    };
    let text = String::from_utf8_lossy(&buf[..end]);
    let (mut msgs, mut metas) = (Vec::new(), Vec::new());
    for line in text.lines() {
        if let Some((m, meta)) = parse_journal_line(line) {
            msgs.extend(m);
            metas.extend(meta);
        }
    }
    (msgs, metas, end as u64)
}

// ---------------------------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    User,
    Assistant,
    Heading,
    Code,
    Tool(ToolState),
    /// Dim result snippet under a tool line.
    ToolOut(ToolState),
    /// Body line of an expanded thinking block.
    Thinking,
    /// Clickable header of a collapsible block (`true`: expanded).
    Fold(FoldKind, bool),
    /// Body line of an expanded notice card.
    Notice,
    Blank,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldKind {
    Thinking,
    /// A run of tool calls; the state is the worst one (Running > Err > Ok).
    Tools(ToolState),
    Notice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// Tool name (Tool lines) or block title (Fold lines), drawn before `text`.
    pub label: String,
    pub style: Style,
    /// Lines of one bubble / code block share a group (one background).
    pub group: u32,
    /// User bubble width in cells.
    pub bubble: u16,
    /// Fold toggle key (0: not clickable).
    pub key: u64,
    /// Right-aligned dim text (tool duration, run summary).
    pub meta: String,
    /// Left indent in cells (items inside an expanded tool run).
    pub indent: u16,
}

fn blank() -> Line {
    Line {
        text: String::new(),
        label: String::new(),
        style: Style::Blank,
        group: 0,
        bubble: 0,
        key: 0,
        meta: String::new(),
        indent: 0,
    }
}

fn styled(text: String, style: Style) -> Line {
    Line { text, style, ..blank() }
}

fn cell_w(c: char) -> usize {
    icons::cells(c.encode_utf8(&mut [0; 4]))
}

/// Word-wrap one paragraph to `cols` cells (hard-breaking long words).
pub fn wrap(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(4);
    let mut out = Vec::new();
    let mut line = String::new();
    let mut w = 0;
    for word in text.split(' ') {
        let ww: usize = word.chars().map(cell_w).sum();
        let sep = usize::from(!line.is_empty());
        if w + sep + ww <= cols {
            if sep == 1 {
                line.push(' ');
            }
            line.push_str(word);
            w += sep + ww;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
            w = 0;
        }
        for c in word.chars() {
            let cw = cell_w(c);
            if w + cw > cols {
                out.push(std::mem::take(&mut line));
                w = 0;
            }
            line.push(c);
            w += cw;
        }
    }
    out.push(line);
    out
}

/// Hard-wrap a code line (no word breaks, tabs expanded).
fn wrap_code(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(4);
    let text = text.replace('\t', "    ");
    let mut out = Vec::new();
    let mut line = String::new();
    let mut w = 0;
    for c in text.chars() {
        let cw = cell_w(c);
        if w + cw > cols {
            out.push(std::mem::take(&mut line));
            w = 0;
        }
        line.push(c);
        w += cw;
    }
    out.push(line);
    out
}

/// Strip inline markdown emphasis that would only add noise in a monospace view.
fn inline_md(s: &str) -> String {
    s.replace("**", "").replace("__", "")
}

fn layout_assistant(text: &str, cols: usize, group: &mut u32, out: &mut Vec<Line>) {
    let mut in_code = false;
    let mut code_group = 0;
    let mut last_blank = true;
    for raw in text.lines() {
        let trimmed = raw.trim_end();
        if trimmed.trim_start().starts_with("```") {
            in_code = !in_code;
            if in_code {
                *group += 1;
                code_group = *group;
            }
            continue;
        }
        if in_code {
            for l in wrap_code(trimmed, cols.saturating_sub(2)) {
                out.push(Line { text: l, style: Style::Code, group: code_group, ..blank() });
            }
            last_blank = false;
            continue;
        }
        if trimmed.trim().is_empty() {
            if !last_blank {
                out.push(blank());
                last_blank = true;
            }
            continue;
        }
        last_blank = false;
        let t = trimmed.trim_start();
        if let Some(h) = t.strip_prefix('#') {
            let h = inline_md(h.trim_start_matches('#').trim());
            for l in wrap(&h, cols) {
                out.push(styled(l, Style::Heading));
            }
            continue;
        }
        // Bullets / numbered items wrap with a hanging indent.
        let indent_cells = trimmed.len() - t.len();
        let marker = ["- ", "* ", "+ "].iter().find(|m| t.starts_with(**m)).map(|_| 2).or_else(|| {
            let digits = t.chars().take_while(char::is_ascii_digit).count();
            (digits > 0 && t[digits..].starts_with(". ")).then_some(digits + 2)
        });
        let body = inline_md(t);
        let (first_prefix, hang) = match marker {
            Some(n) => {
                let bullet = if n == 2 { "\u{2022} ".to_string() } else { body[..n].to_string() };
                (format!("{}{}", " ".repeat(indent_cells.min(8)), bullet), indent_cells.min(8) + n)
            },
            None => (String::new(), 0),
        };
        let content = if marker.is_some() { body[marker.unwrap_or(0)..].to_string() } else { body };
        let avail = cols.saturating_sub(hang).max(8);
        for (i, l) in wrap(&content, avail).into_iter().enumerate() {
            let prefix = if i == 0 { first_prefix.clone() } else { " ".repeat(hang) };
            out.push(styled(format!("{prefix}{l}"), Style::Assistant));
        }
    }
}

/// Stable fold key for a block (never 0).
fn fold_key(tag: u8, idx: usize, s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (tag, idx, s).hash(&mut h);
    h.finish() | 1
}

/// One-cell glyph per tool family.
pub fn tool_glyph(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    match n.as_str() {
        "bash" | "shell" | "powershell" | "cmd" | "exec" | "run" => "\u{276f}",
        "read" | "view" | "cat" | "open" => "\u{2261}",
        "edit" | "multiedit" | "apply_patch" | "patch" | "str_replace" => "\u{00b1}",
        "write" | "create" => "+",
        "agentgrep" | "grep" | "glob" | "find" | "search" | "ls" | "session_search" | "conversation_search" => "\u{2315}",
        "web_search" | "webfetch" | "web_fetch" | "browser" | "fetch" => "\u{25cd}",
        "todo" | "todowrite" | "todo_write" => "\u{2630}",
        "swarm" | "communicate" | "task" | "agent" | "subagent" => "\u{21c4}",
        "bg" | "background" | "wait" => "\u{25d4}",
        "batch" | "codemode" => "\u{2237}",
        "memory" | "remember" => "\u{25c8}",
        _ if n.starts_with("mcp") => "\u{25c6}",
        _ => "\u{25c6}",
    }
}

/// Compact duration: `420ms`, `3.4s`, `2m 05s`.
pub fn fmt_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m {:02}s", ms / 60_000, (ms / 1000) % 60)
    }
}

/// Lines a tool run collapses into once it has this many calls.
const RUN_FOLD: usize = 3;
/// Thinking body lines shown when expanded (live: the newest tail).
const THINK_MAX: usize = 60;
const THINK_LIVE: usize = 14;

/// Lay out timeline items for a column `cols` cells wide. `flipped` holds fold keys the
/// user toggled away from their default; `live` (a turn is running) expands the newest
/// thinking block and tool run of the current turn.
pub fn layout(items: &[Item], cols: usize, flipped: &HashSet<u64>, live: bool) -> Vec<Line> {
    let cols = cols.max(12);
    let mut out = Vec::new();
    let mut group = 0u32;
    let mut prev_tool = false;
    let live_from = items.iter().rposition(|i| matches!(i, Item::User(_))).map_or(0, |i| i + 1);
    let live_think = if live {
        items.iter().rposition(|i| matches!(i, Item::Thinking(_))).filter(|&i| i >= live_from)
    } else {
        None
    };
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Item::User(text) => {
                if !out.is_empty() {
                    out.push(blank());
                }
                group += 1;
                let max = (cols * 4 / 5).max(10) - 2;
                let mut lines = Vec::new();
                for para in text.lines() {
                    lines.extend(wrap(&para.replace('\t', "    "), max));
                }
                let width = lines.iter().map(|l| icons::cells(l)).max().unwrap_or(0) + 2;
                for l in lines {
                    out.push(Line { text: l, style: Style::User, group, bubble: width as u16, ..blank() });
                }
                out.push(blank());
                prev_tool = false;
                i += 1;
            },
            Item::Assistant(text) => {
                if prev_tool {
                    out.push(blank());
                }
                layout_assistant(text, cols, &mut group, &mut out);
                out.push(blank());
                prev_tool = false;
                i += 1;
            },
            Item::Notice { label, text } => {
                if prev_tool {
                    out.push(blank());
                }
                group += 1;
                let key = fold_key(b'n', i, text);
                let open = flipped.contains(&key);
                let room = cols.saturating_sub(icons::cells(label) + 8);
                let first = one_line(text, 400);
                let first = first.trim_start_matches(['#', ' ']);
                // "Background task · Background task ..." reads twice: drop the echoed label.
                let first = match first.get(..label.len()) {
                    Some(p) if p.eq_ignore_ascii_case(label) => first[label.len()..].trim_start_matches([' ', ':', '-']),
                    _ => first,
                };
                let preview = if open { String::new() } else { icons::clip_cells(first, room) };
                out.push(Line {
                    text: preview,
                    label: label.clone(),
                    style: Style::Fold(FoldKind::Notice, open),
                    group,
                    key,
                    ..blank()
                });
                if open {
                    let mut body: Vec<String> = Vec::new();
                    for para in text.lines() {
                        body.extend(wrap(&para.replace('\t', "    "), cols.saturating_sub(6)));
                    }
                    let more = body.len().saturating_sub(40);
                    body.truncate(40);
                    if more > 0 {
                        body.push(format!("\u{2026} {more} more lines"));
                    }
                    for l in body {
                        out.push(Line { text: l, style: Style::Notice, group, ..blank() });
                    }
                }
                out.push(blank());
                prev_tool = false;
                i += 1;
            },
            Item::Tool { .. } | Item::Thinking(_) => {
                let mut j = i;
                while j < items.len() && matches!(items[j], Item::Tool { .. } | Item::Thinking(_)) {
                    j += 1;
                }
                let run = &items[i..j];
                let tools: Vec<(&str, ToolState, Option<u64>)> = run
                    .iter()
                    .filter_map(|it| match it {
                        Item::Tool { name, state, ms, .. } => Some((name.as_str(), *state, *ms)),
                        _ => None,
                    })
                    .collect();
                if tools.len() >= RUN_FOLD {
                    let key = fold_key(b'g', i, tools[0].0);
                    let run_live = live && j == items.len();
                    let open = run_live != flipped.contains(&key);
                    let worst = if tools.iter().any(|t| t.1 == ToolState::Running) {
                        ToolState::Running
                    } else if tools.iter().any(|t| t.1 == ToolState::Err) {
                        ToolState::Err
                    } else {
                        ToolState::Ok
                    };
                    // "bash x3 · read x2 · edit"
                    let mut names: Vec<(&str, usize)> = Vec::new();
                    for t in &tools {
                        match names.iter_mut().find(|n| n.0 == t.0) {
                            Some(n) => n.1 += 1,
                            None => names.push((t.0, 1)),
                        }
                    }
                    let summary = names
                        .iter()
                        .map(|(n, c)| if *c > 1 { format!("{n} \u{00d7}{c}") } else { n.to_string() })
                        .collect::<Vec<_>>()
                        .join(" \u{00b7} ");
                    let errs = tools.iter().filter(|t| t.1 == ToolState::Err).count();
                    let total: u64 = tools.iter().filter_map(|t| t.2).sum();
                    let mut meta = Vec::new();
                    if errs > 0 {
                        meta.push(format!("{errs} failed"));
                    }
                    if total > 0 {
                        meta.push(fmt_ms(total));
                    }
                    let meta = meta.join(" \u{00b7} ");
                    let label = format!("{} tool calls", tools.len());
                    let room = cols.saturating_sub(icons::cells(&label) + icons::cells(&meta) + 7);
                    out.push(Line {
                        text: icons::clip_cells(&summary, room),
                        label,
                        style: Style::Fold(FoldKind::Tools(worst), open),
                        key,
                        meta,
                        ..blank()
                    });
                    if open {
                        for (k, it) in run.iter().enumerate() {
                            layout_activity(it, i + k, cols, 2, flipped, live_think, &mut out);
                        }
                    }
                } else {
                    for (k, it) in run.iter().enumerate() {
                        layout_activity(it, i + k, cols, 0, flipped, live_think, &mut out);
                    }
                }
                prev_tool = true;
                i = j;
            },
        }
    }
    while out.last().is_some_and(|l| l.style == Style::Blank) {
        out.pop();
    }
    out
}

/// One tool call or thinking block (inside a run).
fn layout_activity(
    item: &Item,
    idx: usize,
    cols: usize,
    indent: usize,
    flipped: &HashSet<u64>,
    live_think: Option<usize>,
    out: &mut Vec<Line>,
) {
    let cols = cols.saturating_sub(indent).max(12);
    let indent = indent as u16;
    match item {
        Item::Thinking(text) => {
            let key = fold_key(b't', idx, text);
            let live = live_think == Some(idx);
            let open = live != flipped.contains(&key);
            let label = "Thinking".to_string();
            let preview = if open {
                String::new()
            } else {
                icons::clip_cells(&inline_md(&one_line(text, 400)), cols.saturating_sub(icons::cells(&label) + 6))
            };
            out.push(Line { text: preview, label, style: Style::Fold(FoldKind::Thinking, open), key, indent, ..blank() });
            if open {
                let mut body: Vec<String> = Vec::new();
                for para in text.lines() {
                    let p = inline_md(para.trim_end());
                    if p.trim().is_empty() {
                        if body.last().is_some_and(|l| !l.is_empty()) {
                            body.push(String::new());
                        }
                        continue;
                    }
                    body.extend(wrap(&p.replace('\t', "    "), cols.saturating_sub(4)));
                }
                while body.last().is_some_and(String::is_empty) {
                    body.pop();
                }
                if live && body.len() > THINK_LIVE {
                    let cut = body.len() - THINK_LIVE;
                    body.drain(..cut);
                    body.insert(0, format!("\u{2026} {cut} earlier lines"));
                } else if body.len() > THINK_MAX {
                    let more = body.len() - THINK_MAX;
                    body.truncate(THINK_MAX);
                    body.push(format!("\u{2026} {more} more lines"));
                }
                for l in body {
                    out.push(Line { text: l, style: Style::Thinking, indent, ..blank() });
                }
            }
        },
        Item::Tool { name, detail, state, result, ms } => {
            let label = format!("{} {name}  ", tool_glyph(name));
            let meta = ms.map(fmt_ms).unwrap_or_default();
            let room = cols.saturating_sub(icons::cells(&label) + icons::cells(&meta) + 4);
            let text = icons::clip_cells(detail, room);
            out.push(Line { text, label, style: Style::Tool(*state), meta, indent, ..blank() });
            if !result.is_empty() && *state != ToolState::Running {
                let snip = icons::clip_cells(result, cols.saturating_sub(8));
                out.push(Line { text: format!("\u{21b3} {snip}"), style: Style::ToolOut(*state), indent: indent + 2, ..blank() });
            }
        },
        _ => {},
    }
}

// ---------------------------------------------------------------------------------------------
// Per-pane UI state
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
pub struct PaneHarness {
    pub draft: String,
    /// Lines scrolled up from the bottom.
    pub scroll: usize,
    /// Text sent from the composer, shown until it appears in the transcript.
    pending: Option<(String, Instant)>,
    /// (timeline rev, cols, fold rev, live, lines)
    layout: Option<(u64, usize, u64, bool, Arc<Vec<Line>>)>,
    /// Fold keys toggled away from their default, and a counter bumped on every toggle.
    flipped: HashSet<u64>,
    fold_rev: u64,
    /// Files to send with the next message (images become jcode `[image N]` attachments).
    pub attachments: Vec<PathBuf>,
    /// Short composer notice (attachment errors), shown for a few seconds.
    note: Option<(String, Instant)>,
    /// User items in the timeline when `pending` was sent (it landed once that grows).
    pending_users: usize,
    /// User items in the timeline last frame.
    last_users: usize,
    last_len: usize,
    /// Visible timeline lines in the last frame (page size).
    page: usize,
    /// Details panel scroll offset in px.
    panel_scroll: f32,
    /// Pane was wide enough for the details panel last frame.
    wide: bool,
    /// Last `used/budget` read from jcode's status line, and when.
    meter: Option<(Instant, Option<(u64, u64)>)>,
}

#[derive(Default)]
pub struct HarnessUi {
    pub panes: HashMap<PaneId, PaneHarness>,
    /// Terminal panes already given the default view.
    seen: HashSet<PaneId>,
    /// Click zones of the last frame.
    hits: Vec<(PaneRect, PaneId, Hit)>,
    /// Pane rects drawn in harness view last frame (mouse routing).
    rects: Vec<(PaneId, PaneRect)>,
    /// Details panel rects of the last frame (wheel routing).
    panels: Vec<(PaneId, PaneRect)>,
    /// User closed the details panel (panes wide enough to show it by default).
    panel_off: bool,
    /// User opened the details panel on a pane too narrow to show it by default.
    panel_peek: bool,
    /// Usage limit rows for the panel, keyed by the usage snapshot generation.
    usage_rows: (u64, Vec<usage::Row>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Send,
    Stop,
    Composer,
    Details,
    /// "+ Files" composer button.
    Files,
    /// Remove attachment chip `i`.
    Chip(usize),
    /// Toggle a collapsible timeline block.
    Fold(u64),
}

/// Bytes that put `text` in jcode's prompt and submit it. Newlines are kept inside a
/// bracketed paste (multi-line prompt), other control characters are dropped.
pub fn submit_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let bracketed = mode.contains(TermMode::BRACKETED_PASTE);
    let clean: String = text
        .chars()
        .map(|c| if c == '\n' && !bracketed { ' ' } else { c })
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let mut out = Vec::with_capacity(clean.len() + 24);
    if bracketed {
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
    } else {
        out.extend_from_slice(clean.as_bytes());
    }
    out.extend_from_slice(enter_bytes(mode));
    out
}

/// Bytes that hand `paths` to jcode the way a file drop on its terminal arrives: one
/// bracketed paste per path (jcode attaches images as `[image N]`, inserts other paths as
/// text), each followed by a separating space. Without bracketed paste the paths are typed.
pub fn attach_bytes(paths: &[PathBuf], mode: TermMode) -> Vec<u8> {
    let bracketed = mode.contains(TermMode::BRACKETED_PASTE);
    let mut out = Vec::new();
    for p in paths {
        let s: String = p.to_string_lossy().chars().filter(|c| !c.is_control()).collect();
        if bracketed {
            out.extend_from_slice(b"\x1b[200~");
            out.extend_from_slice(s.as_bytes());
            out.extend_from_slice(b"\x1b[201~");
            out.extend_from_slice(b"\x1b[200~ \x1b[201~");
        } else {
            out.extend_from_slice(s.as_bytes());
            out.push(b' ');
        }
    }
    out
}

/// Key hints under the composer: as many whole hints as fit in `cols` cells.
fn composer_hint(cols: usize) -> String {
    const HINTS: [&str; 2] = ["Enter send", "Shift+Enter newline"];
    let mut out = String::new();
    for h in HINTS {
        let sep = if out.is_empty() { "" } else { " \u{00b7} " };
        if icons::cells(&out) + icons::cells(sep) + icons::cells(h) > cols {
            break;
        }
        out.push_str(sep);
        out.push_str(h);
    }
    out
}

fn line_at<'a>(lines: &'a [Line], extra: &'a [Line], i: usize) -> &'a Line {
    if i < lines.len() { &lines[i] } else { &extra[i - lines.len()] }
}

impl Workspace {
    /// Whether pane `id` shows the harness view.
    pub fn harness_on(&self, id: PaneId) -> bool {
        self.harness.panes.contains_key(&id)
    }

    /// Focused pane when it is a jcode pane in harness view.
    pub fn harness_focused(&self) -> Option<PaneId> {
        let id = self.active_pane_id();
        (self.harness_on(id) && self.panes.get(&id).is_some_and(|p| p.is_terminal())).then_some(id)
    }

    /// Pane `id` is in harness view with its details panel showing (as of the last frame).
    pub fn harness_panel_open(&self, id: PaneId) -> bool {
        let h = &self.harness;
        h.panes.get(&id).is_some_and(|u| if u.wide { !h.panel_off } else { h.panel_peek })
    }

    /// Switch pane `id` between terminal and harness view. Returns the new state.
    pub fn set_harness(&mut self, id: PaneId, on: bool) -> bool {
        if !self.panes.get(&id).is_some_and(|p| p.is_terminal()) {
            return false;
        }
        self.harness.seen.insert(id);
        if on {
            self.harness.panes.entry(id).or_default();
        } else {
            self.harness.panes.remove(&id);
        }
        self.hover_dirty = true;
        on
    }

    /// Toggle the focused jcode pane (or the first visible one). Returns a toast message.
    pub fn toggle_harness_focused(&mut self) -> String {
        let id = self.active_pane_id();
        let target = if self.panes.get(&id).is_some_and(|p| p.is_terminal()) {
            Some(id)
        } else {
            self.last_pane_rects.iter().map(|(id, _)| *id).find(|id| self.panes.get(id).is_some_and(|p| p.is_terminal()))
        };
        match target {
            Some(id) => {
                let on = !self.harness_on(id);
                self.set_harness(id, on);
                if on { "Harness view" } else { "Terminal view" }.to_string()
            },
            None => "No jcode pane to switch".to_string(),
        }
    }

    /// Apply the Settings default to every jcode pane.
    pub fn apply_jcode_view_default(&mut self) {
        let on = self.profile.jcode_view == JcodeView::Harness;
        let ids: Vec<PaneId> = self.panes.iter().filter(|(_, p)| p.is_terminal()).map(|(id, _)| *id).collect();
        for id in ids {
            self.set_harness(id, on);
        }
    }

    /// New jcode panes start in the default view; closed panes are forgotten.
    pub(super) fn harness_sync(&mut self) {
        let on = self.profile.jcode_view == JcodeView::Harness;
        let panes = &self.panes;
        self.harness.panes.retain(|id, _| panes.get(id).is_some_and(|p| p.is_terminal()));
        self.harness.seen.retain(|id| panes.contains_key(id));
        let fresh: Vec<PaneId> =
            panes.iter().filter(|(id, p)| p.is_terminal() && !self.harness.seen.contains(id)).map(|(id, _)| *id).collect();
        for id in fresh {
            self.harness.seen.insert(id);
            if on {
                self.harness.panes.entry(id).or_default();
            }
        }
    }

    pub(super) fn harness_begin_frame(&mut self) {
        self.harness.hits.clear();
        self.harness.rects.clear();
        self.harness.panels.clear();
    }

    /// Area of a harness pane: the whole card below its header.
    pub(super) fn harness_rect(&self, outer: PaneRect, ui_ch: f32) -> PaneRect {
        let header_h = self.pane_header_height(ui_ch);
        PaneRect::new(outer.x + 1.0, outer.y + 1.0 + header_h, (outer.width - 2.0).max(1.0), (outer.height - 2.0 - header_h).max(1.0))
    }

    /// Draw pane `id` in harness view.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_harness(
        &mut self,
        id: PaneId,
        r: PaneRect,
        focused: bool,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        let cw = cw.max(1.0);
        let hover = self.hover_pos;
        let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) else { return };
        let busy = self.panes.get(&id).is_some_and(|p| p.is_busy());
        let wake = tp.event_proxy.clone();
        let session = session_store::pane_session(id);
        let tl = session.as_deref().and_then(|s| timeline(s, Some(&wake)));
        self.harness.rects.push((id, r));

        let bg = pal.pane_bg;
        let surface = mix(bg, pal.text_primary, if pal.is_light { 0.04 } else { 0.05 });
        let faint = pal.text_faint();
        chrome::fill(&mut overlay.rects, r, bg);

        let lh = (ch + 4.0).round();
        let text_y = |y: f32, h: f32| (y + (h - ch) * 0.5).round();
        let push = |overlay: &mut WorkspaceRenderOverlay, x: f32, y: f32, s: String, fg: Rgb, bg: Rgb| {
            overlay.text.push(OverlayTextLine { x: x.round(), y, text: s, fg, bg });
        };

        // --- Top bar: turn status (left) and the Details toggle (right). Title and model live
        // in the breadcrumb and the panel; the status bar pill switches to the terminal.
        let bar_h = (ch + 14.0).round();
        chrome::fill(&mut overlay.rects, PaneRect::new(r.x, r.y + bar_h - 1.0, r.width, 1.0), pal.border);
        let ty = text_y(r.y, bar_h - 1.0);
        let mut right = r.x + r.width - 8.0;
        // Details panel: shown by default when the pane is wide enough, on request otherwise.
        let wide = r.width >= text_px(MIN_MAIN_COLS + PANEL_COLS, cw) + 60.0;
        let show_panel = if wide { !self.harness.panel_off } else { self.harness.panel_peek };
        self.harness.panes.entry(id).or_default().wide = wide;
        let dlabel = "\u{25e7} Details".to_string();
        let dw = text_px(icons::cells(&dlabel), cw) + 14.0;
        if right - dw > r.x + 40.0 {
            right -= dw;
            let br = PaneRect::new(right, r.y + 4.0, dw, bar_h - 9.0);
            let hov = is_hover(hover, br);
            let base = if show_panel { mix(surface, pal.accent, 0.18) } else { surface };
            let fill = if hov { pal.hover_on(base) } else { base };
            chrome::rounded_rect_r(&mut overlay.rects, br, fill, 1.0, 3);
            let fg = if show_panel || hov { pal.text_primary } else { pal.text_muted };
            push(overlay, br.x + 7.0, ty, dlabel, fg, fill);
            self.harness.hits.push((br, id, Hit::Details));
            right -= 10.0;
        }
        let running_tool = tl.as_ref().and_then(|t| match t.items.last() {
            Some(Item::Tool { name, state: ToolState::Running, .. }) => Some(name.clone()),
            _ => None,
        });
        let (status, status_fg) = if busy {
            (match &running_tool {
                Some(t) => format!("\u{25cf} Working \u{00b7} {t}"),
                None => "\u{25cf} Working".to_string(),
            }, pal.accent)
        } else {
            ("\u{25cb} Ready".to_string(), faint)
        };
        let room = ((right - r.x - 12.0) / cw).floor().max(0.0) as usize;
        if room > 4 {
            push(overlay, r.x + 12.0, ty, icons::clip_cells(&status, room), status_fg, bg);
        }

        // --- Details panel (right). The timeline and composer use what is left.
        let r = if show_panel {
            let full = text_px(PANEL_COLS, cw) + 28.0;
            let pw = if wide { full } else { full.min((r.width * 0.6).round()) };
            let prect = PaneRect::new(r.x + r.width - pw, r.y + bar_h, pw, (r.height - bar_h).max(1.0));
            let session_s = session.as_deref();
            let details = harness_panel::details(id, session_s, session_store::launch_cwd(id), self.project_dir(), &wake);
            let usnap = usage::snapshot(Some(&wake));
            if self.harness.usage_rows.0 != usnap.generation || usnap.generation == 0 {
                self.harness.usage_rows = (usnap.generation, usnap.report.as_deref().map(usage::rows).unwrap_or_default());
            }
            let queue = harness_panel::QueueInfo {
                busy: tp.stopq.busy,
                queued: tp.stopq.queued,
                paused: tp.stopq.paused,
                stopping: tp.stopq.stopping,
                elapsed: tp.stopq.elapsed.clone(),
                pending: self.harness.panes.get(&id).and_then(|u| u.pending.as_ref()).map(|(p, _)| p.clone()),
            };
            let ui = self.harness.panes.entry(id).or_default();
            if ui.meter.is_none_or(|(t, _)| t.elapsed() >= METER_EVERY) {
                if let Some(v) = tp.terminal.try_lock_unfair().map(|t| screen_usage(&t)) {
                    ui.meter = Some((Instant::now(), v));
                }
            }
            let meter = ui.meter.and_then(|(_, m)| m).map(|(used, budget)| Meter { used, budget, live: true });
            let now = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let rows = harness_panel::panel_rows(&harness_panel::PanelInput {
                has_session: session.is_some(),
                meter,
                details: Some(&details),
                usage: Some(&usnap),
                usage_rows: &self.harness.usage_rows.1,
                queue,
                now,
                show_usage: !self.sidebar_shows_usage(),
            });
            let ui = self.harness.panes.entry(id).or_default();
            harness_panel::draw(&rows, prect, &mut ui.panel_scroll, cw, ch, pal, overlay);
            self.harness.panels.push((id, prect));
            PaneRect::new(r.x, r.y, (r.width - pw).max(1.0), r.height)
        } else {
            r
        };

        // --- Composer (bottom).
        for (pid, paths, err) in harness_attach::drain() {
            if let Some(u) = self.harness.panes.get_mut(&pid) {
                for p in paths {
                    if !u.attachments.contains(&p) && u.attachments.len() < harness_attach::MAX_ATTACH {
                        u.attachments.push(p);
                    }
                }
                if let Some(e) = err {
                    u.note = Some((format!("Paste failed: {e}"), Instant::now()));
                }
            }
        }
        let user_count = tl.as_ref().map_or(0, |t| t.items.iter().filter(|i| matches!(i, Item::User(_))).count());
        let ui = self.harness.panes.entry(id).or_default();
        ui.last_users = user_count;
        if let Some((p, at)) = &ui.pending {
            let landed = user_count > ui.pending_users
                || tl.as_ref().is_some_and(|t| {
                    t.items.iter().rev().take(40).any(|i| matches!(i, Item::User(u) if u.trim() == p.trim()))
                });
            if landed || at.elapsed() > Duration::from_secs(60) {
                ui.pending = None;
            }
        }
        if ui.note.as_ref().is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(6)) {
            ui.note = None;
        }
        let col_cells = (((r.width - 40.0) / cw).floor().max(12.0) as usize).min(MAX_COLS);
        let col_w = text_px(col_cells, cw);
        let col_x = (r.x + (r.width - col_w) * 0.5).round();
        let comp_cols = col_cells.saturating_sub(4).max(8);
        let mut draft_lines: Vec<String> = Vec::new();
        for para in ui.draft.split('\n') {
            draft_lines.extend(wrap_code(para, comp_cols));
        }
        let n_lines = draft_lines.len().clamp(1, COMPOSER_MAX_LINES);
        let hint_h = (ch + 8.0).round();
        let chips_h = if ui.attachments.is_empty() { 0.0 } else { lh + 6.0 };
        let bar_row = lh + 4.0;
        let comp_h = (chips_h + n_lines as f32 * lh + bar_row + 16.0).round();
        let comp = PaneRect::new(col_x, r.y + r.height - hint_h - comp_h - 6.0, col_w, comp_h);
        let border = if focused { mix(pal.accent, surface, 0.35) } else { pal.border };
        chrome::rounded_rect_r(&mut overlay.rects, comp, border, 1.0, 4);
        chrome::rounded_rect_r(
            &mut overlay.rects,
            PaneRect::new(comp.x + 1.0, comp.y + 1.0, comp.width - 2.0, comp.height - 2.0),
            surface,
            1.0,
            4,
        );
        self.harness.hits.push((comp, id, Hit::Composer));
        let tx = comp.x + 12.0;
        let mut y = comp.y + 8.0;
        // Attachment chips (click to remove).
        if !ui.attachments.is_empty() {
            let chip_bg = mix(surface, pal.text_primary, if pal.is_light { 0.06 } else { 0.08 });
            let mut x = tx - 4.0;
            let right_edge = comp.x + comp.width - 10.0;
            let n = ui.attachments.len();
            for (i, p) in ui.attachments.iter().enumerate() {
                let glyph = if harness_attach::is_image(p) { "\u{25a3}" } else { "\u{2261}" };
                let name = icons::clip_cells(&harness_attach::chip_name(p), 28);
                let label = format!("{glyph} {name} \u{00d7}");
                let w = text_px(icons::cells(&label), cw) + 14.0;
                let more = format!("+{} more", n - i);
                let more_w = text_px(icons::cells(&more), cw) + 8.0;
                if x + w > right_edge - if i + 1 < n { more_w } else { 0.0 } {
                    push(overlay, x + 4.0, text_y(y, lh), more, faint, surface);
                    break;
                }
                let cr = PaneRect::new(x, y, w, lh + 2.0);
                let hov = is_hover(hover, cr);
                let fill = if hov { pal.hover_on(chip_bg) } else { chip_bg };
                chrome::rounded_rect_r(&mut overlay.rects, cr, fill, 1.0, 3);
                push(overlay, cr.x + 7.0, text_y(cr.y, cr.height), label, if hov { pal.danger } else { pal.text_muted }, fill);
                self.harness.hits.push((cr, id, Hit::Chip(i)));
                x += w + 6.0;
            }
            y += chips_h;
        }
        if ui.draft.is_empty() {
            let ph = if !ui.attachments.is_empty() {
                "Add a message, or press Enter to send the files"
            } else if busy {
                "Queue a message for jcode..."
            } else {
                "Ask jcode anything..."
            };
            push(overlay, tx, text_y(y, lh), icons::clip_cells(ph, comp_cols), faint, surface);
            if focused {
                chrome::fill(&mut overlay.rects, PaneRect::new(tx, y + 3.0, 2.0, lh - 6.0), pal.accent);
            }
        } else {
            let skip = draft_lines.len().saturating_sub(COMPOSER_MAX_LINES);
            let last = draft_lines.len() - 1;
            for (i, l) in draft_lines.iter().enumerate().skip(skip) {
                let w = icons::cells(l);
                push(overlay, tx, text_y(y, lh), l.clone(), pal.text_primary, surface);
                if focused && i == last {
                    chrome::fill(&mut overlay.rects, PaneRect::new(tx + text_px(w, cw) + 1.0, y + 3.0, 2.0, lh - 6.0), pal.accent);
                }
                y += lh;
            }
        }
        // Bottom toolbar: "+ Files" on the left, Send / Stop on the right.
        let bh = lh + 2.0;
        let by = comp.y + comp.height - bh - 5.0;
        let flabel = "+ Files";
        let fw = text_px(icons::cells(flabel), cw) + 14.0;
        let fr = PaneRect::new(comp.x + 6.0, by, fw, bh);
        let fhov = is_hover(hover, fr);
        let ffill = if fhov { pal.hover_on(surface) } else { surface };
        if fhov {
            chrome::rounded_rect_r(&mut overlay.rects, fr, ffill, 1.0, 3);
        }
        push(overlay, fr.x + 7.0, text_y(fr.y, bh), flabel.to_string(), if fhov { pal.text_primary } else { pal.text_muted }, ffill);
        self.harness.hits.push((fr, id, Hit::Files));
        let has_payload = !ui.draft.trim().is_empty() || !ui.attachments.is_empty();
        let (blabel, bhit, bfg) = if busy && !has_payload {
            ("\u{25a0} Stop", Hit::Stop, pal.danger)
        } else {
            ("\u{2191} Send", Hit::Send, pal.accent)
        };
        let bw = text_px(icons::cells(blabel), cw) + 14.0;
        let br = PaneRect::new(comp.x + comp.width - bw - 6.0, by, bw, bh);
        let hov = is_hover(hover, br);
        let enabled = bhit == Hit::Stop || has_payload;
        let bfill = if hov && enabled { pal.hover_on(surface) } else { surface };
        if hov && enabled {
            chrome::rounded_rect_r(&mut overlay.rects, br, bfill, 1.0, 3);
        }
        push(overlay, br.x + 7.0, text_y(br.y, bh), blabel.to_string(), if enabled { bfg } else { faint }, bfill);
        self.harness.hits.push((br, id, bhit));
        // Middle of the toolbar: a transient note, else the attachment count.
        let mid_x = fr.x + fw + 8.0;
        let mid_cells = ((br.x - mid_x - 8.0) / cw).floor().max(0.0) as usize;
        let mid = match &ui.note {
            Some((n, _)) => Some((n.clone(), pal.danger)),
            None if !ui.attachments.is_empty() => {
                let n = ui.attachments.len();
                Some((format!("{n} file{} attached", if n == 1 { "" } else { "s" }), faint))
            },
            None => None,
        };
        if let Some((m, fg)) = mid.filter(|_| mid_cells > 6) {
            push(overlay, mid_x, text_y(by, bh), icons::clip_cells(&m, mid_cells), fg, surface);
        }
        let hint = composer_hint(col_cells);
        push(overlay, col_x + 2.0, text_y(comp.y + comp.height + 4.0, hint_h), hint, faint, bg);

        // --- Timeline.
        let top = r.y + bar_h + 8.0;
        let bottom = comp.y - 10.0;
        let visible = ((bottom - top) / lh).floor().max(0.0) as usize;
        ui.page = visible;
        let lines: Arc<Vec<Line>> = match &tl {
            Some(t) => match &ui.layout {
                Some((rev, cols, frev, live, l))
                    if *rev == t.rev && *cols == col_cells && *frev == ui.fold_rev && *live == busy =>
                {
                    l.clone()
                },
                _ => {
                    let l = Arc::new(layout(&t.items, col_cells, &ui.flipped, busy));
                    ui.layout = Some((t.rev, col_cells, ui.fold_rev, busy, l.clone()));
                    l
                },
            },
            None => Arc::new(Vec::new()),
        };
        // Keep the reading position when new lines arrive while scrolled up.
        if ui.scroll > 0 && lines.len() > ui.last_len {
            ui.scroll += lines.len() - ui.last_len;
        }
        ui.last_len = lines.len();
        let mut extra: Vec<Line> = Vec::new();
        if let Some((p, _)) = &ui.pending {
            extra.push(blank());
            let max = (col_cells * 4 / 5).max(10) - 2;
            let wrapped: Vec<String> = p.lines().flat_map(|l| wrap(l, max)).collect();
            let width = wrapped.iter().map(|l| icons::cells(l)).max().unwrap_or(0) + 2;
            for l in wrapped {
                extra.push(Line { text: l, style: Style::User, group: u32::MAX, bubble: width as u16, ..blank() });
            }
        }
        if busy && running_tool.is_none() {
            extra.push(blank());
            extra.push(Line {
                text: String::new(),
                label: "Thinking\u{2026}".to_string(),
                style: Style::Fold(FoldKind::Thinking, false),
                ..blank()
            });
        }
        let total = lines.len() + extra.len();
        let max_scroll = total.saturating_sub(visible);
        ui.scroll = ui.scroll.min(max_scroll);
        let end = total - ui.scroll;
        let start = end.saturating_sub(visible);
        let scroll = ui.scroll;

        if total == 0 {
            // A new pane has no session file until its first prompt: invite one instead of waiting.
            let msg = if session.is_some() && tl.is_none() { "Loading..." } else { "Start a conversation with jcode" };
            let w = text_px(icons::cells(msg), cw);
            push(overlay, (r.x + (r.width - w) * 0.5).round(), text_y(top + (bottom - top) * 0.4, lh), msg.to_string(), faint, bg);
            return;
        }

        let get = |i: usize| line_at(&lines, &extra, i);
        let code_bg = mix(bg, pal.text_primary, if pal.is_light { 0.05 } else { 0.06 });
        let user_bg = mix(bg, pal.accent, if pal.is_light { 0.10 } else { 0.16 });
        let card_bg = mix(bg, pal.text_primary, if pal.is_light { 0.035 } else { 0.04 });
        let think_fg = mix(faint, pal.text_muted, 0.35);
        // Backgrounds per visible group (user bubbles, code blocks, notice cards).
        let card = |s: Style| matches!(s, Style::Fold(FoldKind::Notice, _) | Style::Notice);
        let mut i = start;
        while i < end {
            let l = get(i);
            if matches!(l.style, Style::User | Style::Code) || card(l.style) {
                let (style, group) = (l.style, l.group);
                let same = |s: Style| if card(style) { card(s) } else { s == style };
                let mut j = i;
                while j + 1 < end && same(get(j + 1).style) && get(j + 1).group == group {
                    j += 1;
                }
                let y0 = top + (i - start) as f32 * lh - 3.0;
                let h = (j - i + 1) as f32 * lh + 6.0;
                let (rect, fill) = if style == Style::User {
                    let w = text_px(l.bubble as usize, cw) + 8.0;
                    (PaneRect::new(col_x + col_w - w, y0, w, h), user_bg)
                } else if card(style) {
                    (PaneRect::new(col_x, y0 + 1.0, col_w, h - 2.0), card_bg)
                } else {
                    (PaneRect::new(col_x, y0, col_w, h), code_bg)
                };
                chrome::rounded_rect_r(&mut overlay.rects, rect, fill, 1.0, 4);
                if card(style) {
                    chrome::fill(&mut overlay.rects, PaneRect::new(rect.x, rect.y + 3.0, 2.0, rect.height - 6.0), mix(pal.accent, card_bg, 0.45));
                }
                i = j + 1;
            } else {
                i += 1;
            }
        }
        let state_icon = |state: ToolState| match state {
            ToolState::Ok => ("\u{2713}", pal.success),
            ToolState::Err => ("\u{2717}", pal.danger),
            ToolState::Running => ("\u{25cc}", pal.accent),
        };
        for i in start..end {
            let l = get(i);
            let row_y = top + (i - start) as f32 * lh;
            let y = text_y(row_y, lh);
            let ix = col_x + text_px(l.indent as usize, cw);
            // Right-aligned meta (durations, run totals).
            if !l.meta.is_empty() {
                let mw = text_px(icons::cells(&l.meta), cw);
                push(overlay, col_x + col_w - mw - 6.0, y, l.meta.clone(), faint, if card(l.style) { card_bg } else { bg });
            }
            if l.key != 0 {
                let hr = PaneRect::new(col_x - 4.0, row_y - 2.0, col_w + 8.0, lh);
                if is_hover(hover, hr) && !card(l.style) {
                    chrome::rounded_rect_r(&mut overlay.rects, hr, pal.hover_on(bg), 1.0, 3);
                }
                self.harness.hits.push((hr, id, Hit::Fold(l.key)));
            }
            match l.style {
                Style::Blank => {},
                Style::User => {
                    let w = text_px(l.bubble as usize, cw) + 8.0;
                    push(overlay, col_x + col_w - w + 4.0 + cw, y, l.text.clone(), pal.text_primary, user_bg);
                },
                Style::Assistant => push(overlay, col_x, y, l.text.clone(), pal.text_primary, bg),
                Style::Heading => push(overlay, col_x, y, l.text.clone(), pal.accent, bg),
                Style::Code => push(overlay, col_x + cw, y, l.text.clone(), pal.text_muted, code_bg),
                Style::Tool(state) => {
                    let (icon, fg) = state_icon(state);
                    push(overlay, ix, y, icon.to_string(), fg, bg);
                    let lx = ix + text_px(2, cw);
                    push(overlay, lx, y, l.label.clone(), pal.text_muted, bg);
                    push(overlay, lx + text_px(icons::cells(&l.label), cw), y, l.text.clone(), faint, bg);
                },
                Style::ToolOut(state) => {
                    let fg = if state == ToolState::Err { mix(pal.danger, faint, 0.25) } else { faint };
                    push(overlay, ix, y, l.text.clone(), fg, bg);
                },
                Style::Thinking => {
                    chrome::fill(&mut overlay.rects, PaneRect::new(ix + cw * 0.5, row_y - 2.0, 2.0, lh), mix(faint, bg, 0.5));
                    push(overlay, ix + text_px(2, cw), y, l.text.clone(), think_fg, bg);
                },
                Style::Notice => push(overlay, col_x + text_px(3, cw), y, l.text.clone(), pal.text_muted, card_bg),
                Style::Fold(kind, open) => {
                    let fbg = if card(l.style) { card_bg } else { bg };
                    let chev = if l.key == 0 { " " } else if open { "\u{25be}" } else { "\u{25b8}" };
                    let (cx, gx) = if card(l.style) { (col_x + text_px(1, cw), col_x + text_px(3, cw)) } else { (ix, ix + text_px(2, cw)) };
                    push(overlay, cx, y, chev.to_string(), faint, fbg);
                    let (glyph, gfg) = match kind {
                        FoldKind::Thinking => ("\u{2234}", if l.key == 0 { pal.accent } else { think_fg }),
                        FoldKind::Tools(state) => state_icon(state),
                        FoldKind::Notice => ("\u{25c6}", mix(pal.accent, faint, 0.3)),
                    };
                    push(overlay, gx, y, glyph.to_string(), gfg, fbg);
                    let lx = gx + text_px(2, cw);
                    let label_fg = if matches!(kind, FoldKind::Thinking) { think_fg } else { pal.text_muted };
                    push(overlay, lx, y, l.label.clone(), label_fg, fbg);
                    let sep = if l.text.is_empty() || matches!(kind, FoldKind::Tools(_) | FoldKind::Thinking) { "" } else { "\u{00b7} " };
                    let tx = lx + text_px(icons::cells(&l.label) + if sep.is_empty() { 2 } else { 1 }, cw);
                    push(overlay, tx, y, format!("{sep}{}", l.text), faint, fbg);
                },
            }
        }
        // Scrolled up: "N lines below" chip.
        if scroll > 0 {
            let label = format!("\u{2193} {scroll} more");
            let w = text_px(icons::cells(&label), cw) + 14.0;
            let cr = PaneRect::new(col_x + col_w - w, bottom - lh - 2.0, w, lh + 2.0);
            chrome::rounded_rect_r(&mut overlay.rects, cr, surface, 1.0, 3);
            push(overlay, cr.x + 7.0, text_y(cr.y, cr.height), label, pal.text_muted, surface);
        }
    }

    /// Send the composer draft of pane `id` to its jcode.
    fn harness_submit(&mut self, id: PaneId) {
        let Some(ui) = self.harness.panes.get_mut(&id) else { return };
        let text = ui.draft.trim().to_string();
        let files = std::mem::take(&mut ui.attachments);
        if text.is_empty() && files.is_empty() {
            return;
        }
        let users = ui.last_users;
        let Some(PaneKind::Terminal(tp)) = self.panes.get_mut(&id).map(|p| &mut p.kind) else { return };
        let mode = *tp.terminal.lock().mode();
        if files.is_empty() {
            let _ = tp.notifier.0.send(Msg::Input(submit_bytes(&text, mode).into()));
        } else {
            // Files go first as separate pastes (jcode turns image paths into `[image N]`),
            // then the text. Enter waits out jcode's post-paste Enter guard (150 ms).
            let mut bytes = attach_bytes(&files, mode);
            let full = submit_bytes(&text, mode);
            let enter = enter_bytes(mode);
            bytes.extend_from_slice(&full[..full.len() - enter.len()]);
            let _ = tp.notifier.0.send(Msg::Input(bytes.into()));
            let tx = tp.notifier.0.clone();
            let enter = enter.to_vec();
            let _ = std::thread::Builder::new().name("jcode-harness-enter".into()).spawn(move || {
                std::thread::sleep(Duration::from_millis(260));
                let _ = tx.send(Msg::Input(enter.into()));
            });
        }
        tp.stopq.note_sent();
        if let Some(ui) = self.harness.panes.get_mut(&id) {
            ui.draft.clear();
            ui.scroll = 0;
            let names: Vec<String> = files.iter().map(|p| harness_attach::chip_name(p)).collect();
            let shown = match (text.is_empty(), names.is_empty()) {
                (_, true) => text,
                (true, false) => format!("[{}]", names.join(", ")),
                (false, false) => format!("{text}\n[{}]", names.join(", ")),
            };
            ui.pending = Some((shown, Instant::now()));
            ui.pending_users = users;
        }
    }

    fn harness_push(&mut self, id: PaneId, s: &str) {
        if let Some(ui) = self.harness.panes.get_mut(&id) {
            for c in s.chars() {
                if ui.draft.len() >= MAX_DRAFT {
                    break;
                }
                match c {
                    '\r' => {},
                    '\t' => ui.draft.push_str("    "),
                    c if c == '\n' || !c.is_control() => ui.draft.push(c),
                    _ => {},
                }
            }
            ui.scroll = 0;
        }
    }

    /// Ctrl+V / Shift+Insert in the composer: text is inserted, an image or copied files attach.
    fn harness_paste(&mut self, id: PaneId) {
        let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) else { return };
        let wake = tp.event_proxy.clone();
        match harness_attach::paste(id, &wake) {
            Clip::Text(t) => self.harness_push(id, &t.replace("\r\n", "\n")),
            Clip::Attaching => {},
            Clip::Nothing => {
                if let Some(ui) = self.harness.panes.get_mut(&id) {
                    ui.note = Some(("Clipboard is empty".into(), Instant::now()));
                }
            },
        }
    }

    /// "+ Files": native multi-select picker starting in the pane's project folder.
    fn harness_pick_files(&mut self, id: PaneId) {
        let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) else { return };
        let wake = tp.event_proxy.clone();
        let start = session_store::launch_cwd(id).map(PathBuf::from).or_else(|| self.project_dir().map(PathBuf::from));
        harness_attach::pick_files(id, start, wake);
    }

    /// Text input (IME commit / paste) for a focused harness pane. True when taken.
    pub fn harness_text(&mut self, text: &str) -> bool {
        let Some(id) = self.harness_focused() else { return false };
        self.harness_push(id, &text.replace("\r\n", "\n"));
        true
    }

    /// Keyboard for a focused harness pane. Everything typed stays in the composer.
    pub(super) fn harness_key(&mut self, key: &KeyEvent, mods: &ModifiersState) -> Option<WorkspaceInputResult> {
        let id = self.harness_focused()?;
        let ctrl = mods.control_key();
        let alt = mods.alt_key();
        let shift = mods.shift_key();
        let page = self.harness.panes.get(&id).map_or(10, |u| u.page.saturating_sub(2).max(1));
        let scroll_by = |ws: &mut Self, d: isize| {
            if let Some(ui) = ws.harness.panes.get_mut(&id) {
                ui.scroll = (ui.scroll as isize + d).max(0) as usize;
            }
        };
        match &key.logical_key {
            Key::Named(NamedKey::Enter) if shift || alt => self.harness_push(id, "\n"),
            Key::Named(NamedKey::Enter) => self.harness_submit(id),
            Key::Named(NamedKey::Backspace) => {
                if let Some(ui) = self.harness.panes.get_mut(&id) {
                    if ui.draft.is_empty() {
                        // Backspace on an empty composer drops the last attachment.
                        ui.attachments.pop();
                    } else if ctrl {
                        let t = ui.draft.trim_end_matches(' ').len();
                        ui.draft.truncate(t);
                        let cut = ui.draft.rfind([' ', '\n']).map_or(0, |i| i + 1);
                        ui.draft.truncate(cut);
                    } else {
                        ui.draft.pop();
                    }
                }
            },
            Key::Named(NamedKey::Escape) => {
                let empty = self.harness.panes.get(&id).is_none_or(|u| u.draft.is_empty() && u.attachments.is_empty());
                if !empty {
                    if let Some(ui) = self.harness.panes.get_mut(&id) {
                        ui.draft.clear();
                        ui.attachments.clear();
                    }
                } else if self.panes.get(&id).is_some_and(|p| p.is_busy()) {
                    self.stopq_stop(id);
                }
            },
            Key::Named(NamedKey::PageUp) => scroll_by(self, page as isize),
            Key::Named(NamedKey::PageDown) => scroll_by(self, -(page as isize)),
            Key::Named(NamedKey::Home) if ctrl => scroll_by(self, isize::MAX / 2),
            Key::Named(NamedKey::End) if ctrl => scroll_by(self, -(isize::MAX / 2)),
            Key::Named(NamedKey::ArrowUp) if ctrl => scroll_by(self, 3),
            Key::Named(NamedKey::ArrowDown) if ctrl => scroll_by(self, -3),
            Key::Named(NamedKey::Insert) if shift => self.harness_paste(id),
            Key::Named(NamedKey::Space) => self.harness_push(id, " "),
            Key::Named(NamedKey::Tab) => self.harness_push(id, "    "),
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("v") => self.harness_paste(id),
            _ if ctrl && !alt => {},
            _ => {
                if let Some(t) = key.text.as_deref().filter(|t| !t.is_empty()) {
                    let t = t.to_string();
                    self.harness_push(id, &t);
                }
            },
        }
        Some(WorkspaceInputResult::Consumed)
    }

    /// Clicks on a harness pane. True when the click landed on one (always consumed).
    pub(super) fn harness_click(&mut self, px: f32, py: f32) -> bool {
        let Some(&(id, _)) = self.harness.rects.iter().find(|(_, r)| r.contains(px, py)) else { return false };
        self.active_tab_mut().focused_pane = id;
        self.clear_active_unread();
        // Last pushed wins: buttons and chips are drawn over the composer's own hit rect.
        let hit = self.harness.hits.iter().rev().find(|(r, hid, _)| *hid == id && r.contains(px, py)).map(|(_, _, h)| *h);
        match hit {
            Some(Hit::Send) => self.harness_submit(id),
            Some(Hit::Details) => {
                let wide = self.harness.panes.get(&id).is_some_and(|u| u.wide);
                if wide {
                    self.harness.panel_off = !self.harness.panel_off;
                } else {
                    self.harness.panel_peek = !self.harness.panel_peek;
                }
                harness_panel::refresh_soon(id);
                self.hover_dirty = true;
            },
            Some(Hit::Stop) => {
                self.stopq_stop(id);
            },
            Some(Hit::Files) => self.harness_pick_files(id),
            Some(Hit::Chip(i)) => {
                if let Some(ui) = self.harness.panes.get_mut(&id) {
                    if i < ui.attachments.len() {
                        ui.attachments.remove(i);
                    }
                }
                self.hover_dirty = true;
            },
            Some(Hit::Fold(key)) => {
                if let Some(ui) = self.harness.panes.get_mut(&id) {
                    if !ui.flipped.remove(&key) {
                        ui.flipped.insert(key);
                    }
                    ui.fold_rev += 1;
                }
                self.hover_dirty = true;
            },
            Some(Hit::Composer) | None => {},
        }
        true
    }

    /// Whether window pixel (`px`, `py`) is over a harness pane (mouse stays out of jcode).
    pub fn harness_at(&self, px: f32, py: f32) -> bool {
        self.harness.rects.iter().any(|(_, r)| r.contains(px, py))
    }

    /// Hover changes over harness buttons need a redraw.
    pub fn harness_hover_changed(&self, prev: Option<(f32, f32)>, now: (f32, f32)) -> bool {
        let at = |p: Option<(f32, f32)>| p.and_then(|(x, y)| self.harness.hits.iter().position(|(r, ..)| r.contains(x, y)));
        at(prev) != at(Some(now))
    }

    /// Wheel over a harness pane scrolls its timeline.
    pub(super) fn harness_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let Some((x, y)) = self.hover_pos else { return false };
        if let Some(&(id, _)) = self.harness.panels.iter().find(|(_, r)| r.contains(x, y)) {
            let px = match delta {
                MouseScrollDelta::LineDelta(_, dy) => dy * 3.0 * (self.ui_cell.1 + 4.0).max(8.0),
                MouseScrollDelta::PixelDelta(p) => p.y as f32,
            };
            if let Some(ui) = self.harness.panes.get_mut(&id) {
                ui.panel_scroll = (ui.panel_scroll - px).max(0.0);
            }
            return true;
        }
        let Some(&(id, _)) = self.harness.rects.iter().find(|(_, r)| r.contains(x, y)) else { return false };
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, dy) => (dy * 3.0).round() as isize,
            MouseScrollDelta::PixelDelta(p) => (p.y / 16.0).round() as isize,
        };
        if let Some(ui) = self.harness.panes.get_mut(&id) {
            ui.scroll = (ui.scroll as isize + lines).max(0) as usize;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_model_and_provider_follow_journal_switches() {
        let snapshot = r#"{"model":"claude-opus-5-5","provider_key":"claude-oauth"}"#;
        let initial = super::parse_timeline(snapshot, None);
        assert_eq!(initial.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(initial.provider_key.as_deref(), Some("claude-oauth"));
        let switched = super::parse_timeline(snapshot, Some(
            r#"{"meta":{"model":"gpt-6.1","provider_key":"openai-oauth"}}"#,
        ));
        assert_eq!(switched.model.as_deref(), Some("gpt-6.1"));
        assert_eq!(switched.provider_key.as_deref(), Some("openai-oauth"));
        let title_only = super::parse_timeline(snapshot, Some(r#"{"meta":{"title":"renamed"}}"#));
        assert_eq!(title_only.model, initial.model);
        assert_eq!(title_only.provider_key, initial.provider_key);
    }

    #[test]
    fn watcher_publishes_model_changes_without_new_messages() {
        let id = format!("model_sync_test_{}_{}", std::process::id(), super::next_rev());
        let dir = std::env::temp_dir().join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.json"));
        super::state().sessions.insert(id.clone(), super::Watched::default());
        std::fs::write(&path, r#"{"model":"claude-opus-5-5","provider_key":"claude-oauth"}"#).unwrap();
        super::refresh(&dir, &id);
        let before = super::state().sessions[&id].timeline.clone().unwrap();
        std::fs::write(&path, r#"{"model":"gpt-6.1","provider_key":"openai-oauth"}"#).unwrap();
        super::refresh(&dir, &id);
        let after = super::state().sessions[&id].timeline.clone().unwrap();
        assert_eq!(after.model.as_deref(), Some("gpt-6.1"));
        assert_eq!(after.provider_key.as_deref(), Some("openai-oauth"));
        assert_ne!(before.rev, after.rev);
        super::state().sessions.remove(&id);
        std::fs::remove_dir_all(dir).unwrap();
    }

    use super::*;

    const SESSION: &str = r#"{
        "title": "Fix sidebar",
        "model": "claude",
        "messages": [
            {"id": "m1", "role": "user", "content": [{"type": "text", "text": "Fix the sidebar"}]},
            {"id": "m2", "role": "assistant", "content": [
                {"type": "anthropic_thinking", "thinking": "hmm"},
                {"type": "text", "text": "Looking."},
                {"type": "tool_use", "id": "t1", "name": "bash", "input": {"command": "ls", "intent": "List files"}}
            ]},
            {"id": "m3", "role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "a\nb"}]},
            {"id": "m4", "role": "assistant", "content": [
                {"type": "tool_use", "id": "t2", "name": "read", "input": {"file_path": "x.rs"}}
            ]},
            {"id": "m5", "role": "user", "content": [{"type": "tool_result", "tool_use_id": "t2", "content": "Error: missing", "is_error": true}]},
            {"id": "m6", "role": "user", "display_role": "system", "content": "reload notice"}
        ]
    }"#;

    #[test]
    fn parses_prompts_text_and_tool_states() {
        let t = parse_timeline(SESSION, None);
        assert_eq!(t.title.as_deref(), Some("Fix sidebar"));
        assert_eq!(t.items, vec![
            Item::User("Fix the sidebar".into()),
            Item::Thinking("hmm".into()),
            Item::Assistant("Looking.".into()),
            Item::Tool { name: "bash".into(), detail: "List files".into(), state: ToolState::Ok, result: "a".into(), ms: None },
            Item::Tool {
                name: "read".into(),
                detail: "x.rs".into(),
                state: ToolState::Err,
                result: "Error: missing".into(),
                ms: None,
            },
            Item::Notice { label: "System".into(), text: "reload notice".into() },
        ]);
    }

    #[test]
    fn journal_appends_dedupes_and_tracks_running_tools() {
        let journal = concat!(
            r#"{"meta":{"title":"New title","model":"gpt"},"append_messages":[{"id":"m2","role":"assistant","content":"dup"}]}"#,
            "\n",
            r#"{"append_messages":[{"id":"m7","role":"user","content":"next"},{"id":"m8","role":"assistant","content":[{"type":"tool_use","id":"t3","name":"grep","input":{"pattern":"foo"}}]}]}"#,
            "\n",
            "not json\n",
        );
        let t = parse_timeline(SESSION, Some(journal));
        assert_eq!(t.title.as_deref(), Some("New title"));
        assert_eq!(t.model.as_deref(), Some("gpt"));
        assert_eq!(&t.items[6..], &[
            Item::User("next".into()),
            Item::Tool { name: "grep".into(), detail: "foo".into(), state: ToolState::Running, result: String::new(), ms: None },
        ]);
    }

    #[test]
    fn injected_user_messages_become_notices() {
        let n = |role: Option<&str>, t: &str| notice_label(role, t);
        assert_eq!(n(None, "[2026-12-02T02:37:45.963Z] DM from ox: hi").as_deref(), Some("DM from ox"));
        assert_eq!(n(None, "**Background task** `abc` completed").as_deref(), Some("Background task"));
        assert_eq!(n(None, "_No output captured yet_ Inspect recent progress").as_deref(), Some("Background task"));
        assert_eq!(n(Some("background_task"), "anything").as_deref(), Some("Background task"));
        assert_eq!(n(None, "You have 2 incomplete todos. Continue").as_deref(), Some("Todo reminder"));
        assert_eq!(n(None, "fix the sidebar"), None);
        assert_eq!(notice_text("[2026-12-02T02:37:45.963Z] DM from ox: **do** it"), "do it");
        let json = r#"{"messages":[{"id":"a","role":"user","content":[{"type":"text","text":"<system-reminder>ctx</system-reminder>"}]},
            {"id":"b","role":"user","content":[{"type":"text","text":"<system-reminder>ctx</system-reminder>"},{"type":"text","text":"real"}]},
            {"id":"c","role":"assistant","content":[{"type":"open_a_i_reasoning","id":"r","summary":["plan A","plan B"]}]}]}"#;
        assert_eq!(parse_timeline(json, None).items, vec![
            Item::Notice { label: "System reminder".into(), text: "ctx".into() },
            Item::User("real".into()),
            Item::Thinking("plan A\n\nplan B".into()),
        ]);
    }

    fn tool(name: &str, state: ToolState) -> Item {
        Item::Tool { name: name.into(), detail: "d".into(), state, result: "out".into(), ms: Some(1500) }
    }

    #[test]
    fn tool_runs_fold_and_thinking_expands_live_or_on_click() {
        let items = vec![
            Item::User("go".into()),
            Item::Thinking("first idea\nmore".into()),
            tool("bash", ToolState::Ok),
            tool("bash", ToolState::Err),
            tool("read", ToolState::Ok),
            Item::Assistant("done".into()),
            Item::Thinking("later".into()),
        ];
        let none = HashSet::new();
        let l = layout(&items, 60, &none, false);
        let run = l.iter().find(|l| matches!(l.style, Style::Fold(FoldKind::Tools(_), _))).unwrap();
        assert_eq!(run.style, Style::Fold(FoldKind::Tools(ToolState::Err), false));
        assert_eq!(run.label, "3 tool calls");
        assert_eq!(run.text, "bash \u{00d7}2 \u{00b7} read");
        assert_eq!(run.meta, "1 failed \u{00b7} 4.5s");
        assert!(!l.iter().any(|l| matches!(l.style, Style::Tool(_))));
        let think = l.iter().rev().find(|l| matches!(l.style, Style::Fold(FoldKind::Thinking, _))).unwrap();
        assert_eq!(think.style, Style::Fold(FoldKind::Thinking, false));
        assert_eq!(think.text, "later");
        // Live: the newest thinking opens; clicking the run opens it (tool + result lines).
        let live = layout(&items, 60, &none, true);
        assert!(live.iter().any(|l| l.style == Style::Thinking && l.text == "later"));
        let flipped: HashSet<u64> = [run.key].into_iter().collect();
        let open = layout(&items, 60, &flipped, false);
        let tools: Vec<&Line> = open.iter().filter(|l| matches!(l.style, Style::Tool(_))).collect();
        assert_eq!(tools.len(), 3);
        assert_eq!(tools[0].label, "\u{276f} bash  ");
        assert_eq!(tools[0].meta, "1.5s");
        assert_eq!(tools[0].indent, 2);
        assert!(open.iter().any(|l| l.style == Style::ToolOut(ToolState::Err) && l.text == "\u{21b3} out"));
    }

    #[test]
    fn attachments_are_one_paste_per_path() {
        let p = vec![PathBuf::from("C:\\a b\\x.png"), PathBuf::from("y.rs")];
        assert_eq!(
            attach_bytes(&p, TermMode::BRACKETED_PASTE),
            b"\x1b[200~C:\\a b\\x.png\x1b[201~\x1b[200~ \x1b[201~\x1b[200~y.rs\x1b[201~\x1b[200~ \x1b[201~".to_vec()
        );
        assert_eq!(attach_bytes(&p, TermMode::empty()), b"C:\\a b\\x.png y.rs ".to_vec());
    }

    #[test]
    fn incremental_journal_reads_only_whole_lines() {
        let dir = std::env::temp_dir().join(format!("jcode-harness-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("j.jsonl");
        let line = r#"{"append_messages":[{"id":"a","role":"user","content":"hi"}]}"#;
        fs::write(&p, format!("{line}\n{{\"append_mess")).unwrap();
        let (msgs, _, used) = read_journal(&p, 0);
        assert_eq!(msgs.len(), 1);
        assert_eq!(used as usize, line.len() + 1);
        let (msgs, _, used2) = read_journal(&p, used);
        assert!(msgs.is_empty());
        assert_eq!(used2, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrap_breaks_words_and_long_tokens() {
        assert_eq!(wrap("hello world foo", 11), vec!["hello world", "foo"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("", 10), vec![""]);
    }

    #[test]
    fn layout_styles_markdown_bubbles_and_tools() {
        let items = vec![
            Item::User("hi there".into()),
            Item::Assistant("# Title\n\nSome **bold** text\n- item one\n```rust\nfn main() {}\n```".into()),
            Item::Tool { name: "bash".into(), detail: "ls".into(), state: ToolState::Ok, result: String::new(), ms: None },
        ];
        let l = layout(&items, 40, &HashSet::new(), false);
        let styles: Vec<Style> = l.iter().map(|l| l.style).collect();
        assert_eq!(styles, vec![
            Style::User,
            Style::Blank,
            Style::Heading,
            Style::Blank,
            Style::Assistant,
            Style::Assistant,
            Style::Code,
            Style::Blank,
            Style::Tool(ToolState::Ok),
        ]);
        assert_eq!(l[0].bubble, 10);
        assert_eq!(l[2].text, "Title");
        assert_eq!(l[4].text, "Some bold text");
        assert_eq!(l[5].text, "\u{2022} item one");
        assert_eq!(l[6].text, "fn main() {}");
        assert_eq!(l[8].label, "\u{276f} bash  ");
    }

    #[test]
    fn submit_bytes_keep_newlines_only_in_bracketed_paste() {
        let b = submit_bytes("a\nb\x1b", TermMode::BRACKETED_PASTE);
        assert_eq!(b, b"\x1b[200~a\nb\x1b[201~\r".to_vec());
        assert_eq!(submit_bytes("a\nb", TermMode::empty()), b"a b\r".to_vec());
    }

    #[test]
    fn composer_hint_keeps_whole_hints() {
        assert_eq!(composer_hint(12), "Enter send");
        assert_eq!(composer_hint(32), "Enter send \u{00b7} Shift+Enter newline");
        assert_eq!(composer_hint(200), "Enter send \u{00b7} Shift+Enter newline");
        assert_eq!(composer_hint(3), "");
    }

    #[test]
    fn view_setting_cycles() {
        assert_eq!(JcodeView::default(), JcodeView::Terminal);
        assert_eq!(JcodeView::Terminal.next(), JcodeView::Harness);
        assert_eq!(JcodeView::Harness.next().label(), "Terminal");
    }
}
