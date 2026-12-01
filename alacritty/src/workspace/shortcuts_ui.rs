//! Keyboard Shortcuts view (a Settings view), shortcut capture with conflict swap and reset,
//! the cheat sheet popup, and dispatch of registry actions to workspace operations.

use std::rc::Rc;

use winit::event::{KeyEvent, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::WindowId;

use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::event::Event;
use crate::workspace::chrome::{ellipsize, fill, mix, rounded_outline, rounded_rect};
use crate::workspace::info_pane::InfoKind;
use crate::workspace::keybinds::{
    self, ACTIONS, Action, AssignOutcome, Category, Chord, JCODE_KEYS, JCODE_KEYS_HEAD, Keymap,
    Overrides, TERMINAL_BINDINGS,
};
use crate::workspace::layout::{FocusDirection, PaneRect, SplitAxis};
use crate::workspace::theme::{StudioPalette, StudioProfile};
use crate::workspace::{PaneKind, Workspace, WorkspaceInputResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// The chord already runs another action: pressing it again swaps.
    Conflict(Action),
    /// The chord is a built-in terminal binding: pressing it again takes it over.
    Reserved(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Capture {
    action: Action,
    pending: Option<(Chord, Pending)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Row(Action),
    Reset(Action),
    ResetAll,
    Confirm,
    Cancel,
    CheatPanel,
    CheatCustomize,
}

/// Key press classified for capture mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureKey {
    Cancel,
    Unbind,
    Confirm,
    Chord(Chord),
    Ignore,
}

/// Shortcuts view + cheat sheet state (one per window).
#[derive(Debug, Default)]
pub struct ShortcutsUi {
    selected: usize,
    scroll: usize,
    filter: String,
    capture: Option<Capture>,
    status: String,
    cheat_sheet: bool,
    view_rect: Option<PaneRect>,
    zones: Vec<(PaneRect, Hit)>,
    cheat_zones: Vec<(PaneRect, Hit)>,
}

impl ShortcutsUi {
    fn start_capture(&mut self, action: Action) {
        self.capture = Some(Capture { action, pending: None });
        self.status.clear();
    }

    fn move_sel(&mut self, delta: isize, len: usize) {
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
    }

    /// Feed one capture-mode key. Returns true when the overrides changed.
    fn capture_step(&mut self, ov: &mut Overrides, input: CaptureKey) -> bool {
        let Some(cap) = self.capture else { return false };
        match input {
            CaptureKey::Ignore => false,
            CaptureKey::Cancel => {
                self.capture = None;
                self.status = "Unchanged".into();
                false
            },
            CaptureKey::Unbind => {
                keybinds::unbind(ov, cap.action);
                self.capture = None;
                self.status = format!("\"{}\" has no shortcut now", cap.action.label());
                true
            },
            CaptureKey::Confirm => match cap.pending {
                Some((chord, _)) => self.apply(ov, cap.action, chord, true),
                None => false,
            },
            CaptureKey::Chord(chord) => {
                let again = cap.pending.is_some_and(|(c, _)| c == chord);
                self.apply(ov, cap.action, chord, again)
            },
        }
    }

    fn apply(&mut self, ov: &mut Overrides, action: Action, chord: Chord, confirm: bool) -> bool {
        let label = action.label();
        match keybinds::assign(ov, action, chord, confirm) {
            AssignOutcome::Assigned => {
                self.capture = None;
                self.status = format!("\"{label}\" is now {chord}");
                true
            },
            AssignOutcome::Swapped(other) => {
                self.capture = None;
                let theirs = Keymap::build(ov).chord_text(other);
                self.status = if theirs.is_empty() {
                    format!("\"{label}\" is now {chord}. \"{}\" has no shortcut now", other.label())
                } else {
                    format!("Swapped: \"{label}\" is now {chord}, \"{}\" is now {theirs}", other.label())
                };
                true
            },
            AssignOutcome::Conflict(other) => {
                self.capture = Some(Capture { action, pending: Some((chord, Pending::Conflict(other))) });
                false
            },
            AssignOutcome::Reserved(name) => {
                self.capture = Some(Capture { action, pending: Some((chord, Pending::Reserved(name))) });
                false
            },
            AssignOutcome::NotBindable => {
                self.capture = Some(Capture { action, pending: None });
                self.status = format!("{chord} would block typing. Add Ctrl, Alt or Win, or use F1 to F12");
                false
            },
        }
    }
}

fn capture_input(key: &Key, chord: Option<Chord>, mods: &ModifiersState) -> CaptureKey {
    if keybinds::is_modifier_key(key) {
        return CaptureKey::Ignore;
    }
    let plain = !(mods.control_key() || mods.alt_key() || mods.shift_key() || mods.super_key());
    match key {
        Key::Named(NamedKey::Escape) if plain => CaptureKey::Cancel,
        Key::Named(NamedKey::Backspace) if plain => CaptureKey::Unbind,
        Key::Named(NamedKey::Enter) if plain => CaptureKey::Confirm,
        _ => chord.map_or(CaptureKey::Ignore, CaptureKey::Chord),
    }
}

/// Actions shown in the view, grouped by category, filtered by label / id / chord text.
fn filter_items(km: &Keymap, filter: &str) -> Vec<Action> {
    let needle = filter.trim().to_lowercase();
    let mut out = Vec::with_capacity(ACTIONS.len());
    for cat in Category::ALL {
        for s in ACTIONS.iter().filter(|s| s.category == cat) {
            let hit = needle.is_empty()
                || s.label.to_lowercase().contains(&needle)
                || s.id.contains(&needle)
                || cat.label().to_lowercase().contains(&needle)
                || km.chord_text(s.action).to_lowercase().contains(&needle);
            if hit {
                out.push(s.action);
            }
        }
    }
    out
}

fn cap_w(s: &str, cw: f32) -> f32 {
    ((s.chars().count() + 2) as f32 * cw).round()
}

const CAP_GAP: f32 = 4.0;

fn chord_width(chord: &Chord, cw: f32) -> f32 {
    chord.parts().iter().map(|p| cap_w(p, cw) + CAP_GAP).sum()
}

struct CapStyle {
    border: Rgb,
    fill: Rgb,
    fg: Rgb,
}

/// Draw `chord` as key caps ([Ctrl] [Shift] [T]) from `x`; returns the end x.
#[allow(clippy::too_many_arguments)]
fn draw_caps(
    chord: &Chord,
    x: f32,
    y: f32,
    h: f32,
    cw: f32,
    ch: f32,
    st: &CapStyle,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
) -> f32 {
    let mut x = x.round();
    for part in chord.parts() {
        let w = cap_w(&part, cw);
        let r = PaneRect::new(x, y, w, h);
        rounded_outline(rects, r, st.border, st.fill);
        // Slightly heavier bottom edge so caps read as keys.
        fill(rects, PaneRect::new(x + 1.0, y + h - 2.0, w - 2.0, 1.0), st.border);
        text.push(OverlayTextLine {
            x: (x + cw).round(),
            y: (y + (h - ch) * 0.5).round(),
            text: part,
            fg: st.fg,
            bg: st.fill,
        });
        x += w + CAP_GAP;
    }
    x
}

fn push_text(text: &mut Vec<OverlayTextLine>, x: f32, y: f32, s: String, fg: Rgb, bg: Rgb) {
    if !s.is_empty() {
        text.push(OverlayTextLine { x: x.round(), y: y.round(), text: s, fg, bg });
    }
}

fn hit_at(zones: &[(PaneRect, Hit)], px: f32, py: f32) -> Option<Hit> {
    zones.iter().rev().find(|(r, _)| r.contains(px, py)).map(|&(_, h)| h)
}

impl Workspace {
    /// Registry action for a key press (user overrides applied). O(1) lookup; the keymap is
    /// rebuilt only when the overrides changed.
    pub fn keybind_action(&mut self, key: &KeyEvent, mods: &ModifiersState) -> Option<Action> {
        let chord = Chord::from_event(key, mods)?;
        self.keymap.ensure(&self.profile.keybinds);
        self.keymap.lookup(&chord)
    }

    /// Registry action for a logical key (tests / callers without a `KeyEvent`).
    pub fn keybind_action_for_key(&mut self, key: &Key, mods: &ModifiersState) -> Option<Action> {
        let chord = Chord::from_key(key, mods)?;
        self.keymap.ensure(&self.profile.keybinds);
        self.keymap.lookup(&chord)
    }

    fn shortcuts_view_focused(&self) -> bool {
        matches!(self.active_pane().map(|p| &p.kind), Some(PaneKind::Info(i)) if i.kind == InfoKind::Shortcuts)
    }

    fn open_shortcuts_view(&mut self) {
        let snap = self.info_snapshot();
        self.open_or_focus_info_tab(InfoKind::Shortcuts, &snap);
    }

    /// Persist only the shortcut overrides, so unsaved studio tweaks are not written implicitly.
    fn save_keybinds(&mut self) {
        let mut on_disk = StudioProfile::load_or_default();
        on_disk.keybinds = self.profile.keybinds.clone();
        if let Err(err) = on_disk.save() {
            log::warn!("failed to save keyboard shortcuts: {err}");
            self.shortcuts.status = format!("Could not save shortcuts: {err}");
        }
    }

    fn shortcut_items(&mut self) -> Vec<Action> {
        self.keymap.ensure(&self.profile.keybinds);
        filter_items(&self.keymap, &self.shortcuts.filter)
    }

    /// Modal keys (cheat sheet open, shortcut capture). Runs before every other key hook so
    /// the captured chord never triggers its current action.
    pub(super) fn shortcuts_modal_key(
        &mut self,
        key: &KeyEvent,
        mods: &ModifiersState,
    ) -> Option<WorkspaceInputResult> {
        if self.shortcuts.cheat_sheet {
            if keybinds::is_modifier_key(&key.logical_key) {
                return Some(WorkspaceInputResult::Consumed);
            }
            self.shortcuts.cheat_sheet = false;
            return Some(WorkspaceInputResult::Consumed);
        }
        self.shortcuts.capture?;
        if !self.shortcuts_view_focused() {
            self.shortcuts.capture = None;
            return None;
        }
        let input = capture_input(&key.logical_key, Chord::from_event(key, mods), mods);
        if self.shortcuts.capture_step(&mut self.profile.keybinds, input) {
            self.save_keybinds();
        }
        Some(WorkspaceInputResult::Consumed)
    }

    /// Browse keys of the Shortcuts view (and "?" cheat sheet in any info view).
    pub(super) fn shortcuts_view_key(
        &mut self,
        key: &KeyEvent,
        mods: &ModifiersState,
    ) -> Option<WorkspaceInputResult> {
        if !matches!(self.active_pane().map(|p| &p.kind), Some(PaneKind::Info(_))) {
            return None;
        }
        let plain_text = !mods.control_key() && !mods.alt_key() && !mods.super_key();
        if plain_text && matches!(&key.logical_key, Key::Character(c) if c == "?") {
            self.shortcuts.cheat_sheet = true;
            return Some(WorkspaceInputResult::Consumed);
        }
        if !self.shortcuts_view_focused() {
            return None;
        }
        let items = self.shortcut_items();
        let n = items.len();
        let selected = items.get(self.shortcuts.selected.min(n.saturating_sub(1))).copied();
        let ui = &mut self.shortcuts;
        match &key.logical_key {
            Key::Named(NamedKey::ArrowUp) => ui.move_sel(-1, n),
            Key::Named(NamedKey::ArrowDown) => ui.move_sel(1, n),
            Key::Named(NamedKey::PageUp) => ui.move_sel(-10, n),
            Key::Named(NamedKey::PageDown) => ui.move_sel(10, n),
            Key::Named(NamedKey::Home) => ui.selected = 0,
            Key::Named(NamedKey::End) => ui.selected = n.saturating_sub(1),
            Key::Named(NamedKey::Enter) => {
                if let Some(a) = selected {
                    ui.start_capture(a);
                }
            },
            Key::Named(NamedKey::Delete) => {
                if let Some(a) = selected.filter(|a| keybinds::is_customized(&self.profile.keybinds, *a)) {
                    keybinds::reset(&mut self.profile.keybinds, a);
                    ui.status = format!("\"{}\" restored to {}", a.label(), Keymap::build(&self.profile.keybinds).chord_text(a));
                    self.save_keybinds();
                }
            },
            Key::Named(NamedKey::Backspace) => {
                if mods.control_key() {
                    ui.filter.clear();
                } else {
                    ui.filter.pop();
                }
                ui.selected = 0;
            },
            Key::Named(NamedKey::Escape) => {
                ui.filter.clear();
                ui.selected = 0;
            },
            _ if plain_text => {
                if let Some(t) = key.text.as_ref() {
                    let add: String = t.chars().filter(|c| !c.is_control()).collect();
                    if !add.is_empty() && ui.filter.chars().count() < 40 {
                        ui.filter.push_str(&add);
                        ui.selected = 0;
                    }
                }
            },
            _ => {},
        }
        Some(WorkspaceInputResult::Consumed)
    }

    /// Left press anywhere: the cheat sheet is modal; a press outside the Shortcuts view ends
    /// capture. Returns true when consumed.
    pub(super) fn shortcuts_press(&mut self, px: f32, py: f32) -> bool {
        if self.shortcuts.cheat_sheet {
            match hit_at(&self.shortcuts.cheat_zones, px, py) {
                Some(Hit::CheatCustomize) => {
                    self.shortcuts.cheat_sheet = false;
                    self.open_shortcuts_view();
                },
                Some(Hit::CheatPanel) => {},
                _ => self.shortcuts.cheat_sheet = false,
            }
            return true;
        }
        if self.shortcuts.capture.is_some() && !self.shortcuts.view_rect.is_some_and(|r| r.contains(px, py)) {
            self.shortcuts.capture = None;
        }
        false
    }

    /// Click inside the Shortcuts view.
    pub(super) fn shortcuts_click(&mut self, px: f32, py: f32) {
        let Some(hit) = hit_at(&self.shortcuts.zones, px, py) else {
            self.shortcuts.capture = None;
            return;
        };
        match hit {
            Hit::Row(a) => {
                let items = self.shortcut_items();
                if let Some(i) = items.iter().position(|x| *x == a) {
                    self.shortcuts.selected = i;
                }
                if self.shortcuts.capture.is_none_or(|c| c.action != a) {
                    self.shortcuts.start_capture(a);
                }
            },
            Hit::Reset(a) => {
                keybinds::reset(&mut self.profile.keybinds, a);
                self.shortcuts.capture = None;
                self.shortcuts.status =
                    format!("\"{}\" restored to {}", a.label(), Keymap::build(&self.profile.keybinds).chord_text(a));
                self.save_keybinds();
            },
            Hit::ResetAll => {
                self.profile.keybinds.clear();
                self.shortcuts.capture = None;
                self.shortcuts.status = "All shortcuts restored to their defaults".into();
                self.save_keybinds();
            },
            Hit::Confirm => {
                if self.shortcuts.capture_step(&mut self.profile.keybinds, CaptureKey::Confirm) {
                    self.save_keybinds();
                }
            },
            Hit::Cancel => {
                self.shortcuts.capture_step(&mut self.profile.keybinds, CaptureKey::Cancel);
            },
            Hit::CheatPanel | Hit::CheatCustomize => {},
        }
    }

    /// Wheel over the Shortcuts view / cheat sheet. Returns true when consumed.
    pub(super) fn shortcuts_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        if self.shortcuts.cheat_sheet {
            return true;
        }
        if !self.shortcuts_view_focused() {
            return false;
        }
        let y = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
        };
        let n = self.shortcut_items().len();
        if y > 0.0 {
            self.shortcuts.move_sel(-3, n);
        } else if y < 0.0 {
            self.shortcuts.move_sel(3, n);
        }
        true
    }

    /// Run a registry action. `None` lets the key continue (stop/queue are owned by the
    /// stop-queue hook, and the cheat sheet has nowhere to draw in stock mode).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_keybind_action(
        &mut self,
        action: Action,
        window_size: &SizeInfo,
        config: &Rc<UiConfig>,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> Option<WorkspaceInputResult> {
        use WorkspaceInputResult as R;
        let split = |ws: &mut Self, axis| {
            if let Ok(pane) = ws.spawn_default_pane(config, *window_size, window_id, proxy) {
                ws.split_active_pane(pane, axis, true);
            }
        };
        match action {
            Action::NewTab => {
                if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                    self.add_tab(pane);
                }
            },
            Action::ClosePane => {
                if self.close_active_pane() {
                    return Some(R::CloseWindow);
                }
            },
            Action::NextTab => self.cycle_tab(1),
            Action::PrevTab => self.cycle_tab(-1),
            Action::MoveTabLeft => self.move_active_tab(-1),
            Action::MoveTabRight => self.move_active_tab(1),
            Action::CycleTabSort => self.cycle_tab_sort(),
            Action::TabToNewWindow | Action::TabToOtherWindow => {
                let tab_id = self.active_tab().id;
                let target = if action == Action::TabToNewWindow {
                    crate::workspace::tab_drag::TabMoveTarget::NewWindow
                } else {
                    crate::workspace::tab_drag::TabMoveTarget::OtherWindow
                };
                return Some(R::MoveTab { tab_id, target, grab: (40.0, 12.0) });
            },
            Action::MergeAllWindows => return Some(R::MergeAllWindows),
            Action::SplitRight => split(self, SplitAxis::Horizontal),
            Action::SplitDown => split(self, SplitAxis::Vertical),
            Action::FocusLeft | Action::FocusRight => {
                let left = action == Action::FocusLeft;
                if self.active_tab().root.leaf_count() > 1 {
                    let dir = if left { FocusDirection::Left } else { FocusDirection::Right };
                    self.focus_direction(dir, window_size);
                } else {
                    self.cycle_tab(if left { -1 } else { 1 });
                }
            },
            Action::FocusUp => self.focus_direction(FocusDirection::Up, window_size),
            Action::FocusDown => self.focus_direction(FocusDirection::Down, window_size),
            Action::SwapLeft => self.swap_with_direction(FocusDirection::Left, window_size),
            Action::SwapRight => self.swap_with_direction(FocusDirection::Right, window_size),
            Action::SwapUp => self.swap_with_direction(FocusDirection::Up, window_size),
            Action::SwapDown => self.swap_with_direction(FocusDirection::Down, window_size),
            Action::DetachPane => {
                if let Some(payload) = self.detach_active() {
                    return Some(R::Detach(payload));
                }
            },
            Action::AttachToWindow => return Some(R::AttachWindow),
            Action::ToggleSidebar => self.profile.show_sidebar = !self.profile.show_sidebar,
            Action::OpenSessions => {
                let snap = self.info_snapshot();
                self.open_or_focus_info_tab(InfoKind::Sessions, &snap);
            },
            Action::OpenSettings => {
                let snap = self.info_snapshot();
                self.open_or_focus_info_tab(InfoKind::Customize, &snap);
            },
            Action::OpenShortcuts => self.open_shortcuts_view(),
            Action::OpenTokens => self.open_ext_view(InfoKind::Tokens),
            Action::OpenSkills => self.open_ext_view(InfoKind::Skills),
            Action::OpenPlugins => self.open_ext_view(InfoKind::Plugins),
            Action::CompactThread => {
                self.ext_compact_focused();
            },
            Action::CopyImage => self.copy_image_action(window_size, window_id, proxy),
            Action::CopyLastCodeBlock => self.copy_last_code_block_action(window_id, proxy),
            Action::CopyCodeBlockAtMouse => {
                self.copy_code_block_at_mouse_action(window_size, window_id, proxy)
            },
            Action::OpenImage => self.open_image_action(window_size, window_id, proxy),
            Action::CodeBlockPicker => {
                // Swallow the release of the chord's final key (kitty / win32-input).
                let text = self.keymap.chord_text(Action::CodeBlockPicker);
                let last = text.split(" / ").next().and_then(|c| c.rsplit('+').next());
                let opener = last.filter(|k| k.chars().count() == 1).map(str::to_string);
                self.code_picker_action(opener, window_id, proxy);
            },
            Action::JumpToFinished => {
                if !self.jump_to_finished() {
                    let msg = "No finished jcode turns waiting".to_string();
                    let ev = crate::event::EventType::WorkspaceToast(Some(msg));
                    let _ = proxy.send_event(Event::new(ev, window_id));
                }
            },
            Action::ToggleAgentNotify => {
                let msg = self.toggle_agent_notify().to_string();
                let ev = crate::event::EventType::WorkspaceToast(Some(msg));
                let _ = proxy.send_event(Event::new(ev, window_id));
            },
            Action::ToggleHarness => {
                let msg = self.toggle_harness_focused();
                let ev = crate::event::EventType::WorkspaceToast(Some(msg));
                let _ = proxy.send_event(Event::new(ev, window_id));
            },
            Action::Dictate => {
                // The floating dictation pill shows state; toast only refusals and failures.
                let msg = self.toggle_dictation();
                if !self.dictation.is_active() {
                    let ev = crate::event::EventType::WorkspaceToast(Some(msg));
                    let _ = proxy.send_event(Event::new(ev, window_id));
                }
            },
            Action::CheatSheet => {
                if self.is_stock_single_terminal() {
                    return None;
                }
                self.shortcuts.cheat_sheet = true;
            },
            Action::ZoomIn => {
                self.zoom(1);
            },
            Action::ZoomOut => {
                self.zoom(-1);
            },
            Action::ZoomReset => {
                self.zoom(0);
            },
            Action::UiScale => {
                self.apply_studio_action("custom:ui_scale");
            },
            Action::CycleTheme => {
                self.apply_studio_action("custom:theme");
            },
            Action::ToggleWheelMode => self.alt_scroll_locked = !self.alt_scroll_locked,
            Action::ModelPicker => self.toggle_model_picker(),
            Action::EffortPicker => self.toggle_effort_picker(),
            Action::StopResponse | Action::QueueMessage => return None,
        }
        Some(R::Consumed)
    }

    /// Draw the Shortcuts view into `r` (or just reset hit zones when it is not shown).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_shortcuts_view(
        &mut self,
        view: Option<(PaneRect, bool)>,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        self.shortcuts.zones.clear();
        self.shortcuts.view_rect = view.map(|v| v.0);
        let Some((r, focused)) = view else { return };
        self.keymap.ensure(&self.profile.keybinds);
        let km = &self.keymap;
        let ov = &self.profile.keybinds;
        let ui = &mut self.shortcuts;
        let rects = &mut overlay.rects;
        let text = &mut overlay.text;

        fill(rects, r, pal.pane_bg);
        let row_h = (ch + 8.0).round();
        let pad = cw.round();
        if r.width < cw * 24.0 || r.height < row_h * 4.0 {
            return;
        }
        let bg = pal.pane_bg;
        let ty = |y: f32| (y + (row_h - ch) * 0.5).round();
        let cap_h = (ch + 4.0).min(row_h - 2.0).round();
        let cap_y = |y: f32| (y + (row_h - cap_h) * 0.5).round();
        let max_cells = |w: f32| (w / cw.max(1.0)).floor().max(0.0) as usize;

        // Row 0: title + hint.
        let mut y = r.y;
        let title = " Keyboard Shortcuts";
        push_text(text, r.x, ty(y), title.into(), if focused { pal.text_primary } else { pal.text_muted }, bg);
        let hint = "Click a row or press Enter to change  \u{00b7}  Del resets  \u{00b7}  ? cheat sheet";
        let hint_x = r.x + ((title.len() + 3) as f32 * cw).round();
        push_text(text, hint_x, ty(y), ellipsize(hint, max_cells(r.x + r.width - hint_x)), pal.text_faint(), bg);
        y += row_h;

        // Row 1: filter box + Reset all.
        let reset_all = "Reset all";
        let rw = cap_w(reset_all, cw);
        let rx = (r.x + r.width - pad - rw).round();
        let box_w = (rx - cw - (r.x + pad)).min(cw * 48.0).max(cw * 8.0);
        let box_r = PaneRect::new(r.x + pad, cap_y(y), box_w, cap_h);
        let has_filter = !ui.filter.is_empty();
        rounded_outline(rects, box_r, if has_filter { pal.accent } else { pal.border }, pal.pill_bg);
        let (ftxt, ffg) = if has_filter {
            (format!("{}_", ui.filter), pal.text_primary)
        } else {
            ("Type to filter shortcuts".to_string(), pal.text_faint())
        };
        push_text(text, box_r.x + cw, ty(y), ellipsize(&ftxt, max_cells(box_w - 2.0 * cw)), ffg, pal.pill_bg);
        let any_custom = !ov.is_empty();
        let btn = PaneRect::new(rx, cap_y(y), rw, cap_h);
        rounded_outline(rects, btn, pal.border, pal.pill_bg);
        push_text(text, rx + cw, ty(y), reset_all.into(), if any_custom { pal.text_primary } else { pal.text_faint() }, pal.pill_bg);
        if any_custom {
            ui.zones.push((btn, Hit::ResetAll));
        }
        y += row_h;

        // Row 2: banner (capture prompt, conflict warning, or status).
        let banner_r = PaneRect::new(r.x + pad * 0.5, y + 1.0, r.width - pad, row_h - 2.0);
        let (msg, color, buttons): (String, Rgb, &[(&str, Hit)]) = match ui.capture {
            Some(Capture { action, pending: None }) => (
                format!("Press the new shortcut for \"{}\"  \u{00b7}  Esc cancels  \u{00b7}  Backspace unbinds", action.label()),
                pal.accent,
                &[("Cancel", Hit::Cancel)],
            ),
            Some(Capture { pending: Some((chord, Pending::Conflict(other))), .. }) => (
                format!("{chord} already runs \"{}\". Press it again to swap", other.label()),
                pal.warning,
                &[("Swap", Hit::Confirm), ("Cancel", Hit::Cancel)],
            ),
            Some(Capture { pending: Some((chord, Pending::Reserved(name))), .. }) => (
                format!("{chord} is the terminal's {name} key. Press it again to use it anyway"),
                pal.warning,
                &[("Use anyway", Hit::Confirm), ("Cancel", Hit::Cancel)],
            ),
            None if !ui.status.is_empty() => (ui.status.clone(), pal.text_muted, &[]),
            None => (
                format!("{} shortcuts  \u{00b7}  {} customized  \u{00b7}  saved to studio.toml", ACTIONS.len(), ov.len()),
                pal.text_faint(),
                &[],
            ),
        };
        let banner_bg = if ui.capture.is_some() { mix(bg, color, 0.14) } else { bg };
        if ui.capture.is_some() {
            rounded_rect(rects, banner_r, banner_bg);
        }
        let mut bx = banner_r.x + banner_r.width - cw * 0.5;
        for &(label, hit) in buttons.iter().rev() {
            let w = cap_w(label, cw);
            bx -= w;
            let b = PaneRect::new(bx.round(), cap_y(y), w, cap_h);
            let strong = hit == Hit::Confirm;
            rounded_outline(rects, b, color, if strong { mix(bg, color, 0.3) } else { pal.pill_bg });
            push_text(text, b.x + cw, ty(y), label.into(), pal.text_primary, if strong { mix(bg, color, 0.3) } else { pal.pill_bg });
            ui.zones.push((b, hit));
            bx -= CAP_GAP * 2.0;
        }
        let msg_x = banner_r.x + cw;
        push_text(text, msg_x, ty(y), ellipsize(&msg, max_cells(bx - msg_x - cw)), color, banner_bg);
        y += row_h;
        fill(rects, PaneRect::new(r.x, y - 1.0, r.width, 1.0), pal.border);

        // List.
        let items = filter_items(km, &ui.filter);
        if items.is_empty() {
            push_text(text, r.x + pad, ty(y), format!("No shortcuts match \"{}\"", ui.filter), pal.text_faint(), bg);
            return;
        }
        ui.selected = ui.selected.min(items.len() - 1);
        enum Line {
            Header(Category),
            Item(usize),
        }
        let mut lines = Vec::with_capacity(items.len() + Category::ALL.len());
        let mut last = None;
        for (i, a) in items.iter().enumerate() {
            let cat = a.spec().category;
            if last != Some(cat) {
                lines.push(Line::Header(cat));
                last = Some(cat);
            }
            lines.push(Line::Item(i));
        }
        let visible = ((r.y + r.height - y) / row_h).floor().max(0.0) as usize;
        if visible == 0 {
            return;
        }
        let sel_line = lines.iter().position(|l| matches!(l, Line::Item(i) if *i == ui.selected)).unwrap_or(0);
        let top = if sel_line > 0 && matches!(lines[sel_line - 1], Line::Header(_)) { sel_line - 1 } else { sel_line };
        if top < ui.scroll {
            ui.scroll = top;
        } else if sel_line >= ui.scroll + visible {
            ui.scroll = sel_line + 1 - visible;
        }
        ui.scroll = ui.scroll.min(lines.len().saturating_sub(visible));

        let label_x = r.x + pad + cw * 2.0;
        let caps_x = (label_x + (cw * 36.0).min(r.width * 0.48)).round();
        let reset_w = cap_w("Reset", cw);
        let reset_x = (r.x + r.width - pad - reset_w).round();
        let dim = pal.text_primary * 0.85 + pal.pane_bg * 0.15;
        for (vi, line) in lines.iter().skip(ui.scroll).take(visible).enumerate() {
            let ly = y + vi as f32 * row_h;
            match *line {
                Line::Header(cat) => {
                    push_text(text, r.x + pad, ty(ly) + 2.0, cat.label().to_uppercase(), pal.accent, bg);
                },
                Line::Item(i) => {
                    let a = items[i];
                    let is_sel = i == ui.selected;
                    let row_r = PaneRect::new(r.x + pad * 0.5, ly, r.width - pad, row_h - 1.0);
                    let row_bg = if is_sel { pal.pill_active_bg } else { bg };
                    if is_sel {
                        rounded_rect(rects, row_r, row_bg);
                        fill(rects, PaneRect::new(row_r.x, ly + 3.0, 2.0, (row_h - 7.0).max(1.0)), pal.accent);
                    }
                    ui.zones.push((row_r, Hit::Row(a)));
                    let custom = keybinds::is_customized(ov, a);
                    if custom {
                        push_text(text, r.x + pad + cw * 0.5, ty(ly), "\u{2022}".into(), pal.accent, row_bg);
                    }
                    let label = ellipsize(a.label(), max_cells(caps_x - label_x - cw));
                    push_text(text, label_x, ty(ly), label, if is_sel { pal.text_primary } else { dim }, row_bg);

                    let caps_max = if custom { reset_x - cw } else { r.x + r.width - pad };
                    let cy = cap_y(ly);
                    let cap_style = CapStyle { border: pal.border, fill: pal.pill_bg, fg: pal.text_primary };
                    match ui.capture.filter(|c| c.action == a) {
                        Some(Capture { pending: None, .. }) => {
                            let s = "Press new shortcut...";
                            let w = cap_w(s, cw).min(caps_max - caps_x);
                            let fill_c = mix(row_bg, pal.accent, 0.12);
                            rounded_outline(rects, PaneRect::new(caps_x, cy, w, cap_h), pal.accent, fill_c);
                            push_text(text, caps_x + cw, ty(ly), ellipsize(s, max_cells(w - 2.0 * cw)), pal.accent, fill_c);
                        },
                        Some(Capture { pending: Some((chord, _)), .. }) => {
                            let st = CapStyle { border: pal.warning, fill: mix(row_bg, pal.warning, 0.15), fg: pal.text_primary };
                            if caps_x + chord_width(&chord, cw) <= caps_max {
                                draw_caps(&chord, caps_x, cy, cap_h, cw, ch, &st, rects, text);
                            }
                        },
                        None => {
                            let chords = km.chords(a);
                            if chords.is_empty() {
                                push_text(text, caps_x, ty(ly), "Not bound".into(), pal.text_faint(), row_bg);
                            }
                            let mut x = caps_x;
                            for (k, chord) in chords.iter().enumerate() {
                                let sep = if k > 0 { 4.0 * cw } else { 0.0 };
                                if x + sep + chord_width(chord, cw) > caps_max {
                                    break;
                                }
                                if k > 0 {
                                    push_text(text, x + cw * 0.5, ty(ly), "or".into(), pal.text_faint(), row_bg);
                                    x += sep;
                                }
                                x = draw_caps(chord, x, cy, cap_h, cw, ch, &cap_style, rects, text);
                            }
                        },
                    }
                    if custom {
                        let b = PaneRect::new(reset_x, cy, reset_w, cap_h);
                        rounded_outline(rects, b, pal.border, pal.pill_bg);
                        push_text(text, reset_x + cw, ty(ly), "Reset".into(), pal.text_muted, pal.pill_bg);
                        ui.zones.push((b, Hit::Reset(a)));
                    }
                },
            }
        }
    }

    /// Cheat sheet popup listing every shortcut, drawn above all other chrome.
    pub(super) fn build_cheat_sheet(
        &mut self,
        win_w: f32,
        win_h: f32,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        self.shortcuts.cheat_zones.clear();
        if !self.shortcuts.cheat_sheet || cw <= 0.0 || ch <= 0.0 {
            return;
        }
        self.keymap.ensure(&self.profile.keybinds);
        let km = &self.keymap;

        enum CL {
            Head(&'static str),
            Row(&'static str, String),
            Gap,
        }
        let section = |out: &mut Vec<CL>, cat: Category| {
            if !out.is_empty() {
                out.push(CL::Gap);
            }
            out.push(CL::Head(cat.label()));
            for s in ACTIONS.iter().filter(|s| s.category == cat) {
                let keys = km.chord_text(s.action);
                out.push(CL::Row(s.label, if keys.is_empty() { "Not bound".into() } else { keys }));
            }
        };
        let mut left = Vec::new();
        section(&mut left, Category::Tabs);
        section(&mut left, Category::Panes);
        let mut right = Vec::new();
        section(&mut right, Category::View);
        section(&mut right, Category::Agent);
        right.push(CL::Gap);
        right.push(CL::Head("Terminal"));
        for (label, keys) in TERMINAL_BINDINGS {
            right.push(CL::Row(label, (*keys).to_string()));
        }
        right.push(CL::Gap);
        right.push(CL::Head(JCODE_KEYS_HEAD));
        for (label, keys) in JCODE_KEYS {
            right.push(CL::Row(label, (*keys).to_string()));
        }

        let col_cells = 52usize;
        let line_h = (ch + 3.0).round();
        let two = win_w >= ((2 * col_cells + 8) as f32 * cw);
        let cols: Vec<Vec<CL>> = if two {
            vec![left, right]
        } else {
            left.push(CL::Gap);
            left.extend(right);
            vec![left]
        };
        let rows_n = cols.iter().map(Vec::len).max().unwrap_or(0);
        let panel_w = ((cols.len() * col_cells + (cols.len() + 1) * 2) as f32 * cw).min(win_w - 16.0).round();
        let panel_h = ((rows_n + 5) as f32 * line_h).min(win_h - 16.0).round();
        if panel_w < cw * 20.0 || panel_h < line_h * 6.0 {
            return;
        }
        let x0 = ((win_w - panel_w) * 0.5).round();
        let y0 = ((win_h - panel_h) * 0.5).round().max(8.0);
        let panel = PaneRect::new(x0, y0, panel_w, panel_h);

        // Hide chrome text under the panel (text draws after all rects).
        overlay.text.retain(|t| {
            let w = t.text.chars().count() as f32 * cw;
            t.y + ch <= panel.y || t.y >= panel.y + panel.height || t.x + w <= panel.x || t.x >= panel.x + panel.width
        });
        let rects = &mut overlay.rects;
        let text = &mut overlay.text;
        rects.push(OverlayRect {
            x: x0 + 3.0,
            y: y0 + 5.0,
            width: panel_w,
            height: panel_h,
            color: Rgb::new(0, 0, 0),
            alpha: 0.35,
        });
        let bg = pal.pane_bg;
        rounded_outline(rects, panel, pal.border_focus, bg);
        self.shortcuts.cheat_zones.push((panel, Hit::CheatPanel));

        let title_y = y0 + (line_h * 0.6).round();
        push_text(text, x0 + 2.0 * cw, title_y, "Keyboard Shortcuts".into(), pal.text_primary, bg);
        let close = "Esc to close";
        push_text(text, x0 + panel_w - (close.len() + 2) as f32 * cw, title_y, close.into(), pal.text_faint(), bg);
        fill(rects, PaneRect::new(x0 + cw, title_y + line_h + 2.0, panel_w - 2.0 * cw, 1.0), pal.border);

        let body_y = title_y + line_h * 1.6;
        let footer_y = y0 + panel_h - line_h * 1.4;
        let col_w = ((panel_w - 2.0 * cw) / cols.len() as f32 - 2.0 * cw).max(cw * 10.0);
        for (ci, col) in cols.iter().enumerate() {
            let cx = x0 + 2.0 * cw + ci as f32 * (col_w + 2.0 * cw);
            let mut cy = body_y;
            for line in col {
                if cy + line_h > footer_y {
                    break;
                }
                match line {
                    CL::Head(h) => push_text(text, cx, cy, (*h).to_string(), pal.accent, bg),
                    CL::Row(label, keys) => {
                        let kcells = keys.chars().count();
                        let total = (col_w / cw).floor() as usize;
                        let keys_s = ellipsize(keys, total.saturating_sub(8).max(4));
                        let kx = cx + col_w - keys_s.chars().count() as f32 * cw;
                        let room = total.saturating_sub(kcells.min(total) + 2);
                        push_text(text, cx + cw, cy, ellipsize(label, room), pal.text_muted, bg);
                        push_text(text, kx, cy, keys_s, pal.text_primary, bg);
                    },
                    CL::Gap => {},
                }
                cy += line_h;
            }
        }
        let link = "Change shortcuts in Settings > Keyboard Shortcuts";
        let link = ellipsize(link, ((panel_w - 4.0 * cw) / cw).floor().max(4.0) as usize);
        let lw = link.chars().count() as f32 * cw;
        let lr = PaneRect::new(x0 + 2.0 * cw, footer_y, lw, ch);
        push_text(text, lr.x, lr.y, link, pal.accent, bg);
        fill(rects, PaneRect::new(lr.x, lr.y + ch, lw, 1.0), pal.accent);
        self.shortcuts.cheat_zones.push((lr, Hit::CheatCustomize));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> Chord {
        Chord::parse(s).unwrap()
    }

    #[test]
    fn capture_assigns_and_ends() {
        let mut ui = ShortcutsUi::default();
        let mut ov = Overrides::new();
        ui.start_capture(Action::NewTab);
        assert!(ui.capture_step(&mut ov, CaptureKey::Chord(c("Ctrl+T"))));
        assert!(ui.capture.is_none());
        assert_eq!(Keymap::build(&ov).lookup(&c("Ctrl+T")), Some(Action::NewTab));
    }

    #[test]
    fn capture_conflict_needs_second_press_to_swap() {
        let mut ui = ShortcutsUi::default();
        let mut ov = Overrides::new();
        ui.start_capture(Action::NewTab);
        assert!(!ui.capture_step(&mut ov, CaptureKey::Chord(c("Ctrl+Shift+W"))));
        assert!(ov.is_empty());
        assert!(matches!(
            ui.capture,
            Some(Capture { pending: Some((_, Pending::Conflict(Action::ClosePane))), .. })
        ));
        // A different chord re-evaluates instead of swapping.
        assert!(!ui.capture_step(&mut ov, CaptureKey::Chord(c("Ctrl+Shift+D"))));
        assert!(ov.is_empty());
        // Same chord twice swaps.
        assert!(ui.capture_step(&mut ov, CaptureKey::Chord(c("Ctrl+Shift+D"))));
        let km = Keymap::build(&ov);
        assert_eq!(km.lookup(&c("Ctrl+Shift+D")), Some(Action::NewTab));
        assert_eq!(km.lookup(&c("Ctrl+Shift+T")), Some(Action::DetachPane));
        assert!(ui.status.starts_with("Swapped"));
    }

    #[test]
    fn capture_confirm_cancel_unbind() {
        let mut ui = ShortcutsUi::default();
        let mut ov = Overrides::new();
        ui.start_capture(Action::NewTab);
        ui.capture_step(&mut ov, CaptureKey::Chord(c("Ctrl+Shift+W")));
        assert!(ui.capture_step(&mut ov, CaptureKey::Confirm), "Enter / Swap button confirms");
        assert_eq!(Keymap::build(&ov).lookup(&c("Ctrl+Shift+W")), Some(Action::NewTab));

        ui.start_capture(Action::ToggleSidebar);
        assert!(!ui.capture_step(&mut ov, CaptureKey::Cancel));
        assert!(ui.capture.is_none());
        ui.start_capture(Action::ToggleSidebar);
        assert!(ui.capture_step(&mut ov, CaptureKey::Unbind));
        assert!(Keymap::build(&ov).chords(Action::ToggleSidebar).is_empty());

        // Plain letters keep capturing with a hint.
        ui.start_capture(Action::ToggleSidebar);
        assert!(!ui.capture_step(&mut ov, CaptureKey::Chord(c("B"))));
        assert!(ui.capture.is_some());
        assert!(ui.status.contains("would block typing"));
    }

    #[test]
    fn capture_input_maps_keys() {
        let none = ModifiersState::empty();
        let esc = Key::Named(NamedKey::Escape);
        assert_eq!(capture_input(&esc, None, &none), CaptureKey::Cancel);
        let bs = Key::Named(NamedKey::Backspace);
        assert_eq!(capture_input(&bs, None, &none), CaptureKey::Unbind);
        let shift = Key::Named(NamedKey::Shift);
        assert_eq!(capture_input(&shift, None, &ModifiersState::SHIFT), CaptureKey::Ignore);
        // Ctrl+Esc is a chord, not cancel.
        let chord = c("Ctrl+Esc");
        assert_eq!(capture_input(&esc, Some(chord), &ModifiersState::CONTROL), CaptureKey::Chord(chord));
    }

    #[test]
    fn filter_matches_label_and_chord() {
        let km = Keymap::build(&Overrides::new());
        assert_eq!(filter_items(&km, "").len(), ACTIONS.len());
        let split = filter_items(&km, "split");
        assert!(split.contains(&Action::SplitRight) && split.contains(&Action::SplitDown));
        assert!(filter_items(&km, "ctrl+shift+t").contains(&Action::NewTab));
        assert!(filter_items(&km, "zzzz").is_empty());
        // Grouped by category order.
        let all = filter_items(&km, "");
        let cats: Vec<Category> = all.iter().map(|a| a.spec().category).collect();
        let mut sorted = cats.clone();
        sorted.sort();
        assert_eq!(cats, sorted);
    }
}
