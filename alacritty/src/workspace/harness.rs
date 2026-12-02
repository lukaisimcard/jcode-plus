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
use crate::workspace::harness_panel::{self, MIN_MAIN_COLS, PANEL_COLS};
use crate::workspace::{session_store, threads, usage, PaneKind, Workspace, WorkspaceInputResult};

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
    Tool { name: String, detail: String, state: ToolState },
}

#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub items: Vec<Item>,
    pub title: Option<String>,
    pub model: Option<String>,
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
    results: Vec<(String, bool)>,
}

#[derive(Deserialize, Default)]
struct Doc {
    #[serde(default)]
    messages: Vec<RawMsg>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize, Default)]
struct Meta {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    model: Option<String>,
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

fn result_is_error(b: &RawBlock) -> bool {
    if b.is_error == Some(true) {
        return true;
    }
    let text = match b.content.as_ref() {
        Some(serde_json::Value::String(s)) => s.as_str(),
        Some(serde_json::Value::Array(a)) => {
            a.first().and_then(|v| v.get("text")).and_then(|v| v.as_str()).unwrap_or("")
        },
        _ => "",
    };
    let t = text.trim_start();
    t.starts_with("Error:") || t.starts_with("error:") || t.starts_with("Error executing")
}

fn compact(m: RawMsg) -> Option<CMsg> {
    if m.display_role.as_deref() == Some("system") {
        return None;
    }
    let mut c = CMsg { id: m.id, role: m.role, ..Default::default() };
    for b in m.content {
        match b.kind.as_str() {
            "text" => {
                let t = b.text.as_deref().map(str::trim).unwrap_or("");
                if !t.is_empty() && !t.starts_with("<system-reminder>") {
                    c.texts.push(clip(t, MAX_TEXT));
                }
            },
            "image" => c.images += 1,
            "tool_use" => {
                let detail = tool_detail(b.input.as_ref());
                c.tools.push((b.id.unwrap_or_default(), b.name.unwrap_or_else(|| "tool".into()), detail));
            },
            "tool_result" => {
                let err = result_is_error(&b);
                c.results.push((b.tool_use_id.unwrap_or_default(), err));
            },
            _ => {},
        }
    }
    Some(c)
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
        for (id, err) in &m.results {
            if let Some(&i) = tool_at.get(id) {
                if let Some(Item::Tool { state, .. }) = items.get_mut(i) {
                    *state = if *err { ToolState::Err } else { ToolState::Ok };
                }
            }
        }
        let text = m.texts.join("\n\n");
        match m.role.as_str() {
            "user" => {
                if !text.is_empty() || m.images > 0 {
                    let mut t = text;
                    if m.images > 0 {
                        let tag = if m.images == 1 { "[image]".to_string() } else { format!("[{} images]", m.images) };
                        t = if t.is_empty() { tag } else { format!("{t}\n{tag}") };
                    }
                    items.push(Item::User(t));
                }
            },
            "assistant" => {
                if !text.is_empty() {
                    items.push(Item::Assistant(text));
                }
                for (id, name, detail) in &m.tools {
                    if !id.is_empty() {
                        tool_at.insert(id.clone(), items.len());
                    }
                    items.push(Item::Tool { name: name.clone(), detail: detail.clone(), state: ToolState::Running });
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
    let mut msgs: Vec<CMsg> = doc.messages.into_iter().filter_map(compact).collect();
    for line in journal.unwrap_or("").lines() {
        if let Some((m, meta)) = parse_journal_line(line) {
            if let Some(meta) = meta {
                title = meta.title.or(title);
                model = meta.model.or(model);
            }
            msgs.extend(m);
        }
    }
    Timeline { items: build_items(&msgs), title, model, rev: next_rev() }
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
        Some(doc.map_or((Vec::new(), None, None), |d| {
            (d.messages.into_iter().filter_map(compact).collect(), d.title, d.model)
        }))
    } else {
        None
    };
    let start = if journal_reset { 0 } else { off };
    let (new_msgs, metas, consumed) = read_journal(&journal, start);

    let wake = {
        let mut st = state();
        let Some(w) = st.sessions.get_mut(id) else { return };
        if let Some((msgs, title, model)) = snap {
            w.snap = msgs;
            w.title = title.or(w.title.take());
            w.model = model.or(w.model.take());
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
            if m.model.is_some() {
                w.model = m.model;
            }
        }
        let items = build_items(w.snap.iter().chain(w.journal.iter()));
        let changed = w.timeline.as_ref().is_none_or(|t| t.items != items || t.title != w.title || t.model != w.model);
        if changed {
            w.timeline = Some(Arc::new(Timeline {
                items,
                title: w.title.clone(),
                model: w.model.clone(),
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
    Blank,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// Tool name (Tool lines), drawn before `text`.
    pub label: String,
    pub style: Style,
    /// Lines of one bubble / code block share a group (one background).
    pub group: u32,
    /// User bubble width in cells.
    pub bubble: u16,
}

fn blank() -> Line {
    Line { text: String::new(), label: String::new(), style: Style::Blank, group: 0, bubble: 0 }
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
                out.push(Line { text: l, label: String::new(), style: Style::Code, group: code_group, bubble: 0 });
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
                out.push(Line { text: l, label: String::new(), style: Style::Heading, group: 0, bubble: 0 });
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
            out.push(Line { text: format!("{prefix}{l}"), label: String::new(), style: Style::Assistant, group: 0, bubble: 0 });
        }
    }
}

/// Lay out timeline items for a column `cols` cells wide.
pub fn layout(items: &[Item], cols: usize) -> Vec<Line> {
    let cols = cols.max(12);
    let mut out = Vec::new();
    let mut group = 0u32;
    let mut prev_tool = false;
    for item in items {
        match item {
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
                    out.push(Line { text: l, label: String::new(), style: Style::User, group, bubble: width as u16 });
                }
                out.push(blank());
                prev_tool = false;
            },
            Item::Assistant(text) => {
                if prev_tool {
                    out.push(blank());
                }
                layout_assistant(text, cols, &mut group, &mut out);
                out.push(blank());
                prev_tool = false;
            },
            Item::Tool { name, detail, state } => {
                let label = format!("{name} ");
                let room = cols.saturating_sub(icons::cells(&label) + 2);
                let text = icons::clip_cells(detail, room);
                out.push(Line { text, label, style: Style::Tool(*state), group: 0, bubble: 0 });
                prev_tool = true;
            },
        }
    }
    while out.last().is_some_and(|l| l.style == Style::Blank) {
        out.pop();
    }
    out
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
    layout: Option<(u64, usize, Arc<Vec<Line>>)>,
    last_len: usize,
    /// Visible timeline lines in the last frame (page size).
    page: usize,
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Terminal,
    Send,
    Stop,
    Composer,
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

/// Key hints under the composer: as many whole hints as fit in `cols` cells.
fn composer_hint(cols: usize) -> String {
    const HINTS: [&str; 5] = ["Enter send", "Shift+Enter newline", "Esc stop", "Ctrl+Shift+H terminal", "PgUp/PgDn scroll"];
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

fn clipboard_text() -> Option<String> {
    crate::workspace::theme_custom::clipboard_text()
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
        let pane_title = self.panes.get(&id).map(|p| p.title.clone()).unwrap_or_default();
        let session = session_store::pane_session(id);
        let tl = session.as_deref().and_then(|s| timeline(s, Some(&wake)));
        let thread_title = session.as_deref().and_then(threads::thread).map(|t| t.summary).filter(|s| !s.is_empty());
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

        // --- Top bar: title, model, status, Terminal switch.
        let bar_h = (ch + 14.0).round();
        chrome::fill(&mut overlay.rects, PaneRect::new(r.x, r.y + bar_h - 1.0, r.width, 1.0), pal.border);
        let ty = text_y(r.y, bar_h - 1.0);
        let mut right = r.x + r.width - 8.0;
        let btn_label = "\u{276f} Terminal".to_string();
        let bw = text_px(icons::cells(&btn_label), cw) + 14.0;
        if right - bw > r.x + 80.0 {
            right -= bw;
            let br = PaneRect::new(right, r.y + 4.0, bw, bar_h - 9.0);
            let hov = is_hover(hover, br);
            let fill = if hov { pal.hover_on(surface) } else { surface };
            chrome::rounded_rect_r(&mut overlay.rects, br, fill, 1.0, 3);
            push(overlay, br.x + 7.0, ty, btn_label, if hov { pal.text_primary } else { pal.text_muted }, fill);
            self.harness.hits.push((br, id, Hit::Terminal));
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
        let sw = text_px(icons::cells(&status), cw);
        if right - sw > r.x + 60.0 {
            right -= sw;
            push(overlay, right, ty, status, status_fg, bg);
            right -= 12.0;
        }
        let title = thread_title.or_else(|| tl.as_ref().and_then(|t| t.title.clone())).unwrap_or(pane_title);
        let model = tl.as_ref().and_then(|t| t.model.clone());
        let room = ((right - r.x - 14.0) / cw).floor().max(0.0) as usize;
        if room > 4 {
            let t = icons::clip_cells(&title, room);
            let tw = icons::cells(&t);
            push(overlay, r.x + 12.0, ty, t, pal.text_primary, bg);
            if let Some(m) = model.filter(|_| room > tw + 6) {
                let m = icons::clip_cells(&m, room - tw - 3);
                push(overlay, r.x + 12.0 + text_px(tw + 2, cw), ty, m, faint, bg);
            }
        }

        // --- Composer (bottom).
        let ui = self.harness.panes.entry(id).or_default();
        if let Some((p, at)) = &ui.pending {
            let landed = tl.as_ref().is_some_and(|t| {
                t.items.iter().rev().take(40).any(|i| matches!(i, Item::User(u) if u.trim() == p.trim()))
            });
            if landed || at.elapsed() > Duration::from_secs(60) {
                ui.pending = None;
            }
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
        let comp_h = (n_lines as f32 * lh + 18.0).round();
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
        let mut y = comp.y + 9.0;
        if ui.draft.is_empty() {
            let ph = if busy { "Queue a message for jcode..." } else { "Ask jcode anything..." };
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
        // Send / Stop button in the composer's bottom-right corner.
        let (blabel, bhit, bfg) = if busy && ui.draft.trim().is_empty() {
            ("\u{25a0} Stop", Hit::Stop, pal.danger)
        } else {
            ("\u{2191} Send", Hit::Send, pal.accent)
        };
        let bw = text_px(icons::cells(blabel), cw) + 14.0;
        let bh = (lh + 2.0).min(comp.height - 6.0);
        let br = PaneRect::new(comp.x + comp.width - bw - 6.0, comp.y + comp.height - bh - 4.0, bw, bh);
        let hov = is_hover(hover, br);
        let enabled = bhit == Hit::Stop || !ui.draft.trim().is_empty();
        let bfill = if hov && enabled { pal.hover_on(surface) } else { surface };
        if hov && enabled {
            chrome::rounded_rect_r(&mut overlay.rects, br, bfill, 1.0, 3);
        }
        push(overlay, br.x + 7.0, text_y(br.y, bh), blabel.to_string(), if enabled { bfg } else { faint }, bfill);
        self.harness.hits.push((br, id, bhit));
        let hint = composer_hint(col_cells);
        push(overlay, col_x + 2.0, text_y(comp.y + comp.height + 4.0, hint_h), hint, faint, bg);

        // --- Timeline.
        let top = r.y + bar_h + 8.0;
        let bottom = comp.y - 10.0;
        let visible = ((bottom - top) / lh).floor().max(0.0) as usize;
        ui.page = visible;
        let lines: Arc<Vec<Line>> = match &tl {
            Some(t) => match &ui.layout {
                Some((rev, cols, l)) if *rev == t.rev && *cols == col_cells => l.clone(),
                _ => {
                    let l = Arc::new(layout(&t.items, col_cells));
                    ui.layout = Some((t.rev, col_cells, l.clone()));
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
                extra.push(Line { text: l, label: String::new(), style: Style::User, group: u32::MAX, bubble: width as u16 });
            }
        }
        if busy && running_tool.is_none() {
            extra.push(blank());
            extra.push(Line { text: "Thinking...".to_string(), label: String::new(), style: Style::Tool(ToolState::Running), group: 0, bubble: 0 });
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
        // Backgrounds per visible group (user bubbles, code blocks).
        let mut i = start;
        while i < end {
            let l = get(i);
            if matches!(l.style, Style::User | Style::Code) {
                let (style, group) = (l.style, l.group);
                let mut j = i;
                while j + 1 < end && get(j + 1).style == style && get(j + 1).group == group {
                    j += 1;
                }
                let y0 = top + (i - start) as f32 * lh - 3.0;
                let h = (j - i + 1) as f32 * lh + 6.0;
                let rect = if style == Style::User {
                    let w = text_px(l.bubble as usize, cw) + 8.0;
                    PaneRect::new(col_x + col_w - w, y0, w, h)
                } else {
                    PaneRect::new(col_x, y0, col_w, h)
                };
                chrome::rounded_rect_r(&mut overlay.rects, rect, if style == Style::User { user_bg } else { code_bg }, 1.0, 4);
                i = j + 1;
            } else {
                i += 1;
            }
        }
        for i in start..end {
            let l = get(i);
            let y = text_y(top + (i - start) as f32 * lh, lh);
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
                    let (icon, fg) = match state {
                        ToolState::Ok => ("\u{2713}", pal.success),
                        ToolState::Err => ("\u{2717}", pal.danger),
                        ToolState::Running => ("\u{25cc}", pal.accent),
                    };
                    push(overlay, col_x, y, icon.to_string(), fg, bg);
                    let lx = col_x + text_px(2, cw);
                    push(overlay, lx, y, l.label.clone(), pal.text_muted, bg);
                    push(overlay, lx + text_px(icons::cells(&l.label), cw), y, l.text.clone(), faint, bg);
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
    /// Details panel scroll offset in px.
    panel_scroll: f32,
    /// Pane was wide enough for the details panel last frame.
    wide: bool,
    /// Last `used/budget` read from jcode's status line, and when.
    meter: Option<(Instant, Option<(u64, u64)>)>,
        if text.is_empty() {
            return;
        }
        let Some(PaneKind::Terminal(tp)) = self.panes.get_mut(&id).map(|p| &mut p.kind) else { return };
        let mode = *tp.terminal.lock().mode();
        let _ = tp.notifier.0.send(Msg::Input(submit_bytes(&text, mode).into()));
        tp.stopq.note_sent();
        if let Some(ui) = self.harness.panes.get_mut(&id) {
            ui.draft.clear();
            ui.scroll = 0;
            ui.pending = Some((text, Instant::now()));
    /// Details panel rects of the last frame (wheel routing).
    panels: Vec<(PaneId, PaneRect)>,
    /// User closed the details panel (panes wide enough to show it by default).
    panel_off: bool,
    /// User opened the details panel on a pane too narrow to show it by default.
    panel_peek: bool,
    /// Usage limit rows for the panel, keyed by the usage snapshot generation.
    usage_rows: (u64, Vec<usage::Row>),
        }
    }

    fn harness_push(&mut self, id: PaneId, s: &str) {
        if let Some(ui) = self.harness.panes.get_mut(&id) {
            for c in s.chars() {
                if ui.draft.len() >= MAX_DRAFT {
                    break;
    Details,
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
                    if ctrl {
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
                let empty = self.harness.panes.get(&id).is_none_or(|u| u.draft.is_empty());
                if !empty {
                    if let Some(ui) = self.harness.panes.get_mut(&id) {
                        ui.draft.clear();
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
            Key::Named(NamedKey::Insert) if shift => {
                if let Some(t) = clipboard_text() {
                    self.harness_push(id, &t.replace("\r\n", "\n"));
                }
            },
            Key::Named(NamedKey::Space) => self.harness_push(id, " "),
            Key::Named(NamedKey::Tab) => self.harness_push(id, "    "),
            Key::Character(c) if ctrl && !alt && c.eq_ignore_ascii_case("v") => {
                if let Some(t) = clipboard_text() {
                    self.harness_push(id, &t.replace("\r\n", "\n"));
                }
            },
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
        let hit = self.harness.hits.iter().find(|(r, hid, _)| *hid == id && r.contains(px, py)).map(|(_, _, h)| *h);
        match hit {
            Some(Hit::Terminal) => {
                self.set_harness(id, false);
            },
            Some(Hit::Send) => self.harness_submit(id),
            Some(Hit::Stop) => {
                self.stopq_stop(id);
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
        let Some(&(id, _)) = self.harness.rects.iter().find(|(_, r)| r.contains(x, y)) else { return false };
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, dy) => (dy * 3.0).round() as isize,
            MouseScrollDelta::PixelDelta(p) => (p.y / 16.0).round() as isize,
        };
        if let Some(ui) = self.harness.panes.get_mut(&id) {
            ui.scroll = (ui.scroll as isize + lines).max(0) as usize;
        self.harness.panels.clear();
        }
        true
    }
}

#[cfg(test)]
mod tests {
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
            Item::Assistant("Looking.".into()),
            Item::Tool { name: "bash".into(), detail: "List files".into(), state: ToolState::Ok },
            Item::Tool { name: "read".into(), detail: "x.rs".into(), state: ToolState::Err },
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
        assert_eq!(&t.items[4..], &[
            Item::User("next".into()),
            Item::Tool { name: "grep".into(), detail: "foo".into(), state: ToolState::Running },
        ]);
    }
            right -= 6.0;
        }
        // Details panel: shown by default when the pane is wide enough, on request otherwise.
        let wide = r.width >= text_px(MIN_MAIN_COLS + PANEL_COLS, cw) + 60.0;
        let show_panel = if wide { !self.harness.panel_off } else { self.harness.panel_peek };
        self.harness.panes.entry(id).or_default().wide = wide;
        let dlabel = "\u{25e7} Details".to_string();
        let dw = text_px(icons::cells(&dlabel), cw) + 14.0;
        if right - dw > r.x + 80.0 {
            right -= dw;
            let br = PaneRect::new(right, r.y + 4.0, dw, bar_h - 9.0);
            let hov = is_hover(hover, br);
            let base = if show_panel { mix(surface, pal.accent, 0.18) } else { surface };
            let fill = if hov { pal.hover_on(base) } else { base };
            chrome::rounded_rect_r(&mut overlay.rects, br, fill, 1.0, 3);
            let fg = if show_panel || hov { pal.text_primary } else { pal.text_muted };
            push(overlay, br.x + 7.0, ty, dlabel, fg, fill);
            self.harness.hits.push((br, id, Hit::Details));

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
            Item::Tool { name: "bash".into(), detail: "ls".into(), state: ToolState::Ok },
        ];
        let l = layout(&items, 40);
        let styles: Vec<Style> = l.iter().map(|l| l.style).collect();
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
            });
            let ui = self.harness.panes.entry(id).or_default();
            harness_panel::draw(&rows, prect, &mut ui.panel_scroll, cw, ch, pal, overlay);
            self.harness.panels.push((id, prect));
            PaneRect::new(r.x, r.y, (r.width - pw).max(1.0), r.height)
        } else {
            r
        };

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
        assert_eq!(l[8].label, "bash ");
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
        assert!(composer_hint(200).contains("PgUp/PgDn scroll"));
        assert_eq!(composer_hint(3), "");
    }

    #[test]
    fn view_setting_cycles() {
        assert_eq!(JcodeView::default(), JcodeView::Terminal);
        assert_eq!(JcodeView::Terminal.next(), JcodeView::Harness);
        assert_eq!(JcodeView::Harness.next().label(), "Terminal");
    }
}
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
