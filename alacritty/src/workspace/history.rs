//! Sidebar THREADS past sessions: the active project's earlier jcode sessions grouped by day, each
//! expandable to its prompts and final replies. Clicking a session row expands it, the
//! `Resume` row reopens it in a pane (`Workspace::open_thread`), and prompt / reply rows copy
//! their full text to the clipboard.
//!
//! Session rows come from the shared thread index (`threads::index`, no IO). Prompts and
//! replies are parsed from `~/.jcode/sessions/<id>.json` plus its `.journal.jsonl` on a
//! background thread, cached per session (small LRU), and rechecked by (mtime, len) at most
//! every few seconds. UI-thread calls only take a short mutex and clone an `Arc`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::de::{Deserializer, SeqAccess, Visitor};
use serde::Deserialize;
use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use alacritty_terminal::event::Event as TerminalEvent;

use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::display::{OverlayTextLine, SizeInfo};
use crate::display::OverlayRect;
use crate::event::{Event, EventProxy, EventType};
use crate::workspace::chrome::{self, is_hover, text_px};
use crate::workspace::icons::{self, Icon};
use crate::workspace::layout::PaneRect;
use crate::workspace::projects::{self, SectionMetrics};
use crate::workspace::sidebar::SidebarHit;
use crate::workspace::sidebar_geom;
use crate::workspace::theme::StudioPalette;
use crate::workspace::threads::ThreadInfo;
use crate::workspace::Workspace;

/// Session rows shown by default / after "Show all".
const DEFAULT_ROWS: usize = 8;
const ALL_ROWS: usize = 60;
/// Prompt + reply rows shown under an expanded session (the most recent ones).
const MAX_ENTRY_ROWS: usize = 12;
/// Max chars kept per prompt / reply (copied in full up to this).
const MAX_TEXT: usize = 32 * 1024;
/// Sessions kept parsed in memory.
const MAX_CACHED: usize = 8;
/// Recheck an expanded session's files at most this often.
const RECHECK: Duration = Duration::from_secs(4);

/// Past-session row clicks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryHit {
    /// Expand / collapse a session's prompts.
    Toggle(String),
    /// Reopen the session in a pane.
    Resume(String),
    /// Copy prompt / reply `idx` of a session.
    Copy(String, usize),
    /// Show all sessions / fewer.
    More,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Prompt,
    Reply,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub updated: u64,
}

/// Past-session UI state, owned by the sidebar.
#[derive(Clone, Debug, Default)]
pub struct HistoryUi {
    pub expanded: Option<String>,
    pub show_all: bool,
    /// `show_all` the rows were built with.
    built_all: bool,
    pub rows: Vec<SessionRow>,
    /// Sessions in the project (rows may be capped).
    pub total: usize,
    /// One-line project summary.
    pub summary: Option<String>,
}

impl HistoryUi {
    /// Rows must be rebuilt (e.g. "Show all" was toggled).
    pub fn stale(&self) -> bool {
        self.show_all != self.built_all
    }

    pub fn rebuild(&mut self, index: &[ThreadInfo], project: Option<&Path>) {
        self.built_all = self.show_all;
        let limit = if self.show_all { ALL_ROWS } else { DEFAULT_ROWS };
        let (rows, total) = project_sessions(index, project, limit);
        self.rows = rows;
        self.total = total;
        self.summary = project.and_then(crate::workspace::threads::project_summary);
    }

    pub fn toggle(&mut self, id: &str) {
        self.expanded = if self.expanded.as_deref() == Some(id) { None } else { Some(id.to_string()) };
    }
}

/// Sessions of `project` (all when None), newest first, capped at `limit`; plus the total.
pub fn project_sessions(
    index: &[ThreadInfo],
    project: Option<&Path>,
    limit: usize,
) -> (Vec<SessionRow>, usize) {
    let key = project.map(projects::path_key);
    let mut total = 0;
    let mut rows = Vec::new();
    for t in index {
        let matches = match (&key, &t.working_dir) {
            (Some(k), Some(w)) => projects::path_key(w) == *k,
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !matches {
            continue;
        }
        total += 1;
        let title = [&t.summary, &t.raw_title, &t.id]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_default();
        rows.push(SessionRow { id: t.id.clone(), title, updated: t.updated });
    }
    rows.sort_by(|a, b| b.updated.cmp(&a.updated));
    rows.truncate(limit);
    (rows, total)
}

/// Day group label for a session updated at `t` (unix secs, UTC days).
pub fn day_bucket(now: u64, t: u64) -> &'static str {
    match (now / 86_400).saturating_sub(t / 86_400) {
        0 => "Today",
        1 => "Yesterday",
        2..=6 => "This week",
        7..=30 => "This month",
        _ => "Older",
    }
}

/// First non-empty line, whitespace collapsed.
pub fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct Doc {
    #[serde(default)]
    messages: Vec<Msg>,
}

#[derive(Deserialize, Default)]
struct JournalLine {
    #[serde(default)]
    append_messages: Vec<Msg>,
}

#[derive(Deserialize, Default)]
struct Msg {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    role: String,
    #[serde(default)]
    display_role: Option<String>,
    #[serde(default, deserialize_with = "de_content")]
    content: Vec<Block>,
}

#[derive(Deserialize, Default)]
struct Block {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    text: Option<String>,
}

/// `content` is normally a block list; accept a bare string (or null) too.
fn de_content<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Block>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Vec<Block>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("message content")
        }

        fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
            Ok(vec![Block { kind: "text".into(), text: Some(s.to_string()) }])
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(b) = seq.next_element::<Block>()? {
                if b.kind == "text" {
                    out.push(b);
                }
            }
            Ok(out)
        }
    }
    d.deserialize_any(V)
}

fn clip(mut s: String) -> String {
    if s.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("...");
    }
    s
}

fn message_text(m: &Msg) -> String {
    let mut out = String::new();
    for b in &m.content {
        let Some(t) = b.text.as_deref().map(str::trim) else { continue };
        if t.is_empty() || t.starts_with("<system-reminder>") {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(t);
    }
    out
}

/// Prompts and the final reply to each, in order.
fn turns(msgs: impl IntoIterator<Item = Msg>) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut reply: Option<String> = None;
    for m in msgs {
        if let Some(id) = &m.id {
            if !seen.insert(id.clone()) {
                continue;
            }
        }
        if m.display_role.as_deref() == Some("system") {
            continue;
        }
        let text = message_text(&m);
        if text.is_empty() {
            continue;
        }
        match m.role.as_str() {
            "user" => {
                if let Some(r) = reply.take() {
                    out.push(Entry { role: Role::Reply, text: clip(r) });
                }
                out.push(Entry { role: Role::Prompt, text: clip(text) });
            },
            "assistant" => reply = Some(text),
            _ => {},
        }
    }
    if let Some(r) = reply {
        out.push(Entry { role: Role::Reply, text: clip(r) });
    }
    out
}

/// Parse a session snapshot plus its append-only journal into prompt / reply entries.
pub fn parse_session(json: &str, journal: Option<&str>) -> Vec<Entry> {
    let mut msgs = serde_json::from_str::<Doc>(json).map(|d| d.messages).unwrap_or_default();
    if let Some(j) = journal {
        for line in j.lines().filter(|l| !l.trim().is_empty()) {
            if let Ok(l) = serde_json::from_str::<JournalLine>(line) {
                msgs.extend(l.append_messages);
            }
        }
    }
    turns(msgs)
}

// ---------------------------------------------------------------------------------------------
// Background cache
// ---------------------------------------------------------------------------------------------

type Stamp = (u64, u64, u64);

struct Loaded {
    stamp: Stamp,
    entries: Arc<Vec<Entry>>,
    checked: Instant,
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Loaded>,
    lru: VecDeque<String>,
    loading: HashSet<String>,
    wake: Option<EventProxy>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> MutexGuard<'static, State> {
    STATE.get_or_init(|| Mutex::new(State::default())).lock().unwrap_or_else(|e| e.into_inner())
}

fn sessions_dir() -> PathBuf {
    home::home_dir().map(|h| h.join(".jcode")).unwrap_or_else(|| PathBuf::from(".jcode")).join("sessions")
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn session_paths(dir: &Path, id: &str) -> (PathBuf, PathBuf) {
    (dir.join(format!("{id}.json")), dir.join(format!("{id}.journal.jsonl")))
}

fn stamp(json: &Path, journal: &Path) -> Option<Stamp> {
    let m = fs::metadata(json).ok()?;
    let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
    let jlen = fs::metadata(journal).map_or(0, |m| m.len());
    Some((mtime, m.len(), jlen))
}

/// Read and parse session `id` from `dir`.
pub fn load_from(dir: &Path, id: &str) -> Option<Vec<Entry>> {
    let (json, journal) = session_paths(dir, id);
    let text = fs::read_to_string(&json).ok()?;
    let jtext = fs::read_to_string(&journal).ok();
    Some(parse_session(&text, jtext.as_deref()))
}

/// Cached prompts / replies of session `id`; kicks a background (re)load when missing or due
/// for a recheck. Never blocks on IO.
pub fn entries(id: &str, wake: Option<&EventProxy>) -> Option<Arc<Vec<Entry>>> {
    let mut st = state();
    if st.wake.is_none() {
        st.wake = wake.cloned();
    }
    let (out, prev, due) = match st.cache.get_mut(id) {
        Some(l) => {
            let due = l.checked.elapsed() >= RECHECK;
            if due {
                l.checked = Instant::now();
            }
            (Some(l.entries.clone()), Some(l.stamp), due)
        },
        None => (None, None, true),
    };
    if due && valid_id(id) && st.loading.insert(id.to_string()) {
        let id = id.to_string();
        let spawned = std::thread::Builder::new()
            .name("jcode-history-load".into())
            .spawn({
                let id = id.clone();
                move || load(id, prev)
            });
        if spawned.is_err() {
            st.loading.remove(&id);
        }
    }
    out
}

fn load(id: String, prev: Option<Stamp>) {
    let dir = sessions_dir();
    let (json, journal) = session_paths(&dir, &id);
    let now = stamp(&json, &journal);
    if now.is_some() && now == prev {
        state().loading.remove(&id);
        return;
    }
    let entries = load_from(&dir, &id).unwrap_or_default();
    let wake = {
        let mut st = state();
        st.loading.remove(&id);
        st.cache.insert(id.clone(), Loaded {
            stamp: now.unwrap_or_default(),
            entries: Arc::new(entries),
            checked: Instant::now(),
        });
        st.lru.retain(|x| *x != id);
        st.lru.push_back(id);
        while st.lru.len() > MAX_CACHED {
            if let Some(old) = st.lru.pop_front() {
                st.cache.remove(&old);
            }
        }
        st.wake.clone()
    };
    if let Some(w) = wake {
        w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
    }
}

/// Full text of a cached entry.
pub fn entry_text(id: &str, idx: usize) -> Option<(Role, String)> {
    let st = state();
    st.cache.get(id)?.entries.get(idx).map(|e| (e.role, e.text.clone()))
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

fn push(text: &mut Vec<OverlayTextLine>, x: f32, y: f32, s: String, fg: Rgb, bg: Rgb) {
    text.push(OverlayTextLine { x: x.round(), y: y.round(), text: s, fg, bg });
}

/// Draw the past-session rows of the THREADS section, skipping sessions in `open` (already
/// listed as open tabs). Returns the new `cur_y`.
#[allow(clippy::too_many_arguments)]
pub fn build_section(
    ui: &HistoryUi,
    open: &[String],
    m: &SectionMetrics,
    mut cur_y: f32,
    now_secs: u64,
    hover: Option<(f32, f32)>,
    wake: Option<&EventProxy>,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
    zones: &mut Vec<(PaneRect, SidebarHit)>,
) -> f32 {
    let (cw, ch) = (m.cell_w.max(1.0), m.cell_h);
    let row_h = m.row_h;
    let small_h = (ch + 4.0).round();
    let hover_bg = pal.hover_on(pal.sidebar_bg);
    let max_chars = ((m.inner_w - 14.0) / cw).floor().max(4.0) as usize;
    let text_y = |y: f32, h: f32| (y + (h - ch) * 0.5).round().max(y + 1.0);
    let faint = pal.text_faint();

    if let Some(s) = ui.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        if cur_y + small_h < m.limit_y {
            push(text, m.pad_x + 8.0, text_y(cur_y, small_h), icons::clip_cells(s, max_chars), faint, pal.sidebar_bg);
            cur_y += small_h + 2.0;
        }
    }

    let mut bucket = "";
    for row in ui.rows.iter().filter(|r| !open.contains(&r.id)) {
        let b = if row.updated > 0 { day_bucket(now_secs, row.updated) } else { "" };
        if b != bucket && !b.is_empty() {
            bucket = b;
            if cur_y + small_h + row_h >= m.limit_y {
                break;
            }
            push(text, m.pad_x + 4.0, text_y(cur_y, small_h), b.to_string(), faint, pal.sidebar_bg);
            cur_y += small_h;
        }
        if cur_y + row_h >= m.limit_y {
            break;
        }
        let open = ui.expanded.as_deref() == Some(row.id.as_str());
        let r = PaneRect::new(m.pad_x, cur_y, m.inner_w, row_h);
        let hovered = is_hover(hover, r);
        let bg = if open {
            pal.pill_active_bg
        } else if hovered {
            hover_bg
        } else {
            pal.sidebar_bg
        };
        if open || hovered {
            chrome::rounded_rect(rects, r, bg);
        }
        let chevron = if open { Icon::Unfolded.glyph() } else { Icon::Folded.glyph() };
        let age = if row.updated > 0 {
            sidebar_geom::short_age(now_secs.saturating_sub(row.updated))
        } else {
            String::new()
        };
        let left = format!("{chevron} {}", row.title);
        let (line, rcol) = crate::workspace::sidebar::split_row(&left, &age, max_chars);
        let ty = text_y(cur_y, row_h);
        let fg = if open || hovered { pal.text_primary } else { pal.text_muted };
        push(text, r.x + 8.0, ty, line, fg, bg);
        if let Some(col) = rcol {
            push(text, r.x + 8.0 + text_px(col, cw), ty, age, faint, bg);
        }
        zones.push((r, SidebarHit::History(HistoryHit::Toggle(row.id.clone()))));
        cur_y += row_h + 1.0;
        if open {
            cur_y = build_entries(&row.id, m, cur_y, hover, wake, pal, rects, text, zones);
        }
    }

    // "Show all" / "Show fewer".
    let more = if ui.show_all && ui.total > DEFAULT_ROWS {
        Some("Show fewer".to_string())
    } else if !ui.show_all && ui.total > ui.rows.len() {
        Some(format!("Show all ({})", ui.total))
    } else {
        None
    };
    if let Some(label) = more {
        if cur_y + small_h < m.limit_y {
            let r = PaneRect::new(m.pad_x, cur_y, m.inner_w, small_h);
            let hovered = is_hover(hover, r);
            let bg = if hovered { hover_bg } else { pal.sidebar_bg };
            if hovered {
                chrome::rounded_rect(rects, r, bg);
            }
            push(text, r.x + 8.0, text_y(cur_y, small_h), icons::clip_cells(&label, max_chars), if hovered { pal.text_primary } else { pal.accent }, bg);
            zones.push((r, SidebarHit::History(HistoryHit::More)));
            cur_y += small_h + 1.0;
        }
    }
    cur_y
}

/// Resume row plus the latest prompts / replies of an expanded session.
#[allow(clippy::too_many_arguments)]
fn build_entries(
    id: &str,
    m: &SectionMetrics,
    mut cur_y: f32,
    hover: Option<(f32, f32)>,
    wake: Option<&EventProxy>,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
    zones: &mut Vec<(PaneRect, SidebarHit)>,
) -> f32 {
    let (cw, ch) = (m.cell_w.max(1.0), m.cell_h);
    let h = (ch + 4.0).round();
    let indent = 14.0;
    let x0 = m.pad_x + indent;
    let w = (m.inner_w - indent).max(10.0);
    let max_chars = ((w - 12.0) / cw).floor().max(4.0) as usize;
    let hover_bg = pal.hover_on(pal.sidebar_bg);
    let faint = pal.text_faint();
    let ty = |y: f32| (y + (h - ch) * 0.5).round().max(y + 1.0);
    // Thin guide line on the left of the expanded block.
    let top = cur_y;

    let mut row = |cur_y: &mut f32, label: String, fg: Rgb, hit: Option<SidebarHit>, rects: &mut Vec<OverlayRect>, text: &mut Vec<OverlayTextLine>| {
        let r = PaneRect::new(x0, *cur_y, w, h);
        let hovered = hit.is_some() && is_hover(hover, r);
        let bg = if hovered { hover_bg } else { pal.sidebar_bg };
        if hovered {
            chrome::rounded_rect(rects, r, bg);
        }
        push(text, r.x + 6.0, ty(*cur_y), icons::clip_cells(&label, max_chars), if hovered { pal.text_primary } else { fg }, bg);
        if let Some(hit) = hit {
            zones.push((r, hit));
        }
        *cur_y += h + 1.0;
    };

    if cur_y + h < m.limit_y {
        row(&mut cur_y, "\u{25b6} Resume in pane".into(), pal.accent, Some(SidebarHit::History(HistoryHit::Resume(id.to_string()))), rects, text);
    }
    match entries(id, wake) {
        None => {
            if cur_y + h < m.limit_y {
                row(&mut cur_y, "Loading...".into(), faint, None, rects, text);
            }
        },
        Some(list) if list.is_empty() => {
            if cur_y + h < m.limit_y {
                row(&mut cur_y, "No prompts".into(), faint, None, rects, text);
            }
        },
        Some(list) => {
            let skip = list.len().saturating_sub(MAX_ENTRY_ROWS);
            if skip > 0 && cur_y + h < m.limit_y {
                row(&mut cur_y, format!("{skip} earlier (resume to see all)"), faint, None, rects, text);
            }
            for (i, e) in list.iter().enumerate().skip(skip) {
                if cur_y + h >= m.limit_y {
                    break;
                }
                let (label, fg) = match e.role {
                    Role::Prompt => (format!("> {}", first_line(&e.text)), pal.text_primary),
                    Role::Reply => (format!("  {}", first_line(&e.text)), pal.text_muted),
                };
                row(&mut cur_y, label, fg, Some(SidebarHit::History(HistoryHit::Copy(id.to_string(), i))), rects, text);
            }
        },
    }
    if cur_y > top + 1.0 {
        chrome::fill(rects, PaneRect::new(m.pad_x + 7.0, top, 1.0, (cur_y - top - 2.0).max(1.0)), pal.border);
    }
    cur_y + 4.0
}

// ---------------------------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------------------------

fn set_clipboard_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        use copypasta::ClipboardProvider;
        copypasta::ClipboardContext::new().ok().and_then(|mut c| c.set_contents(text.to_owned()).ok()).is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

impl Workspace {
    pub(super) fn handle_history_hit(
        &mut self,
        hit: HistoryHit,
        config: &Rc<UiConfig>,
        size: SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        match hit {
            HistoryHit::Toggle(id) => self.sidebar.history.toggle(&id),
            HistoryHit::More => self.sidebar.history.show_all = !self.sidebar.history.show_all,
            HistoryHit::Resume(id) => {
                self.open_thread(&id, config, size, window_id, proxy);
            },
            HistoryHit::Copy(id, idx) => {
                let msg = match entry_text(&id, idx) {
                    Some((role, t)) if set_clipboard_text(&t) => {
                        format!("Copied {}", if role == Role::Prompt { "prompt" } else { "reply" })
                    },
                    Some(_) => "Could not open the clipboard".to_string(),
                    None => "Still loading".to_string(),
                };
                let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), window_id));
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = r#"{"id":"session_a_1_x","title":"t","messages":[
        {"id":"m0","role":"user","content":[{"type":"text","text":"<system-reminder>\nctx\n</system-reminder>"}],"display_role":"system"},
        {"id":"m1","role":"user","content":[{"type":"text","text":"  Fix the sidebar\nplease  "}]},
        {"id":"m2","role":"assistant","content":[{"type":"text","text":"Looking."},{"type":"tool_use","id":"c","name":"bash","input":{"command":"dir","nested":[1,{"a":"b"}]}}]},
        {"id":"m3","role":"user","content":[{"type":"tool_result","tool_use_id":"c","content":"ok"}]},
        {"id":"m4","role":"assistant","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"Done: fixed."}]},
        {"id":"m5","role":"user","content":"second prompt"}
    ]}"#;

    #[test]
    fn parses_prompts_and_final_replies() {
        let e = parse_session(SESSION, None);
        assert_eq!(e, vec![
            Entry { role: Role::Prompt, text: "Fix the sidebar\nplease".into() },
            Entry { role: Role::Reply, text: "Done: fixed.".into() },
            Entry { role: Role::Prompt, text: "second prompt".into() },
        ]);
        assert_eq!(first_line(&e[0].text), "Fix the sidebar");
    }

    #[test]
    fn journal_appends_and_dedupes() {
        let journal = concat!(
            r#"{"meta":{"title":"t"},"append_messages":[{"id":"m5","role":"user","content":"second prompt"},{"id":"m6","role":"assistant","content":[{"type":"text","text":"Answer two"}]}]}"#,
            "\n\n",
            "not json\n",
            r#"{"meta":{},"append_messages":[{"id":"m7","role":"user","content":[{"type":"text","text":"third"}]}]}"#,
        );
        let e = parse_session(SESSION, Some(journal));
        let texts: Vec<_> = e.iter().map(|e| (e.role, e.text.as_str())).collect();
        assert_eq!(texts[2..], [(Role::Prompt, "second prompt"), (Role::Reply, "Answer two"), (Role::Prompt, "third")]);
        assert!(parse_session("garbage", None).is_empty());
    }

    #[test]
    fn long_text_is_clipped_on_char_boundary() {
        let big = "é".repeat(MAX_TEXT);
        let json = format!(r#"{{"messages":[{{"role":"user","content":"{big}"}}]}}"#);
        let e = parse_session(&json, None);
        assert!(e[0].text.len() <= MAX_TEXT + 3 && e[0].text.ends_with("..."));
    }

    fn thread(id: &str, dir: Option<&str>, updated: u64, summary: &str) -> ThreadInfo {
        ThreadInfo {
            id: id.into(),
            summary: summary.into(),
            raw_title: format!("raw {id}"),
            working_dir: dir.map(PathBuf::from),
            updated,
            ..Default::default()
        }
    }

    #[test]
    fn groups_sessions_by_project_and_caps() {
        // Case and separator folding only applies to Windows paths.
        let (proj, other, proj_alt) = if cfg!(windows) {
            ("F:\\proj", "F:\\other", "f:/proj/")
        } else {
            ("/home/u/proj", "/home/u/other", "/home/u/proj/")
        };
        let index = vec![
            thread("a", Some(proj), 300, "Alpha"),
            thread("b", Some(other), 250, "Beta"),
            thread("c", Some(proj_alt), 200, ""),
            thread("d", None, 100, "Delta"),
            thread("e", Some(proj), 400, "Echo"),
        ];
        let (rows, total) = project_sessions(&index, Some(Path::new(proj)), 2);
        assert_eq!(total, 3);
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["e", "a"]);
        let (rows, _) = project_sessions(&index, Some(Path::new(proj)), 10);
        assert_eq!(rows[2].title, "raw c");
        let (rows, total) = project_sessions(&index, None, 10);
        assert_eq!((rows.len(), total), (5, 5));
    }

    #[test]
    fn day_buckets() {
        let now = 100 * 86_400 + 3600;
        assert_eq!(day_bucket(now, now - 60), "Today");
        assert_eq!(day_bucket(now, now - 86_400), "Yesterday");
        assert_eq!(day_bucket(now, now - 3 * 86_400), "This week");
        assert_eq!(day_bucket(now, now - 20 * 86_400), "This month");
        assert_eq!(day_bucket(now, now - 90 * 86_400), "Older");
    }

    #[test]
    fn ui_toggle_and_stale() {
        let mut ui = HistoryUi::default();
        ui.toggle("a");
        assert_eq!(ui.expanded.as_deref(), Some("a"));
        ui.toggle("a");
        assert!(ui.expanded.is_none());
        assert!(!ui.stale());
        ui.show_all = true;
        assert!(ui.stale());
        ui.rebuild(&[], None);
        assert!(!ui.stale());
    }

    #[test]
    fn loads_from_dir_and_rejects_bad_ids() {
        let dir = std::env::temp_dir().join(format!("jcode_hist_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("session_a_1_x.json"), SESSION).unwrap();
        fs::write(
            dir.join("session_a_1_x.journal.jsonl"),
            r#"{"append_messages":[{"id":"z","role":"assistant","content":[{"type":"text","text":"tail"}]}]}"#,
        )
        .unwrap();
        let e = load_from(&dir, "session_a_1_x").unwrap();
        assert_eq!(e.last().unwrap().text, "tail");
        assert!(load_from(&dir, "missing").is_none());
        assert!(!valid_id("..\\x") && !valid_id("") && valid_id("session_a_1_x"));
        let _ = fs::remove_dir_all(&dir);
    }
}
