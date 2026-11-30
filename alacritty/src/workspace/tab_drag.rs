//! Browser-style tab dragging for the top tab strip.
//!
//! * Press + drag horizontally inside the strip: live reorder.
//! * Drag a tab out of the strip (more than [`TEAR_OFF_PX`]): on release it moves to another
//!   jcode+ window's tab strip under the cursor, or tears off into a new OS window.
//! * With a single tab, dragging the breadcrumb moves the whole window; dropping it on another
//!   window's strip merges it there (the emptied window closes).
//! * Right click on a tab opens a small menu (new window / merge / merge all / close).
//!
//! Cross-window moves are executed by the event `Processor` (`EventType::MoveTab`), which owns
//! every window; this module only tracks in-window drag state and renders the ghost.

use std::collections::HashMap;

use winit::keyboard::{Key, NamedKey};

use crate::display::{OverlayRect, WorkspaceRenderOverlay};
use crate::workspace::chrome::{ellipsize, fill, rounded_outline, text_px};
use crate::workspace::dropdown::{Dropdown, DropdownEvent, DropdownItem};
use crate::workspace::layout::{PaneRect, TabId};
use crate::workspace::tab_bar::TabSortMode;
use crate::workspace::theme::StudioPalette;
use crate::workspace::{DetachPayload, Workspace, WorkspaceInputResult};

/// Cursor travel before a press on a tab turns into a drag.
pub const DRAG_START_PX: f32 = 5.0;
/// Distance outside the tab strip after which a dragged tab is torn off.
pub const TEAR_OFF_PX: f32 = 30.0;

/// Where a tab moved by the `Processor` should go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabMoveTarget {
    /// First other jcode+ window (Ctrl+Shift+A, tab menu).
    OtherWindow,
    /// A brand-new OS window under the cursor.
    NewWindow,
    /// Another window's tab strip under the cursor, else a new window under the cursor.
    Cursor,
}

#[derive(Clone, Debug)]
pub struct TabDrag {
    pub tab_id: TabId,
    press: (f32, f32),
    /// Cursor offset inside the grabbed chip (window pixels).
    pub grab: (f32, f32),
    chip: PaneRect,
    title: String,
    /// Moved past [`DRAG_START_PX`].
    pub active: bool,
    /// Dragged out of the strip: release tears off / merges elsewhere.
    pub torn: bool,
    pub cur: (f32, f32),
    /// Only tab of the window: the drag moves the whole OS window.
    pub moves_window: bool,
    /// A reorder happened and chip rects are stale until the next tab bar build.
    reorder_pending: bool,
}

#[derive(Debug, Default)]
pub struct TabDragState {
    pub drag: Option<TabDrag>,
    pub menu: Dropdown,
    menu_tab: Option<TabId>,
    menu_anchor: Option<PaneRect>,
    /// Set by the event processor while the dragged tab/window is over another window's strip.
    pub drop_ready: bool,
}

/// Global cursor position in physical screen pixels.
pub fn screen_cursor(inner: Option<(i32, i32)>, local: (f32, f32)) -> (i32, i32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: valid out pointer.
        if unsafe { GetCursorPos(&mut p) } != 0 {
            return (p.x, p.y);
        }
    }
    let (ix, iy) = inner.unwrap_or((0, 0));
    (ix + local.0.round() as i32, iy + local.1.round() as i32)
}

/// Whether the physical left mouse button is currently held (any window, any process).
///
/// Used to end a drag whose button release was never delivered, so a lost release can not
/// leave a window chasing the cursor.
pub fn left_button_down() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
        // SAFETY: plain Win32 state queries without pointers.
        let vk = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { 0x02 } else { VK_LBUTTON };
        return unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
    }
    #[cfg(not(windows))]
    true
}

impl Workspace {
    pub fn tab_index(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    /// Move tab `from` to position `to` (clamped), keeping the same tab active.
    pub fn reorder_tab(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tabs.len() {
            return false;
        }
        let to = to.min(self.tabs.len() - 1);
        if from == to {
            return false;
        }
        let active_id = self.active_tab().id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        if let Some(pos) = self.tab_index(active_id) {
            self.active_tab = pos;
        }
        self.tab_sort = TabSortMode::Manual;
        true
    }

    /// Remove a whole tab with all its panes. May leave the workspace with no tabs, in which
    /// case the caller must drop the window right away.
    pub fn take_tab(&mut self, id: TabId) -> Option<DetachPayload> {
        let idx = self.tab_index(id)?;
        let active_id = self.active_tab().id;
        let tab = self.tabs.remove(idx);
        let mut ids = Vec::new();
        tab.root.leaf_ids(&mut ids);
        let mut panes = HashMap::new();
        for pid in ids {
            if let Some(p) = self.panes.remove(&pid) {
                panes.insert(pid, p);
            }
        }
        if !self.tabs.is_empty() {
            self.active_tab = match self.tab_index(active_id) {
                Some(pos) => pos,
                None => idx.min(self.tabs.len() - 1),
            };
            self.clear_active_unread();
        } else {
            self.active_tab = 0;
        }
        if self.tab_drag.drag.as_ref().is_some_and(|d| d.tab_id == id) {
            self.tab_drag.drag = None;
        }
        Some(DetachPayload {
            title: tab.title,
            root: tab.root,
            focused_pane: tab.focused_pane,
            panes,
            profile: self.profile.clone(),
            spawn_defaults: self.spawn_defaults.clone(),
        })
    }

    /// Arm a (potential) drag after a press on tab `idx` at window pixel `(px, py)`.
    pub fn begin_tab_drag(&mut self, idx: usize, px: f32, py: f32) {
        let (Some(chip), Some(tab)) = (self.tab_bar.chip_rect(idx), self.tabs.get(idx)) else {
            return;
        };
        self.tab_drag.drag = Some(TabDrag {
            tab_id: tab.id,
            press: (px, py),
            grab: (px - chip.x, py - chip.y),
            chip,
            title: tab.title.clone(),
            active: false,
            torn: false,
            cur: (px, py),
            moves_window: self.tabs.len() == 1,
            reorder_pending: false,
        });
    }

    pub fn tab_drag_in_progress(&self) -> bool {
        self.tab_drag.drag.is_some()
    }

    /// Abort the current drag without moving anything. Returns true when one was armed.
    pub fn cancel_tab_drag(&mut self, reason: &str) -> bool {
        match self.tab_drag.drag.take() {
            Some(d) => {
                if d.active {
                    log::info!("tab drag cancelled ({reason})");
                }
                true
            },
            None => false,
        }
    }

    /// Grab offset when the current drag moves the whole OS window.
    pub fn window_drag_grab(&self) -> Option<(f32, f32)> {
        self.tab_drag.drag.as_ref().filter(|d| d.active && d.moves_window).map(|d| d.grab)
    }

    /// Feed cursor motion. `None` when no drag is armed; otherwise the motion is consumed.
    pub fn tab_drag_motion(&mut self, px: f32, py: f32, win_w: f32, win_h: f32) -> Option<bool> {
        let bar_h = self.tab_bar.height_px.max(1.0);
        let drag = self.tab_drag.drag.as_mut()?;
        drag.cur = (px, py);
        if !drag.active {
            let (dx, dy) = (px - drag.press.0, py - drag.press.1);
            if dx * dx + dy * dy < DRAG_START_PX * DRAG_START_PX {
                return Some(false);
            }
            drag.active = true;
            log::info!("tab drag start (moves_window={})", drag.moves_window);
        }
        if drag.moves_window {
            return Some(true);
        }
        let _ = win_h;
        drag.torn = py < -TEAR_OFF_PX
            || py > bar_h + TEAR_OFF_PX
            || px < -TEAR_OFF_PX
            || px > win_w + TEAR_OFF_PX;
        if drag.torn || drag.reorder_pending {
            return Some(true);
        }
        let (id, center) = (drag.tab_id, px - drag.grab.0 + drag.chip.width * 0.5);
        if let Some(from) = self.tab_index(id) {
            let to = self.tab_bar.drop_index_at(center, Some(from));
            if self.reorder_tab(from, to) {
                if let Some(d) = self.tab_drag.drag.as_mut() {
                    d.reorder_pending = true;
                }
            }
        }
        Some(true)
    }

    /// Finish a drag on left release. `None` when no drag was armed.
    pub fn tab_drag_release(&mut self) -> Option<WorkspaceInputResult> {
        let drag = self.tab_drag.drag.take()?;
        if drag.active {
            log::info!("tab drag end (torn={}, moves_window={})", drag.torn, drag.moves_window);
        }
        if drag.active && (drag.torn || drag.moves_window) {
            return Some(WorkspaceInputResult::MoveTab {
                tab_id: drag.tab_id,
                target: TabMoveTarget::Cursor,
                grab: drag.grab,
            });
        }
        Some(WorkspaceInputResult::Consumed)
    }

    /// Open the right-click menu for tab `idx`.
    pub fn open_tab_menu(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else { return };
        self.tab_drag.menu_tab = Some(tab.id);
        self.tab_drag.menu_anchor = self.tab_bar.chip_rect(idx);
        let mut items = Vec::with_capacity(4);
        if self.tabs.len() > 1 {
            items.push(DropdownItem::option("Move to new window", "tab:new_window", false));
        }
        items.push(DropdownItem::option("Merge into other window", "tab:merge", false));
        items.push(DropdownItem::option("Merge all windows here", "tab:merge_all", false));
        items.push(DropdownItem::option("Restore last workspace", "custom:restore_workspace", false));
        items.push(DropdownItem::option("Close tab", "tab:close", false));
        let menu = &mut self.tab_drag.menu;
        menu.searchable = false;
        menu.min_chars = 20;
        menu.open_with(items);
    }

    pub fn tab_menu_open(&self) -> bool {
        self.tab_drag.menu.open
    }

    /// Mouse press while the tab menu is open. `None` when the menu is closed.
    pub fn tab_menu_click(&mut self, px: f32, py: f32) -> Option<WorkspaceInputResult> {
        if !self.tab_drag.menu.open {
            return None;
        }
        Some(match self.tab_drag.menu.handle_click(px, py) {
            DropdownEvent::Selected(v) => self.run_tab_menu(&v),
            _ => WorkspaceInputResult::Consumed,
        })
    }

    pub fn tab_menu_hover(&mut self, px: f32, py: f32) -> bool {
        self.tab_drag.menu.handle_hover(px, py)
    }

    /// Keyboard while the menu is open or a drag is armed (Esc cancels). Returns the result
    /// when the key was for the menu.
    pub fn tab_menu_key(&mut self, key: &Key) -> Option<WorkspaceInputResult> {
        if self.tab_drag.drag.is_some() && matches!(key, Key::Named(NamedKey::Escape)) {
            self.tab_drag.drag = None;
            return Some(WorkspaceInputResult::Consumed);
        }
        if !self.tab_drag.menu.open {
            return None;
        }
        Some(match self.tab_drag.menu.handle_key(key, false) {
            DropdownEvent::Selected(v) => self.run_tab_menu(&v),
            _ => WorkspaceInputResult::Consumed,
        })
    }

    fn run_tab_menu(&mut self, action: &str) -> WorkspaceInputResult {
        self.tab_drag.menu.close();
        let Some(tab_id) = self.tab_drag.menu_tab.take() else {
            return WorkspaceInputResult::Consumed;
        };
        let move_to = |target| WorkspaceInputResult::MoveTab { tab_id, target, grab: (40.0, 12.0) };
        match action {
            "tab:new_window" => move_to(TabMoveTarget::NewWindow),
            "tab:merge" => move_to(TabMoveTarget::OtherWindow),
            "tab:merge_all" => WorkspaceInputResult::MergeAllWindows,
            "custom:restore_workspace" => {
                self.session_action(action);
                WorkspaceInputResult::Consumed
            },
            "tab:close" => match self.tab_index(tab_id) {
                Some(idx) if self.close_tab(idx) => WorkspaceInputResult::CloseWindow,
                _ => WorkspaceInputResult::Consumed,
            },
            _ => WorkspaceInputResult::Consumed,
        }
    }

    /// Drag ghost / insert marker and the tab menu, drawn above all other chrome.
    pub fn build_tab_drag_overlay(
        &mut self,
        win_w: f32,
        win_h: f32,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        if let Some(drag) = self.tab_drag.drag.as_mut() {
            // The tab bar was rebuilt for this frame, so chip rects match the tab order again.
            drag.reorder_pending = false;
        }
        // Moving a single-tab (popped-out) window: tell the user how to put it back.
        if self.tab_drag.drag.as_ref().is_some_and(|d| d.active && d.moves_window) {
            let hint = if self.tab_drag.drop_ready {
                "Release to merge into the highlighted window"
            } else {
                "Drag onto another window's tab bar to merge it back"
            };
            let hw = text_px(hint.len(), cw) + 20.0;
            let bar_h = self.tab_bar.height_px.max(ch);
            let r = PaneRect::new(((win_w - hw) * 0.5).max(4.0).round(), (bar_h + 8.0).round(), hw, ch + 10.0);
            let border = if self.tab_drag.drop_ready { pal.accent } else { pal.border };
            rounded_outline(&mut overlay.rects, r, border, pal.pill_active_bg);
            overlay.text.push(crate::display::OverlayTextLine {
                x: (r.x + 10.0).round(),
                y: (r.y + 5.0).round(),
                text: hint.into(),
                fg: pal.text_primary,
                bg: pal.pill_active_bg,
            });
        }
        // Another window's tab/window is hovering this strip: highlight it as the drop target.
        if self.drop_hover {
            let bar_h = self.tab_bar.height_px.max(ch);
            let r = PaneRect::new(2.0, 2.0, (win_w - 4.0).max(1.0), (bar_h - 4.0).max(1.0));
            overlay.rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: pal.accent,
                alpha: 0.18,
            });
            for edge in [
                PaneRect::new(r.x, r.y, r.width, 2.0),
                PaneRect::new(r.x, r.y + r.height - 2.0, r.width, 2.0),
                PaneRect::new(r.x, r.y, 2.0, r.height),
                PaneRect::new(r.x + r.width - 2.0, r.y, 2.0, r.height),
            ] {
                fill(&mut overlay.rects, edge, pal.accent);
            }
            let label = "Drop here to merge";
            let lw = text_px(label.len(), cw);
            overlay.text.push(crate::display::OverlayTextLine {
                x: ((win_w - lw) * 0.5).round(),
                y: ((bar_h - ch) * 0.5).round(),
                text: label.into(),
                fg: pal.text_primary,
                bg: pal.pill_active_bg,
            });
        }
        if let Some(drag) = self.tab_drag.drag.as_ref().filter(|d| d.active && !d.moves_window) {
            if drag.torn {
                let r = PaneRect::new(
                    (drag.cur.0 - drag.grab.0).round(),
                    (drag.cur.1 - drag.grab.1).round(),
                    drag.chip.width,
                    drag.chip.height,
                );
                // Soft drop shadow, then the chip.
                overlay.rects.push(OverlayRect {
                    x: r.x + 2.0,
                    y: r.y + 3.0,
                    width: r.width,
                    height: r.height,
                    color: pal.border,
                    alpha: 0.45,
                });
                rounded_outline(&mut overlay.rects, r, pal.accent, pal.pill_active_bg);
                let max_chars = ((r.width - 16.0) / cw.max(1.0)).floor().max(1.0) as usize;
                overlay.text.push(crate::display::OverlayTextLine {
                    x: (r.x + 10.0).round(),
                    y: (r.y + (r.height - ch) * 0.5).round(),
                    text: ellipsize(&drag.title, max_chars),
                    fg: pal.text_primary,
                    bg: pal.pill_active_bg,
                });
                let hint = if self.tab_drag.drop_ready {
                    "Release to merge into this window"
                } else {
                    "Drop on another window's tab bar to merge"
                };
                let hw = text_px(hint.len(), cw);
                if r.y + r.height + ch + 6.0 < win_h {
                    overlay.text.push(crate::display::OverlayTextLine {
                        x: (r.x + (r.width - hw) * 0.5).max(2.0).round(),
                        y: (r.y + r.height + 4.0).round(),
                        text: hint.into(),
                        fg: pal.text_muted,
                        bg: pal.window_bg,
                    });
                }
            } else if let Some(r) = self.tab_index(drag.tab_id).and_then(|i| self.tab_bar.chip_rect(i)) {
                // Insert marker under the dragged chip.
                fill(&mut overlay.rects, PaneRect::new(r.x + 2.0, r.y + r.height, r.width - 4.0, 2.0), pal.accent);
            }
        }
        if self.tab_drag.menu.open {
            let anchor = self.tab_drag.menu_anchor.unwrap_or(PaneRect::new(8.0, 0.0, 1.0, ch + 8.0));
            self.tab_drag.menu.build(anchor, win_w, win_h, cw, ch, pal, &mut overlay.rects, &mut overlay.text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::info_pane::{InfoContextSnapshot, InfoKind};
    use crate::workspace::tab_bar::{TabBarParams, TabChip};
    use crate::workspace::theme::{StudioProfile, StudioThemeId};
    use crate::workspace::{Pane, SplitAxis};

    fn pane(title: &str) -> Pane {
        let ctx = InfoContextSnapshot {
            open_tabs: 1,
            open_panes: 1,
            alt_scroll_locked: false,
            active_images: vec![],
            jcode_home: None,
            profile: StudioProfile::default(),
        };
        let mut p = Pane::new_info(InfoKind::Diagnostics, &ctx);
        p.title = title.to_string();
        p
    }

    fn ws3() -> Workspace {
        let mut ws = Workspace::from_initial_pane(pane("a"));
        ws.tabs[0].title = "a".into();
        ws.add_tab(pane("b"));
        ws.add_tab(pane("c"));
        ws.tab_sort = TabSortMode::Manual;
        ws
    }

    fn titles(ws: &Workspace) -> Vec<&str> {
        ws.tabs.iter().map(|t| t.title.as_str()).collect()
    }

    fn build_bar(ws: &mut Workspace) {
        let chips: Vec<TabChip<'_>> = ws
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| TabChip {
                index: i,
                title: &t.title,
                kind_tag: "",
                active: i == ws.active_tab,
                has_unread: false,
            })
            .collect();
        let params = TabBarParams {
            window_width: 1400.0,
            cell_w: 8.0,
            cell_h: 16.0,
            chips: &chips,
            sidebar_open: true,
            project: Some("p"),
            hover: None,
            merge_back: false,
        };
        let pal = StudioThemeId::default().palette();
        let (mut r, mut t) = (Vec::new(), Vec::new());
        let mut bar = std::mem::take(&mut ws.tab_bar);
        bar.build(&params, &pal, &mut r, &mut t);
        drop(chips);
        ws.tab_bar = bar;
    }

    #[test]
    fn detach_carries_live_profile_not_disk() {
        let mut ws = ws3();
        // Unsaved in-memory tweaks (never written to studio.toml).
        ws.profile.theme = ws.profile.theme.next();
        ws.profile.font_size_px = 17.5;
        ws.spawn_defaults.model = Some("live-model".into());
        let theme = ws.profile.theme;
        ws.select_tab(1);
        let payload = ws.detach_active().expect("tab");
        assert_eq!(payload.profile, ws.profile);
        let popped = Workspace::from_detached(payload);
        assert_eq!(popped.profile.theme, theme);
        assert_eq!(popped.profile.font_size_px, 17.5);
        assert_eq!(popped.spawn_defaults.model.as_deref(), Some("live-model"));
        assert!(popped.profile_dirty, "new window must apply the profile to its config");
        // Tear-off path (take_tab) carries it too.
        let id = ws.tabs[0].id;
        assert_eq!(ws.take_tab(id).unwrap().profile.theme, theme);
    }

    #[test]
    fn reorder_keeps_active_tab() {
        let mut ws = ws3();
        ws.select_tab(1);
        assert!(ws.reorder_tab(0, 2));
        assert_eq!(titles(&ws), ["b", "c", "a"]);
        assert_eq!(ws.active_tab().title, "b");
        assert!(!ws.reorder_tab(1, 1));
        assert!(ws.reorder_tab(2, 99) == false);
    }

    #[test]
    fn take_tab_moves_all_panes_and_can_empty() {
        let mut ws = ws3();
        ws.select_tab(2);
        ws.split_active_pane(pane("c2"), SplitAxis::Horizontal, true);
        let id = ws.tabs[2].id;
        let payload = ws.take_tab(id).expect("tab");
        assert_eq!(payload.panes.len(), 2);
        assert_eq!(ws.panes.len(), 2);
        assert_eq!(ws.active_tab, 1);
        let (a, b) = (ws.tabs[0].id, ws.tabs[1].id);
        ws.take_tab(a).unwrap();
        ws.take_tab(b).unwrap();
        assert!(ws.tabs.is_empty());
        assert!(ws.panes.is_empty());
    }

    #[test]
    fn attach_at_index_inserts_and_activates() {
        let mut ws = ws3();
        let mut other = Workspace::from_initial_pane(pane("x"));
        other.tabs[0].title = "x".into();
        let id = other.tabs[0].id;
        let payload = other.take_tab(id).unwrap();
        ws.insert_detached_tab(payload, Some(1));
        assert_eq!(titles(&ws), ["a", "x", "b", "c"]);
        assert_eq!(ws.active_tab().title, "x");
        assert_eq!(ws.panes.len(), 4);
    }

    #[test]
    fn drag_reorders_within_strip() {
        let mut ws = ws3();
        build_bar(&mut ws);
        let r0 = ws.tab_bar.chip_rect(0).unwrap();
        let r2 = ws.tab_bar.chip_rect(2).unwrap();
        let (px, py) = (r0.x + 5.0, r0.y + 5.0);
        ws.select_tab(0);
        ws.begin_tab_drag(0, px, py);
        // Below threshold: nothing happens.
        ws.tab_drag_motion(px + 2.0, py, 1400.0, 800.0);
        assert_eq!(titles(&ws), ["a", "b", "c"]);
        // Past the last chip's center.
        ws.tab_drag_motion(r2.x + r2.width, py, 1400.0, 800.0);
        assert_eq!(titles(&ws), ["b", "c", "a"]);
        assert_eq!(ws.active_tab().title, "a");
        assert!(matches!(ws.tab_drag_release(), Some(WorkspaceInputResult::Consumed)));
        assert!(!ws.tab_drag_in_progress());
    }

    #[test]
    fn drag_out_of_strip_tears_off() {
        let mut ws = ws3();
        build_bar(&mut ws);
        let r1 = ws.tab_bar.chip_rect(1).unwrap();
        let id = ws.tabs[1].id;
        ws.begin_tab_drag(1, r1.x + 4.0, r1.y + 4.0);
        ws.tab_drag_motion(r1.x + 4.0, 300.0, 1400.0, 800.0);
        assert!(ws.tab_drag.drag.as_ref().unwrap().torn);
        // Back into the strip un-tears.
        ws.tab_drag_motion(r1.x + 4.0, r1.y + 4.0, 1400.0, 800.0);
        assert!(!ws.tab_drag.drag.as_ref().unwrap().torn);
        ws.tab_drag_motion(r1.x + 4.0, -200.0, 1400.0, 800.0);
        match ws.tab_drag_release() {
            Some(WorkspaceInputResult::MoveTab { tab_id, target, .. }) => {
                assert_eq!(tab_id, id);
                assert_eq!(target, TabMoveTarget::Cursor);
            },
            _ => panic!("expected MoveTab"),
        }
        // Workspace untouched until the Processor executes the move.
        assert_eq!(ws.tabs.len(), 3);
    }

    #[test]
    fn single_tab_drag_moves_window() {
        let mut ws = Workspace::from_initial_pane(pane("solo"));
        build_bar(&mut ws);
        let r = ws.tab_bar.chip_rect(0).expect("breadcrumb drag handle");
        ws.begin_tab_drag(0, r.x + 3.0, r.y + 3.0);
        assert!(ws.window_drag_grab().is_none());
        ws.tab_drag_motion(r.x + 60.0, r.y + 90.0, 1400.0, 800.0);
        assert!(ws.window_drag_grab().is_some());
        assert!(matches!(ws.tab_drag_release(), Some(WorkspaceInputResult::MoveTab { .. })));
    }

    #[test]
    fn tab_menu_actions() {
        let mut ws = ws3();
        build_bar(&mut ws);
        ws.open_tab_menu(2);
        assert!(ws.tab_menu_open());
        assert!(matches!(ws.run_tab_menu("tab:merge_all"), WorkspaceInputResult::MergeAllWindows));
        ws.open_tab_menu(2);
        assert!(matches!(ws.run_tab_menu("tab:close"), WorkspaceInputResult::Consumed));
        assert_eq!(titles(&ws), ["a", "b"]);
    }
}
