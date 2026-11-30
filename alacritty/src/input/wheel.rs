//! Mouse wheel routing for terminal panes.
//!
//! Decides where a wheel notch goes: a mouse report to the app, scroll keys for an alt-screen
//! app, or jcode+'s own scrollback. The primary-screen scrollback of a pane is the shell output
//! from before jcode started, so while an app owns the alternate screen the wheel must never
//! fall through to it (spec IMP-003).

use alacritty_terminal::term::TermMode;

/// Destination of a wheel notch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelRoute {
    /// SGR/normal mouse wheel report (the app enabled mouse tracking).
    Report,
    /// PageUp/PageDown, for jcode panes without mouse tracking (Up/Down recall prompt history).
    PageKeys,
    /// Up/Down arrow keys, for other alt-screen apps (`less`, `vim`, ...).
    ArrowKeys,
    /// jcode+'s own scrollback of the primary screen.
    Scrollback,
}

/// Pick the wheel destination.
///
/// - `capture_off`: the user turned mouse capture off (wheel mode toggle). Mouse reports are
///   withheld so clicks select text natively, but the wheel still scrolls the app.
/// - `shift`: Shift bypasses the app on the primary screen (Alacritty convention).
/// - `is_jcode`: the pane runs jcode, whose arrow keys walk prompt history.
pub fn wheel_route(mode: TermMode, capture_off: bool, shift: bool, is_jcode: bool) -> WheelRoute {
    let alt = mode.contains(TermMode::ALT_SCREEN);
    let mouse_mode = mode.intersects(TermMode::MOUSE_MODE) && !mode.contains(TermMode::VI);

    if mouse_mode && !capture_off && !shift {
        return WheelRoute::Report;
    }
    if !alt {
        return WheelRoute::Scrollback;
    }
    // Alternate screen: there is nothing of the app's to scroll in our scrollback, and the
    // primary screen's history is pre-launch shell output. Always hand the wheel to the app.
    if is_jcode { WheelRoute::PageKeys } else { WheelRoute::ArrowKeys }
}

/// Convert `lines` of signed wheel motion (positive = up) into PageUp/PageDown presses, one per
/// `notch_lines` lines. `residual` carries partial notches between events and is reset when the
/// direction flips, so a quick reversal never fires a stale key.
pub fn page_keys_for(residual: &mut f32, lines: f32, notch_lines: f32) -> Vec<u8> {
    let notch = notch_lines.max(1.);
    let mut out = Vec::new();
    if lines == 0. {
        return out;
    }
    if *residual != 0. && residual.signum() != lines.signum() {
        *residual = 0.;
    }
    *residual += lines;
    while residual.abs() >= notch {
        let up = *residual > 0.;
        out.extend_from_slice(if up { b"\x1b[5~" } else { b"\x1b[6~" });
        *residual -= notch.copysign(*residual);
    }
    out
}

/// Whether a terminal title belongs to jcode (`jcode`, `jcode:client`, `🐸 jcode/river Frog`,
/// `jcode/citadel Rat · work ~9s`, ...).
pub fn title_is_jcode(title: &str) -> bool {
    title.split(|c: char| c.is_whitespace() || c == ':' || c == '/').any(|w| w == "jcode")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALT: TermMode = TermMode::ALT_SCREEN;

    fn mouse() -> TermMode {
        TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE
    }

    #[test]
    fn mouse_tracking_gets_reports() {
        assert_eq!(wheel_route(ALT | mouse(), false, false, true), WheelRoute::Report);
        assert_eq!(wheel_route(mouse(), false, false, false), WheelRoute::Report);
    }

    #[test]
    fn alt_screen_never_scrolls_pre_launch_history() {
        for capture_off in [false, true] {
            for shift in [false, true] {
                for mode in [ALT, ALT | mouse(), ALT | TermMode::ALTERNATE_SCROLL] {
                    let r = wheel_route(mode, capture_off, shift, true);
                    assert_ne!(r, WheelRoute::Scrollback, "{mode:?} off={capture_off} shift={shift}");
                    let r = wheel_route(mode, capture_off, shift, false);
                    assert_ne!(r, WheelRoute::Scrollback, "{mode:?} off={capture_off} shift={shift}");
                }
            }
        }
    }

    #[test]
    fn jcode_without_mouse_tracking_gets_page_keys_not_arrows() {
        // ConPTY swallowed the mouse modes, or capture is off: arrows would browse history.
        assert_eq!(wheel_route(ALT, false, false, true), WheelRoute::PageKeys);
        assert_eq!(wheel_route(ALT | mouse(), true, false, true), WheelRoute::PageKeys);
        assert_eq!(wheel_route(ALT, false, false, false), WheelRoute::ArrowKeys);
    }

    #[test]
    fn primary_screen_scrolls_scrollback_without_tracking() {
        assert_eq!(wheel_route(TermMode::empty(), false, false, true), WheelRoute::Scrollback);
        assert_eq!(wheel_route(mouse(), false, true, false), WheelRoute::Scrollback);
        assert_eq!(wheel_route(mouse(), true, false, false), WheelRoute::Scrollback);
    }

    #[test]
    fn vi_mode_keeps_wheel_local() {
        let vi = TermMode::VI | mouse();
        assert_eq!(wheel_route(vi, false, false, false), WheelRoute::Scrollback);
    }

    #[test]
    fn page_keys_one_per_notch() {
        let mut r = 0.;
        // Default multiplier 3: a notch is 3 lines.
        assert_eq!(page_keys_for(&mut r, 3., 3.), b"\x1b[5~");
        assert_eq!(page_keys_for(&mut r, -6., 3.), b"\x1b[6~\x1b[6~");
        // Touchpad: small deltas accumulate.
        assert!(page_keys_for(&mut r, 1., 3.).is_empty());
        assert!(page_keys_for(&mut r, 1., 3.).is_empty());
        assert_eq!(page_keys_for(&mut r, 1., 3.), b"\x1b[5~");
        // Direction flip drops the leftover.
        assert!(page_keys_for(&mut r, 2., 3.).is_empty());
        assert!(page_keys_for(&mut r, -2., 3.).is_empty());
        assert_eq!(r, -2.);
        assert!(page_keys_for(&mut r, 0., 3.).is_empty());
    }

    #[test]
    fn jcode_titles() {
        assert!(title_is_jcode("jcode"));
        assert!(title_is_jcode("jcode:client"));
        assert!(title_is_jcode("jcode:c:river/frog"));
        assert!(title_is_jcode("\u{1f438} jcode/river Frog"));
        assert!(title_is_jcode("jcode/citadel Rat \u{00b7} work ~9s"));
        assert!(!title_is_jcode("Windows PowerShell"));
        assert!(!title_is_jcode("vim jcodex.rs"));
        assert!(!title_is_jcode(""));
    }
}
