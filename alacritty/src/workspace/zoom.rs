//! Terminal zoom (pane cell size only, not the chrome) through the shared studio profile, so
//! every window follows. Chrome size is the separate Settings "UI Scale".
//!
//! Ctrl+= / Ctrl++ / numpad + zoom in, Ctrl+- zooms out, Ctrl+0 resets, Ctrl+wheel zooms.

use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState};

use super::Workspace;
use super::theme::StudioProfile;

/// Zoom step and bounds, in points.
pub const ZOOM_STEP_PT: f32 = 0.75;
pub const ZOOM_MIN_PT: f32 = 6.0;
pub const ZOOM_MAX_PT: f32 = 32.0;

/// Next terminal font size for `steps` (> 0 in, < 0 out, 0 reset to the default).
pub fn next_size(current: f32, steps: i32) -> f32 {
    let next = if steps == 0 {
        StudioProfile::default().font_size_px
    } else {
        current + ZOOM_STEP_PT * steps as f32
    };
    next.clamp(ZOOM_MIN_PT, ZOOM_MAX_PT)
}

/// Map a key to zoom steps. `None` when the key is not a zoom shortcut.
pub fn key_steps(key: &Key, mods: &ModifiersState) -> Option<i32> {
    if !mods.control_key() || mods.alt_key() || mods.super_key() {
        return None;
    }
    let Key::Character(c) = key else { return None };
    match (c.as_str(), mods.shift_key()) {
        ("=", false) | ("+", _) => Some(1),
        ("-", false) => Some(-1),
        ("0", false) => Some(0),
        _ => None,
    }
}

impl Workspace {
    /// Apply terminal zoom. Returns true when the size changed.
    pub fn zoom(&mut self, steps: i32) -> bool {
        let cur = self.profile.terminal_pt();
        let next = next_size(cur, steps);
        if (next - cur).abs() < f32::EPSILON {
            return false;
        }
        self.profile.terminal_font_pt = Some(next);
        self.profile_dirty = true;
        true
    }

    /// Ctrl + wheel zoom.
    pub fn zoom_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let y = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
        };
        if y > 0.0 {
            self.zoom(1)
        } else if y < 0.0 {
            self.zoom(-1)
        } else {
            false
        }
    }

    pub(super) fn zoom_key(&mut self, key: &Key, mods: &ModifiersState) -> Option<bool> {
        key_steps(key, mods).map(|steps| self.zoom(steps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_steps_clamp_and_reset() {
        assert_eq!(next_size(11.25, 1), 12.0);
        assert_eq!(next_size(11.25, -1), 10.5);
        assert_eq!(next_size(ZOOM_MAX_PT, 1), ZOOM_MAX_PT);
        assert_eq!(next_size(ZOOM_MIN_PT, -1), ZOOM_MIN_PT);
        assert_eq!(next_size(20.0, 0), StudioProfile::default().font_size_px);
    }

    #[test]
    fn zoom_changes_terminal_size_not_ui() {
        use crate::workspace::Pane;
        use crate::workspace::info_pane::{InfoContextSnapshot, InfoKind};
        let ctx = InfoContextSnapshot {
            open_tabs: 1,
            open_panes: 1,
            alt_scroll_locked: false,
            active_images: vec![],
            jcode_home: None,
            profile: StudioProfile::default(),
        };
        let mut ws = Workspace::from_initial_pane(Pane::new_info(InfoKind::Diagnostics, &ctx));
        ws.profile = StudioProfile::default();
        let ui_before = ws.profile.ui_font_pt();
        assert!(ws.zoom(1));
        assert_eq!(ws.profile.terminal_pt(), StudioProfile::default().font_size_px + ZOOM_STEP_PT);
        assert_eq!(ws.profile.ui_font_pt(), ui_before);
        assert!(ws.zoom(0));
        assert_eq!(ws.profile.terminal_pt(), StudioProfile::default().font_size_px);
    }

    #[test]
    fn zoom_keys_need_plain_ctrl() {
        let ctrl = ModifiersState::CONTROL;
        let k = |s: &str| Key::Character(s.into());
        assert_eq!(key_steps(&k("="), &ctrl), Some(1));
        assert_eq!(key_steps(&k("+"), &(ctrl | ModifiersState::SHIFT)), Some(1));
        assert_eq!(key_steps(&k("-"), &ctrl), Some(-1));
        assert_eq!(key_steps(&k("0"), &ctrl), Some(0));
        // Ctrl+Shift+- is a workspace split shortcut, not zoom.
        assert_eq!(key_steps(&k("-"), &(ctrl | ModifiersState::SHIFT)), None);
        assert_eq!(key_steps(&k("="), &ModifiersState::empty()), None);
        assert_eq!(key_steps(&k("0"), &(ctrl | ModifiersState::ALT)), None);
    }
}
