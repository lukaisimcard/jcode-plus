//! Stop / Queue composer controls for jcode terminal panes.
//!
//! Busy detection: jcode reports its turn state in the terminal title it sets (OSC 0/2),
//! `jcode/<server> <Client> · work ~9s` while a turn runs and `... · last ~19s` once idle.
//! Each frame only compares that cached title string per pane (no grid scans), and the
//! title itself changes whenever jcode's state does, which wakes the window.
//!
//! Key sequences (from jcode's TUI help and key handler):
//! - Esc interrupts the running turn ("Interrupting..."). When the app enabled the kitty
//!   keyboard protocol it is sent as `CSI 27 u`, exactly what a physical Esc press produces.
//! - Typing a message and pressing Enter while a turn runs queues it (soft interrupt, injected
//!   at the next safe point, or held until the turn ends in queue mode). When idle the same
//!   input simply sends. The text goes in as one bracketed paste followed by Enter.

use winit::event::KeyEvent;
use winit::keyboard::{Key, ModifiersState, NamedKey};

use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::term::TermMode;

use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::workspace::chrome::{self, GlassState};
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::theme::StudioPalette;
use crate::workspace::{Pane, PaneKind, Workspace};

const MAX_INPUT_CHARS: usize = 4000;
const SWALLOW_CAP: usize = 16;
/// Message sent by Resume after a stopped turn.
pub const RESUME_MESSAGE: &str = "continue";

/// Height of the composer footer strip under every studio pane.
pub fn footer_height(cell_h: f32) -> f32 {
    (cell_h + 6.0).round().max(20.0)
}

/// jcode turn state parsed from the terminal title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleState<'a> {
    /// A turn is running; carries jcode's elapsed hint (e.g. `~9s`) when present.
    Busy(Option<&'a str>),
    Idle,
    /// Not a jcode status title (startup title, plain shell, ...).
    Unknown,
}

/// Parse jcode's `... · work ~9s` / `... · last ~19s` title suffix.
pub fn parse_title(title: &str) -> TitleState<'_> {
    let Some((_, seg)) = title.rsplit_once('\u{00b7}') else { return TitleState::Unknown };
    let seg = seg.trim();
    let word = |w: &str| {
        seg.strip_prefix(w).filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    };
    if let Some(rest) = word("work") {
        let rest = rest.trim();
        return TitleState::Busy((!rest.is_empty()).then_some(rest));
    }
    if word("last").is_some() {
        return TitleState::Idle;
    }
    TitleState::Unknown
}

/// Per-pane busy/queue state (lives in the terminal pane, so it follows detached panes).
#[derive(Debug)]
pub struct PaneStopq {
    title: String,
    /// jcode is running a turn.
    pub busy: bool,
    /// jcode's own elapsed hint while busy (e.g. `~9s`).
    pub elapsed: String,
    /// Messages sent through jcode+ while busy, until jcode is idle again.
    pub queued: u32,
    /// Stop was requested and jcode has not reported idle yet.
    pub stopping: bool,
    /// The user stopped this turn and has not resumed it (offers Resume while idle).
    pub paused: bool,
    /// The title has reported a jcode turn state at least once (sticky: jcode stays the app
    /// even while its title shows only a thread name).
    pub seen_jcode: bool,
    /// When the current (or last) turn started, as a FILETIME (Stop reaps what it spawned).
    pub turn_started: Option<u64>,
    /// What was typed into jcode's prompt since the last Enter (None once unknowable).
    typed: Option<String>,
}

impl Default for PaneStopq {
    fn default() -> Self {
        Self {
            title: String::new(),
            busy: false,
            elapsed: String::new(),
            queued: 0,
            stopping: false,
            paused: false,
            seen_jcode: false,
            turn_started: None,
            typed: Some(String::new()),
        }
    }
}

/// Longest prompt the typed-"stop" tracker keeps.
const TYPED_CAP: usize = 32;

/// A bare "stop" prompt or utterance (case-insensitive, trimmed, optional punctuation/quotes).
pub fn is_stop_word(text: &str) -> bool {
    let t = text.trim().trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace() || "“”‘’。！".contains(c));
    t.eq_ignore_ascii_case("stop")
}

impl PaneStopq {
    /// Track a key typed into this pane's jcode prompt. Returns true when Enter would submit a
    /// bare "stop" (the caller turns it into Stop instead).
    fn track_key(&mut self, key: &Key, text: Option<&str>, mods: ModifiersState) -> bool {
        if mods.control_key() || mods.alt_key() || mods.super_key() {
            self.typed = None;
            return false;
        }
        match key {
            Key::Named(NamedKey::Enter) if mods.shift_key() => self.typed = None,
            Key::Named(NamedKey::Enter) => {
                let stop = self.typed.as_deref().is_some_and(is_stop_word);
                self.typed = Some(String::new());
                return stop;
            },
            Key::Named(NamedKey::Backspace) => {
                if let Some(t) = self.typed.as_mut() {
                    t.pop();
                }
            },
            Key::Named(NamedKey::Space) => self.push_typed(" "),
            Key::Named(NamedKey::Shift) => {},
            Key::Named(_) => self.typed = None,
            _ => match text {
                Some(t) => self.push_typed(t),
                None => self.typed = None,
            },
        }
        false
    }

    fn push_typed(&mut self, text: &str) {
        if let Some(t) = self.typed.as_mut() {
            t.extend(text.chars().filter(|c| !c.is_control()));
            if t.chars().count() > TYPED_CAP {
                self.typed = None;
            }
        }
    }

    /// The pane's title has reported a jcode turn state (busy or idle).
    pub fn is_jcode(&self) -> bool {
        parse_title(&self.title) != TitleState::Unknown
    }
    /// Feed the pane's current title. Returns true when it changed.
    pub fn observe_title(&mut self, title: Option<&str>) -> bool {
        let title = title.unwrap_or("");
        if title == self.title {
            return false;
        }
        self.title.clear();
        self.title.push_str(title);
        match parse_title(title) {
            TitleState::Busy(elapsed) => {
                self.seen_jcode = true;
                if !self.busy {
                    self.turn_started = Some(crate::workspace::proc_reap::now_filetime());
                }
                self.busy = true;
                // Busy titles keep ticking (`~9s`, `~10s`) until the interrupt lands.
                if !self.stopping {
                    self.paused = false;
                }
                self.elapsed.clear();
                self.elapsed.push_str(elapsed.unwrap_or(""));
            },
            TitleState::Idle => {
                self.seen_jcode = true;
                self.busy = false;
                self.stopping = false;
                self.queued = 0;
                self.elapsed.clear();
            },
            TitleState::Unknown => {},
        }
        true
    }

    /// A message was sent; while busy jcode queues it.
    pub fn note_sent(&mut self) {
        if self.busy {
            self.queued = self.queued.saturating_add(1);
        }
    }

    /// Stop was sent.
    pub fn note_stop(&mut self) {
        if self.busy {
            self.stopping = true;
            self.paused = true;
        }
    }

    /// Resume was sent: the next turn starts.
    pub fn note_resume(&mut self) {
        self.paused = false;
    }
}

impl Pane {
    /// Whether this is a jcode terminal pane currently running a turn.
    pub fn is_busy(&self) -> bool {
        matches!(&self.kind, PaneKind::Terminal(tp) if tp.stopq.busy)
    }
}

/// Bytes for jcode's interrupt key (Esc), encoded like a physical key press.
pub fn stop_bytes(mode: TermMode) -> &'static [u8] {
    if mode.contains(TermMode::WIN32_INPUT) {
        // ConPTY win32-input-mode: Esc press + release console records.
        b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
    } else if mode.intersects(TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC) {
        b"\x1b[27u"
    } else {
        b"\x1b"
    }
}

/// Bytes for a plain Enter key press.
pub fn enter_bytes(mode: TermMode) -> &'static [u8] {
    if mode.contains(TermMode::WIN32_INPUT) {
        // Enter press + release console records (a bare CR would also work, but this keeps
        // jcode's key state consistent with real typing).
        b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_"
    } else if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        b"\x1b[13u"
    } else {
        b"\r"
    }
}

/// Bytes for a Backspace key press.
pub fn backspace_bytes(mode: TermMode) -> &'static [u8] {
    if mode.contains(TermMode::WIN32_INPUT) {
        b"\x1b[8;14;8;1;0;1_\x1b[8;14;8;0;0;1_"
    } else if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        b"\x1b[127u"
    } else {
        b"\x7f"
    }
}

/// Message text as one (bracketed) paste followed by Enter. Control characters are stripped,
/// so the text can never end the paste early or inject keys.
pub fn message_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut out = Vec::with_capacity(clean.len() + 16);
    if mode.contains(TermMode::BRACKETED_PASTE) {
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
    } else {
        out.extend_from_slice(clean.as_bytes());
    }
    out.extend_from_slice(enter_bytes(mode));
    out
}

/// Stop / queue keyboard shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortcut {
    /// Ctrl+Shift+X: interrupt the focused jcode pane.
    Stop,
    /// Ctrl+Shift+Q: open the queue / send popover.
    Queue,
}

/// Stop/queue shortcut for `key` with the default chords (no user overrides).
#[cfg(test)]
pub fn shortcut(key: &Key, mods: ModifiersState) -> Option<Shortcut> {
    use crate::workspace::keybinds::{Chord, Keymap, Overrides};
    let chord = Chord::from_key(key, &mods)?;
    shortcut_for(Keymap::build(&Overrides::new()).lookup(&chord))
}

fn shortcut_for(action: Option<crate::workspace::keybinds::Action>) -> Option<Shortcut> {
    use crate::workspace::keybinds::Action;
    match action? {
        Action::StopResponse => Some(Shortcut::Stop),
        Action::QueueMessage => Some(Shortcut::Queue),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopqHit {
    Stop(PaneId),
    Resume(PaneId),
    Compose(PaneId),
    Footer(PaneId),
    Submit,
    Panel,
}

impl StopqHit {
    fn is_button(self) -> bool {
        matches!(self, Self::Stop(_) | Self::Resume(_) | Self::Compose(_) | Self::Submit)
    }
}

#[derive(Debug)]
struct Popover {
    pane: PaneId,
    text: String,
}

/// Window-level composer UI state (popover, hit zones, swallowed key releases).
#[derive(Debug, Default)]
pub struct StopqUi {
    popover: Option<Popover>,
    /// Draft kept when the popover is dismissed by clicking elsewhere.
    draft: Option<(PaneId, String)>,
    zones: Vec<(PaneRect, StopqHit)>,
    swallow: Vec<Key>,
}

impl StopqUi {
    fn hit(&self, px: f32, py: f32) -> Option<StopqHit> {
        self.zones.iter().rev().find(|(r, _)| r.contains(px, py)).map(|&(_, h)| h)
    }

    fn button_at(&self, p: Option<(f32, f32)>) -> Option<usize> {
        let (x, y) = p?;
        self.zones.iter().rposition(|(r, h)| h.is_button() && r.contains(x, y))
    }

    fn remember_key(&mut self, key: &Key) {
        if !self.swallow.iter().any(|k| same_key(k, key)) {
            if self.swallow.len() >= SWALLOW_CAP {
                self.swallow.remove(0);
            }
            self.swallow.push(key.clone());
        }
    }
}

fn same_key(a: &Key, b: &Key) -> bool {
    match (a, b) {
        (Key::Character(x), Key::Character(y)) => x.eq_ignore_ascii_case(y),
        _ => a == b,
    }
}

impl Workspace {
    /// Refresh every terminal pane's busy state from its title (once per frame).
    pub fn stopq_poll(&mut self) {
        for pane in self.panes.values_mut() {
            if let PaneKind::Terminal(tp) = &mut pane.kind {
                if let Some(term) = tp.terminal.try_lock_unfair() {
                    tp.stopq.observe_title(term.title());
                }
            }
        }
        if let Some(pop) = &self.stopq.popover {
            if !self.panes.get(&pop.pane).is_some_and(Pane::is_terminal) {
                self.stopq.popover = None;
            }
        }
    }

    fn focused_terminal_id(&self) -> Option<PaneId> {
        let id = self.active_pane_id();
        self.panes.get(&id).filter(|p| p.is_terminal()).map(|_| id)
    }

    /// Stop pane `id`: send jcode's interrupt key (jcode cancels and persists the turn), save
    /// the workspace, end dictation into it, and reap the processes the turn left running.
    pub fn stopq_stop(&mut self, id: PaneId) -> bool {
        let other_busy = self.panes.iter().any(|(pid, p)| *pid != id && p.is_busy());
        let Some(PaneKind::Terminal(tp)) = self.panes.get_mut(&id).map(|p| &mut p.kind) else {
            return false;
        };
        let mode = *tp.terminal.lock().mode();
        log::debug!("stopq: stop pane {:?} busy={}", id, tp.stopq.busy);
        let _ = tp.notifier.0.send(Msg::Input(stop_bytes(mode).into()));
        tp.stopq.note_stop();
        tp.event_proxy.send_event(crate::event::EventType::SaveWorkspace { reply_to: None });
        crate::workspace::proc_reap::reap_turn(tp.child_pid, tp.stopq.turn_started, other_busy);
        self.dictation_cancel_for(id);
        true
    }

    /// Typing hook for the focused jcode pane (keys the composer did not take). A bare "stop"
    /// submitted with Enter is erased from jcode's prompt and becomes Stop. True when consumed.
    pub(super) fn stopq_track_typing(&mut self, key: &KeyEvent, mods: ModifiersState) -> bool {
        let Some(id) = self.focused_terminal_id() else { return false };
        let Some(PaneKind::Terminal(tp)) = self.panes.get_mut(&id).map(|p| &mut p.kind) else {
            return false;
        };
        let typed = tp.stopq.typed.as_deref().map_or(0, |t| t.chars().count());
        if !tp.stopq.track_key(&key.logical_key, key.text.as_deref(), mods) || !tp.stopq.seen_jcode {
            return false;
        }
        let mode = *tp.terminal.lock().mode();
        let erase: Vec<u8> = backspace_bytes(mode).repeat(typed);
        let _ = tp.notifier.0.send(Msg::Input(erase.into()));
        self.stopq.remember_key(&key.logical_key);
        self.stopq_stop(id);
        true
    }

    /// Resume a stopped jcode turn in `id` by asking it to continue.
    pub fn stopq_resume(&mut self, id: PaneId) -> bool {
        if !self.stopq_send(id, RESUME_MESSAGE) {
            return false;
        }
        if let Some(PaneKind::Terminal(tp)) = self.panes.get_mut(&id).map(|p| &mut p.kind) {
            tp.stopq.note_resume();
        }
        true
    }

    /// Open the queue / send popover for `id`.
    pub fn stopq_open(&mut self, id: PaneId) {
        // Stock single-terminal mode draws no chrome, so there is nowhere to show the popover.
        if self.is_stock_single_terminal() || !self.panes.get(&id).is_some_and(Pane::is_terminal) {
            return;
        }
        let text = match self.stopq.draft.take() {
            Some((pane, text)) if pane == id => text,
            _ => String::new(),
        };
        self.stopq.popover = Some(Popover { pane: id, text });
    }

    /// Send `text` to pane `id` the way jcode queues (busy) or sends (idle) typed input.
    pub fn stopq_send(&mut self, id: PaneId, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let Some(PaneKind::Terminal(tp)) = self.panes.get_mut(&id).map(|p| &mut p.kind) else {
            return false;
        };
        let mode = *tp.terminal.lock().mode();
        log::debug!("stopq: send {} chars to pane {:?} busy={}", text.chars().count(), id, tp.stopq.busy);
        let _ = tp.notifier.0.send(Msg::Input(message_bytes(text, mode).into()));
        tp.stopq.note_sent();
        true
    }

    fn stopq_submit(&mut self) {
        if let Some(pop) = self.stopq.popover.take() {
            if is_stop_word(&pop.text) {
                self.stopq_stop(pop.pane);
            } else if !self.stopq_send(pop.pane, &pop.text) {
                // Nothing to send: keep the popover open.
                self.stopq.popover = Some(pop);
            }
        }
    }

    /// Key press hook (runs before the terminal). Returns true when consumed.
    pub fn stopq_key(&mut self, key: &KeyEvent, mods: ModifiersState) -> bool {
        let consumed = self.stopq_key_inner(key, mods);
        if consumed {
            self.stopq.remember_key(&key.logical_key);
        }
        consumed
    }

    fn stopq_key_inner(&mut self, key: &KeyEvent, mods: ModifiersState) -> bool {
        // Rebindable in Settings > Keyboard Shortcuts (registry ids stop_response / queue_message).
        let sc = shortcut_for(self.keybind_action(key, &mods));
        if let Some(pop) = self.stopq.popover.as_mut() {
            match sc {
                Some(Shortcut::Queue) => self.stopq.popover = None,
                Some(Shortcut::Stop) => {
                    let id = pop.pane;
                    self.stopq_stop(id);
                },
                None => match &key.logical_key {
                    Key::Named(NamedKey::Enter) => self.stopq_submit(),
                    Key::Named(NamedKey::Escape) => self.stopq.popover = None,
                    Key::Named(NamedKey::Backspace) => {
                        if mods.control_key() {
                            let keep = pop.text.trim_end().rfind(' ').map_or(0, |i| i + 1);
                            pop.text.truncate(keep);
                        } else {
                            pop.text.pop();
                        }
                    },
                    _ => {
                        if let Some(t) = key.text.as_ref() {
                            let room = MAX_INPUT_CHARS.saturating_sub(pop.text.chars().count());
                            pop.text.extend(t.chars().filter(|c| !c.is_control()).take(room));
                        }
                    },
                },
            }
            return true;
        }
        match sc {
            Some(Shortcut::Stop) => {
                if let Some(id) = self.focused_terminal_id() {
                    self.stopq_stop(id);
                }
                true
            },
            Some(Shortcut::Queue) => {
                if let Some(id) = self.focused_terminal_id() {
                    self.stopq_open(id);
                }
                true
            },
            None => false,
        }
    }

    /// Key release hook: swallow releases of keys whose press the composer consumed.
    pub fn stopq_key_release(&mut self, key: &Key) -> bool {
        if let Some(i) = self.stopq.swallow.iter().position(|k| same_key(k, key)) {
            self.stopq.swallow.swap_remove(i);
            return true;
        }
        self.stopq.popover.is_some()
    }

    /// Left-button press hook. Returns true when consumed.
    pub fn stopq_click(&mut self, px: f32, py: f32) -> bool {
        match self.stopq.hit(px, py) {
            Some(StopqHit::Resume(id)) => {
                self.stopq_resume(id);
            },
            Some(StopqHit::Stop(id)) => {
                self.stopq_stop(id);
            },
            Some(StopqHit::Compose(id)) => {
                if self.stopq.popover.as_ref().is_some_and(|p| p.pane == id) {
                    self.stopq_submit();
                } else {
                    self.stopq_open(id);
                }
            },
            Some(StopqHit::Submit) => self.stopq_submit(),
            Some(StopqHit::Panel) => {},
            Some(StopqHit::Footer(id)) => {
                if self.last_pane_rects.iter().any(|&(p, _)| p == id) {
                    self.active_tab_mut().focused_pane = id;
                    self.clear_active_unread();
                }
            },
            None => {
                if let Some(pop) = self.stopq.popover.take() {
                    if !pop.text.trim().is_empty() {
                        self.stopq.draft = Some((pop.pane, pop.text));
                    }
                }
                return false;
            },
        }
        true
    }

    /// Whether the hovered composer button changed (needs a redraw).
    pub fn stopq_hover_changed(&self, prev: Option<(f32, f32)>, now: (f32, f32)) -> bool {
        self.stopq.button_at(prev) != self.stopq.button_at(Some(now))
    }

    /// Draw composer footers for terminal panes and the open popover.
    pub fn build_stopq_overlay(
        &mut self,
        window_size: &SizeInfo,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        self.stopq.zones.clear();
        let (cw, ch) = self.ui_metrics(window_size);
        let cw = cw.max(1.0);
        let hover = self.hover_pos;
        let open_pane = self.stopq.popover.as_ref().map(|p| p.pane);
        let mut anchor = None;
        let fh = footer_height(ch);
        let focused = self.active_pane_id();
        for &(id, outer) in &self.last_pane_rects {
            let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) else {
                continue;
            };
            if self.harness_on(id) {
                continue;
            }
            let r = PaneRect::new(
                outer.x + 1.0,
                outer.y + outer.height - 1.0 - fh,
                (outer.width - 2.0).max(1.0),
                fh,
            );
            let ctx = FooterCtx {
                id,
                state: &tp.stopq,
                focused: id == focused,
                open: open_pane == Some(id),
                hover,
                cw,
                ch,
            };
            draw_footer(r, &ctx, pal, overlay, &mut self.stopq.zones);
            if open_pane == Some(id) {
                anchor = Some(r);
            }
        }

        let Some(pop) = &self.stopq.popover else { return };
        let Some(anchor) = anchor else {
            // Target pane is not visible (other tab): close instead of typing blind.
            self.stopq.popover = None;
            return;
        };
        let busy = self.panes.get(&pop.pane).is_some_and(Pane::is_busy);
        draw_popover(anchor, &pop.text, busy, hover, cw, ch, pal, overlay, &mut self.stopq.zones);
    }
}

struct FooterCtx<'a> {
    id: PaneId,
    state: &'a PaneStopq,
    focused: bool,
    open: bool,
    hover: Option<(f32, f32)>,
    cw: f32,
    ch: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Btn {
    Primary,
    Danger,
}

fn push_text(overlay: &mut WorkspaceRenderOverlay, x: f32, y: f32, text: String, fg: Rgb, bg: Rgb) {
    overlay.text.push(OverlayTextLine { x: x.round(), y, text, fg, bg });
}

/// Draw one button; returns the background the label sits on.
fn draw_button(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    kind: Btn,
    hovered: bool,
    active: bool,
    base_bg: Rgb,
    pal: &StudioPalette,
) -> Rgb {
    let st = &pal.style;
    if st.glossy {
        match kind {
            Btn::Primary => {
                let state = if active {
                    GlassState::Active
                } else if hovered {
                    GlassState::Hover
                } else {
                    GlassState::Primary
                };
                chrome::glass_button(rects, r, state, st);
            },
            Btn::Danger => {
                if hovered {
                    chrome::glass_button(rects, r, GlassState::Hover, st);
                }
                chrome::rounded_frame_r(rects, r, pal.danger, if hovered { 0.9 } else { 0.55 }, st.radius);
            },
        }
        return base_bg;
    }
    match kind {
        Btn::Primary => {
            let inner = if hovered || active { pal.hover_on(pal.pill_active_bg) } else { pal.pill_active_bg };
            chrome::rounded_outline(rects, r, pal.border_focus, inner);
            inner
        },
        Btn::Danger => {
            let inner = if hovered { chrome::mix(base_bg, pal.danger, 0.16) } else { base_bg };
            let border = if hovered { pal.danger } else { chrome::mix(pal.danger, base_bg, 0.45) };
            chrome::rounded_outline(rects, r, border, inner);
            inner
        },
    }
}

fn draw_footer(
    r: PaneRect,
    c: &FooterCtx<'_>,
    pal: &StudioPalette,
    overlay: &mut WorkspaceRenderOverlay,
    zones: &mut Vec<(PaneRect, StopqHit)>,
) {
    let (cw, ch) = (c.cw, c.ch);
    let st = &pal.style;
    let bg = if c.focused { pal.pane_header_bg } else { pal.pane_bg };
    if st.glossy {
        let body = PaneRect::new(r.x + 1.0, r.y, r.width - 2.0, r.height - 1.0);
        chrome::glossy_bar(&mut overlay.rects, body, st.status_top, st.status_bottom, false, st, 1.0);
    } else {
        chrome::fill(&mut overlay.rects, PaneRect::new(r.x + 1.0, r.y, r.width - 2.0, r.height), bg);
        chrome::fill(&mut overlay.rects, PaneRect::new(r.x, r.y, r.width, 1.0), pal.border);
    }
    zones.push((r, StopqHit::Footer(c.id)));

    let text_y = (r.y + (r.height - ch) * 0.5).round().max(r.y + 1.0);
    let btn_h = (r.height - 6.0).max(12.0);
    let btn_y = (r.y + 3.0).round();
    let s = c.state;

    // Fixed slots, right to left: [badge] [Stop] [Queue|Send]. Widths never depend on state.
    let compose_w = chrome::text_px(5, cw) + 20.0;
    let icon = (ch * 0.42).round().max(6.0);
    let stop_w = icon + 6.0 + chrome::text_px(4, cw) + 18.0;
    let compose = PaneRect::new((r.x + r.width - 6.0 - compose_w).round(), btn_y, compose_w, btn_h);
    let stop = PaneRect::new((compose.x - 6.0 - stop_w).round(), btn_y, stop_w, btn_h);
    let min_x = r.x + 8.0;
    if compose.x < min_x {
        return;
    }

    let label = if s.busy { "Queue" } else { "Send" };
    let hovered = chrome::is_hover(c.hover, compose);
    let lbg = draw_button(&mut overlay.rects, compose, Btn::Primary, hovered, c.open, bg, pal);
    let fg = if st.glossy { st.primary_text } else { pal.text_primary };
    let lx = compose.x + (compose.width - chrome::text_px(label.chars().count(), cw)) * 0.5;
    push_text(overlay, lx, text_y, label.to_string(), fg, lbg);
    zones.push((compose, StopqHit::Compose(c.id)));

    let stop_fits = stop.x >= min_x;
    if stop_fits && s.busy {
        let hovered = chrome::is_hover(c.hover, stop);
        let lbg = draw_button(&mut overlay.rects, stop, Btn::Danger, hovered, false, bg, pal);
        let sq = PaneRect::new(
            (stop.x + 9.0).round(),
            (stop.y + (stop.height - icon) * 0.5).round(),
            icon,
            icon,
        );
        chrome::rounded_rect(&mut overlay.rects, sq, pal.danger);
        let (txt, fg) = if s.stopping {
            ("Stop", pal.text_muted)
        } else {
            ("Stop", if hovered { pal.danger } else { pal.text_primary })
        };
        push_text(overlay, sq.x + icon + 6.0, text_y, txt.to_string(), fg, lbg);
        zones.push((stop, StopqHit::Stop(c.id)));
    } else if stop_fits && s.paused {
        let hovered = chrome::is_hover(c.hover, stop);
        let lbg = draw_button(&mut overlay.rects, stop, Btn::Primary, hovered, false, bg, pal);
        let fg = if st.glossy { st.primary_text } else { pal.text_primary };
        let label = "Resume";
        let lx = stop.x + ((stop.width - chrome::text_px(label.len(), cw)) * 0.5).max(4.0);
        push_text(overlay, lx, text_y, label.to_string(), fg, lbg);
        zones.push((stop, StopqHit::Resume(c.id)));
    }

    // Queued badge, left of the (reserved) Stop slot.
    let mut right_x = if stop_fits { stop.x - 8.0 } else { compose.x - 8.0 };
    if s.queued > 0 {
        let label = format!("{} queued", s.queued);
        let w = chrome::text_px(label.chars().count(), cw) + 14.0;
        if right_x - w >= min_x {
            let badge = PaneRect::new((right_x - w).round(), btn_y + 1.0, w, (btn_h - 2.0).max(10.0));
            let fill = chrome::mix(bg, pal.accent, if pal.is_light { 0.16 } else { 0.24 });
            chrome::rounded_rect(&mut overlay.rects, badge, fill);
            push_text(overlay, badge.x + 7.0, text_y, label, pal.accent, fill);
            right_x = badge.x - 8.0;
        }
    }

    // Status, left aligned.
    let (dot, status) = if s.stopping {
        (pal.danger, "Stopping".to_string())
    } else if s.busy {
        let e = if s.elapsed.is_empty() { String::new() } else { format!(" {}", s.elapsed) };
        (pal.warning, format!("Working{e}"))
    } else if s.paused {
        (pal.danger, "Stopped".to_string())
    } else {
        (pal.success, "Ready".to_string())
    };
    let x = r.x + 8.0;
    let room = ((right_x - x) / cw).floor();
    if room >= 3.0 {
        push_text(overlay, x, text_y, "\u{25cf}".to_string(), dot, bg);
        let n = (room as usize).saturating_sub(2);
        if n >= 3 {
            let fg = if s.busy { pal.text_primary } else { pal.text_muted };
            push_text(overlay, x + chrome::text_px(2, cw), text_y, chrome::ellipsize(&status, n), fg, bg);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_popover(
    anchor: PaneRect,
    text: &str,
    busy: bool,
    hover: Option<(f32, f32)>,
    cw: f32,
    ch: f32,
    pal: &StudioPalette,
    overlay: &mut WorkspaceRenderOverlay,
    zones: &mut Vec<(PaneRect, StopqHit)>,
) {
    let st = &pal.style;
    let pad = 8.0;
    let field_h = (ch + 8.0).round();
    let w = (cw * 52.0).max(300.0).min(anchor.width - 8.0).max(cw * 18.0).round();
    let h = (pad + ch + 6.0 + field_h + 6.0 + ch + pad).round();
    let x = (anchor.x + anchor.width - w - 4.0).round().max(0.0);
    let y = (anchor.y - h - 4.0).round().max(0.0);
    let panel = PaneRect::new(x, y, w, h);
    let bg = pal.pane_header_bg;
    if st.glossy {
        chrome::glass_panel(&mut overlay.rects, panel, st.side_top, st.side_bottom, st.active_border, st, 0.97);
    } else {
        // Soft drop shadow, then the card.
        let shadow = PaneRect::new(x + 2.0, y + 3.0, w, h);
        chrome::fill_a(&mut overlay.rects, shadow, pal.window_bg, 0.6);
        chrome::rounded_outline(&mut overlay.rects, panel, pal.border_focus, bg);
    }
    zones.push((panel, StopqHit::Panel));

    let verb = if busy { "Queue" } else { "Send" };
    let caption = if busy { "Queue a message for jcode (runs after this step)" } else { "Send a message to jcode" };
    let inner_w = w - 2.0 * pad;
    let max_chars = (inner_w / cw).floor().max(4.0) as usize;
    push_text(overlay, x + pad, (y + pad).round(), chrome::ellipsize(caption, max_chars), pal.text_muted, bg);

    // Field + submit button.
    let submit_w = chrome::text_px(5, cw) + 20.0;
    let fy = (y + pad + ch + 6.0).round();
    let field = PaneRect::new(x + pad, fy, (inner_w - submit_w - 6.0).max(cw * 6.0), field_h);
    let field_bg = pal.pane_bg;
    chrome::rounded_outline(&mut overlay.rects, field, pal.border_focus, field_bg);
    let ty = (field.y + (field.height - ch) * 0.5).round();
    let visible = (((field.width - 16.0) / cw).floor().max(2.0) as usize).saturating_sub(1);
    let n = text.chars().count();
    let shown: String = text.chars().skip(n.saturating_sub(visible)).collect();
    let shown_len = shown.chars().count();
    if shown.is_empty() {
        push_text(overlay, field.x + 8.0, ty, chrome::ellipsize("Type a message", visible), pal.text_muted, field_bg);
    } else {
        push_text(overlay, field.x + 8.0, ty, shown, pal.text_primary, field_bg);
    }
    let caret_x = if shown_len == 0 { field.x + 7.0 } else { field.x + 8.0 + chrome::text_px(shown_len, cw) };
    chrome::fill(&mut overlay.rects, PaneRect::new(caret_x.round(), ty, 1.0, ch.round()), pal.accent);

    let submit = PaneRect::new(field.x + field.width + 6.0, fy, submit_w, field_h);
    let hovered = chrome::is_hover(hover, submit);
    let lbg = draw_button(&mut overlay.rects, submit, Btn::Primary, hovered, false, bg, pal);
    let fg = if st.glossy { st.primary_text } else { pal.text_primary };
    let lx = submit.x + (submit.width - chrome::text_px(verb.chars().count(), cw)) * 0.5;
    push_text(overlay, lx, ty, verb.to_string(), fg, lbg);
    zones.push((submit, StopqHit::Submit));

    let hint = format!("Enter to {}, Esc to cancel, Ctrl+Shift+X stops", verb.to_lowercase());
    let hy = (fy + field_h + 6.0).round();
    push_text(overlay, x + pad, hy, chrome::ellipsize(&hint, max_chars), pal.text_faint(), bg);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jcode_titles() {
        assert_eq!(parse_title("jcode/citadel Rat \u{00b7} work ~9s"), TitleState::Busy(Some("~9s")));
        assert_eq!(parse_title("jcode/citadel Rat \u{00b7} work"), TitleState::Busy(None));
        assert_eq!(parse_title("jcode/citadel Owl \u{00b7} last ~19s"), TitleState::Idle);
        assert_eq!(parse_title("jcode:c:citadel/rat"), TitleState::Unknown);
        assert_eq!(parse_title("notes \u{00b7} workspace"), TitleState::Unknown);
        assert_eq!(parse_title("lastly \u{00b7} lastly"), TitleState::Unknown);
        assert_eq!(parse_title(""), TitleState::Unknown);
    }

    #[test]
    fn busy_state_tracks_titles_and_resets_queue_on_idle() {
        let mut s = PaneStopq::default();
        assert!(!s.observe_title(None), "empty title is unchanged");
        assert!(s.observe_title(Some("jcode:c:citadel/rat")));
        assert!(!s.busy);
        s.note_sent();
        assert_eq!(s.queued, 0, "idle sends are not queued");

        assert!(s.observe_title(Some("jcode/citadel Rat \u{00b7} work ~1s")));
        assert!(s.busy);
        assert_eq!(s.elapsed, "~1s");
        assert!(!s.observe_title(Some("jcode/citadel Rat \u{00b7} work ~1s")), "same title is a no-op");
        s.note_sent();
        s.note_sent();
        assert_eq!(s.queued, 2);
        s.note_stop();
        assert!(s.stopping);

        // Unknown titles keep the last known state.
        assert!(s.observe_title(Some("something else")));
        assert!(s.busy && s.queued == 2);

        assert!(s.observe_title(Some("jcode/citadel Rat \u{00b7} last ~0s")));
        assert!(!s.busy && !s.stopping);
        assert_eq!(s.queued, 0);
        assert!(s.elapsed.is_empty());
    }

    #[test]
    fn stop_word_detection() {
        for s in ["stop", "Stop", "STOP", "  stop  ", "stop.", "Stop!", "\"stop\"", "stop?\n"] {
            assert!(is_stop_word(s), "{s:?}");
        }
        for s in ["", "stopped", "stop it", "don't stop", "st op", "please stop now", "s"] {
            assert!(!is_stop_word(s), "{s:?}");
        }
    }

    #[test]
    fn typed_stop_then_enter_is_detected() {
        let none = ModifiersState::empty();
        let ch = |c: &str| Key::Character(c.into());
        let enter = Key::Named(NamedKey::Enter);
        let mut s = PaneStopq::default();
        for c in ["S", "t", "o", "x"] {
            s.track_key(&ch(c), Some(c), none);
        }
        s.track_key(&Key::Named(NamedKey::Backspace), None, none);
        s.track_key(&ch("p"), Some("p"), none);
        assert!(s.track_key(&enter, None, none), "Stop<BS>p + Enter");
        // Plain prompts pass through.
        for c in ["g", "o"] {
            s.track_key(&ch(c), Some(c), none);
        }
        assert!(!s.track_key(&enter, None, none));
        // Cursor movement makes the prompt unknowable until the next Enter.
        s.track_key(&Key::Named(NamedKey::ArrowUp), None, none);
        for c in ["s", "t", "o", "p"] {
            s.track_key(&ch(c), Some(c), none);
        }
        assert!(!s.track_key(&enter, None, none));
        // Paste (Ctrl+V) poisons too.
        s.track_key(&ch("v"), Some("v"), ModifiersState::CONTROL);
        for c in ["s", "t", "o", "p"] {
            s.track_key(&ch(c), Some(c), none);
        }
        assert!(!s.track_key(&enter, None, none));
        for c in ["s", "t", "o", "p"] {
            s.track_key(&ch(c), Some(c), none);
        }
        assert!(!s.track_key(&enter, None, ModifiersState::SHIFT), "Shift+Enter is a newline");
    }

    #[test]
    fn turn_start_is_recorded_once_per_turn() {
        let mut s = PaneStopq::default();
        s.observe_title(Some("jcode/x Rat \u{00b7} work ~1s"));
        let first = s.turn_started;
        assert!(first.is_some());
        s.observe_title(Some("jcode/x Rat \u{00b7} work ~2s"));
        assert_eq!(s.turn_started, first);
    }

    #[test]
    fn backspace_bytes_match_key_encodings() {
        assert_eq!(backspace_bytes(TermMode::empty()), b"\x7f");
        assert!(backspace_bytes(TermMode::WIN32_INPUT).starts_with(b"\x1b[8;14;8;1"));
    }

    #[test]
    fn stop_marks_paused_until_the_next_turn() {
        let mut s = PaneStopq::default();
        s.observe_title(Some("jcode/x Rat \u{00b7} work ~3s"));
        assert!(s.is_jcode());
        s.note_stop();
        assert!(s.paused && s.stopping);
        // Ticking busy titles before the interrupt lands keep it paused.
        s.observe_title(Some("jcode/x Rat \u{00b7} work ~4s"));
        assert!(s.paused);
        s.observe_title(Some("jcode/x Rat \u{00b7} last ~4s"));
        assert!(s.paused && !s.stopping && !s.busy);
        // Resumed (by us or by typing in jcode): the new turn clears it.
        s.observe_title(Some("jcode/x Rat \u{00b7} work ~1s"));
        assert!(!s.paused);
        let mut idle = PaneStopq::default();
        idle.note_stop();
        assert!(!idle.paused, "stopping an idle pane is a no-op");
    }

    #[test]
    fn stop_sends_esc_encoded_for_the_keyboard_mode() {
        assert_eq!(stop_bytes(TermMode::empty()), b"\x1b");
        assert_eq!(stop_bytes(TermMode::DISAMBIGUATE_ESC_CODES), b"\x1b[27u");
        assert_eq!(stop_bytes(TermMode::REPORT_ALL_KEYS_AS_ESC), b"\x1b[27u");
        assert_eq!(stop_bytes(TermMode::WIN32_INPUT), b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_");
        assert_eq!(enter_bytes(TermMode::WIN32_INPUT), b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_");
    }

    #[test]
    fn message_is_bracketed_paste_plus_enter() {
        assert_eq!(message_bytes("hi there", TermMode::empty()), b"hi there\r".to_vec());
        assert_eq!(
            message_bytes("hi", TermMode::BRACKETED_PASTE | TermMode::DISAMBIGUATE_ESC_CODES),
            b"\x1b[200~hi\x1b[201~\r".to_vec()
        );
        assert_eq!(
            message_bytes("hi", TermMode::BRACKETED_PASTE | TermMode::REPORT_ALL_KEYS_AS_ESC),
            b"\x1b[200~hi\x1b[201~\x1b[13u".to_vec()
        );
        // Control characters can neither end the paste early nor inject keys.
        assert_eq!(
            message_bytes("a\x1b[201~\rb", TermMode::BRACKETED_PASTE),
            b"\x1b[200~a[201~b\x1b[201~\r".to_vec()
        );
    }

    #[test]
    fn shortcuts_need_exactly_ctrl_shift() {
        let cs = ModifiersState::CONTROL | ModifiersState::SHIFT;
        let x = Key::Character("X".into());
        let q = Key::Character("q".into());
        assert_eq!(shortcut(&x, cs), Some(Shortcut::Stop));
        assert_eq!(shortcut(&q, cs), Some(Shortcut::Queue));
        assert_eq!(shortcut(&x, ModifiersState::CONTROL), None);
        assert_eq!(shortcut(&x, cs | ModifiersState::ALT), None);
        assert_eq!(shortcut(&Key::Character("c".into()), cs), None);
    }

    #[test]
    fn footer_height_is_stable() {
        assert_eq!(footer_height(16.0), 22.0);
        assert_eq!(footer_height(10.0), 20.0);
    }
}
