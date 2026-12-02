//! Minimal t3code-style bottom status bar.
//!
//! Left: project path + git branch. Right: model, workspace counts, Settings, Save.
//! Theme/font/toggle customization lives in the Settings view.

use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::chrome::{glass_button, glossy_bar, is_hover, mix, rounded_rect, text_px, GlassState};
use crate::workspace::icons::{self, Icon};
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioPalette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusBarHit {
    CycleTheme,
    CycleAccent,
    FontSmaller,
    FontLarger,
    ToggleSidebar,
    TogglePaneHeaders,
    ToggleAltWheel,
    SaveStudio,
    OpenSettings,
    OpenTokens,
    Dictate,
    /// Auto-updater pill: restart into a downloaded update, or open the release page.
    Update,
    /// Switch the focused jcode pane between terminal and harness view.
    ToggleView,
}

/// Per-frame inputs for [`StatusBarLayout::build`].
#[derive(Clone, Debug)]
pub struct StatusBarParams<'a> {
    pub window_width: f32,
    pub window_height: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    /// Project path (already shortened for display if desired).
    pub project_path: Option<&'a str>,
    pub git_branch: Option<&'a str>,
    pub model: Option<&'a str>,
    pub just_saved: bool,
    pub tab_count: usize,
    pub pane_count: usize,
    pub hover: Option<(f32, f32)>,
    /// Active theme name shown as a click-to-cycle theme control (None hides it).
    pub theme_name: Option<&'a str>,
    /// Context meter of the focused jcode thread: label (`ctx 98.3k/400k 25%`) and fill
    /// fraction when the budget is known. Click opens the Tokens view.
    pub context: Option<(&'a str, Option<f64>)>,
    /// Mouse capture state of terminal panes: `Some(true)` = app gets the mouse, `Some(false)`
    /// = jcode+ keeps it for native selection. Click toggles. None hides the pill.
    pub mouse_capture: Option<bool>,
    /// Voice prompting: `Some(active)` shows the mic button (click toggles), None hides it.
    pub dictating: Option<bool>,
    /// Auto-updater pill label (`Restart to update 0.1.2`), None hides it.
    pub update: Option<&'a str>,
    /// Focused jcode pane view: `Some(true)` = harness. None hides the switch.
    pub harness: Option<bool>,
}

#[derive(Clone, Debug)]
struct HitZone {
    rect: PaneRect,
    hit: StatusBarHit,
}

#[derive(Clone, Debug, Default)]
pub struct StatusBarLayout {
    pub height_px: f32,
    zones: Vec<HitZone>,
}

impl StatusBarLayout {
    pub fn height_for_cell(cell_h: f32) -> f32 {
        (cell_h + 8.0).round().max(24.0)
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<StatusBarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit)
    }

    pub fn build(
        &mut self,
        p: &StatusBarParams<'_>,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.zones.clear();
        let (win_w, cw, ch) = (p.window_width, p.cell_w.max(1.0), p.cell_h);
        let bar_h = Self::height_for_cell(ch);
        self.height_px = bar_h;
        let top_y = (p.window_height - bar_h).round().max(0.0);
        let text_y = (top_y + 1.0 + (bar_h - 1.0 - ch) * 0.5).round();
        let bg = pal.statusbar_bg;
        let hover_bg = mix(bg, pal.text_primary, if pal.is_light { 0.08 } else { 0.06 });
        let faint = mix(pal.text_muted, bg, 0.35);
        let st = &pal.style;

        if st.glossy {
            let bar = PaneRect::new(0.0, top_y, win_w, bar_h);
            glossy_bar(rects, bar, st.status_top, st.status_bottom, false, st, st.bar_alpha);
        } else {
            rects.push(OverlayRect { x: 0.0, y: top_y, width: win_w, height: 1.0, color: pal.border, alpha: 1.0 });
            rects.push(OverlayRect {
                x: 0.0,
                y: top_y + 1.0,
                width: win_w,
                height: (bar_h - 1.0).max(1.0),
                color: bg,
                alpha: 1.0,
            });
        }

        let btn_y = top_y + 3.0;
        let btn_h = (bar_h - 5.0).max(ch);

        // Right side, laid out right to left.
        let mut right_x = (win_w - 6.0).round();
        let save_label = if p.just_saved {
            icons::labeled(Icon::Success.prefix(), "Saved", 12)
        } else {
            icons::labeled(Icon::Save.prefix(), "Save", 12)
        };
        let save_fg = if p.just_saved { pal.success } else { pal.text_muted };
        let settings_label = icons::labeled(Icon::Settings.prefix(), "Settings", 16);
        let theme_label = match p.theme_name.filter(|t| !t.is_empty()) {
            Some(t) => icons::labeled(Icon::Theme.prefix(), t, 24),
            None => String::new(),
        };
        // Only the unusual state is shown: with capture off clicks no longer reach jcode.
        let mouse_label = match p.mouse_capture {
            Some(false) => "Mouse: select".to_string(),
            _ => String::new(),
        };
        let mouse_fg = pal.warning;
        let (mic_label, mic_fg) = match p.dictating {
            Some(true) => ("\u{25cf} Stop dictation".to_string(), pal.danger),
            Some(false) => ("\u{1f3a4} Dictate".to_string(), pal.text_muted),
            None => (String::new(), pal.text_muted),
        };
        let update_label = p.update.unwrap_or_default();
        let view_label = match p.harness {
            Some(true) => "\u{276f} Terminal view",
            Some(false) => "\u{2630} Harness view",
            None => "",
        };
        let buttons: [(&str, StatusBarHit, Rgb); 7] = [
            (update_label, StatusBarHit::Update, pal.success),
            (view_label, StatusBarHit::ToggleView, pal.accent),
            (&save_label, StatusBarHit::SaveStudio, save_fg),
            (&settings_label, StatusBarHit::OpenSettings, pal.text_muted),
            (&theme_label, StatusBarHit::CycleTheme, pal.text_muted),
            (&mic_label, StatusBarHit::Dictate, mic_fg),
            (&mouse_label, StatusBarHit::ToggleAltWheel, mouse_fg),
        ];
        for (label, hit, fg) in buttons {
            if label.is_empty() {
                continue;
            }
            let w = (text_px(icons::cells(label), cw) + 12.0).round();
            if right_x - w < win_w * 0.35 {
                break;
            }
            right_x -= w;
            let r = PaneRect::new(right_x, btn_y, w, btn_h);
            let hovered = is_hover(p.hover, r);
            let fill = if hovered { hover_bg } else { bg };
            if st.glossy {
                // Glass pills: ghost until hovered on Aero, always visible on Frutiger.
                let state = if hovered { GlassState::Hover } else { GlassState::Idle };
                glass_button(rects, r, state, st);
            } else if hovered {
                rounded_rect(rects, r, fill);
            }
            text.push(OverlayTextLine {
                x: (r.x + 6.0).round(),
                y: text_y,
                text: label.to_string(),
                fg: if hovered || st.glossy { pal.text_primary } else { fg },
                bg: fill,
            });
            self.zones.push(HitZone { rect: r, hit });
            right_x -= if st.glossy { 4.0 } else { 2.0 };
        }

        // Context meter (click opens Tokens).
        if let Some((label, frac)) = p.context.filter(|(l, _)| !l.is_empty()) {
            let bar_w = if frac.is_some() { 40.0 } else { 0.0 };
            let w = (text_px(label.chars().count(), cw) + 12.0 + bar_w).round();
            if right_x - w >= win_w * 0.45 {
                right_x -= w;
                let r = PaneRect::new(right_x, btn_y, w, btn_h);
                let hovered = is_hover(p.hover, r);
                let fill = if hovered { hover_bg } else { bg };
                if hovered {
                    rounded_rect(rects, r, fill);
                }
                let fg = match frac {
                    Some(f) if f >= 0.85 => pal.danger,
                    Some(f) if f >= 0.6 => pal.warning,
                    _ => pal.text_muted,
                };
                if let Some(f) = frac {
                    let (tx, ty, tw) = (r.x + 6.0, (r.y + r.height * 0.5 - 2.0).round(), bar_w - 8.0);
                    rects.push(OverlayRect { x: tx, y: ty, width: tw, height: 4.0, color: faint, alpha: 0.5 });
                    let fw = (tw * f.clamp(0.0, 1.0) as f32).round();
                    if fw >= 1.0 {
                        rects.push(OverlayRect { x: tx, y: ty, width: fw, height: 4.0, color: fg, alpha: 1.0 });
                    }
                }
                text.push(OverlayTextLine {
                    x: (r.x + 6.0 + bar_w).round(),
                    y: text_y,
                    text: label.to_string(),
                    fg: if hovered { pal.text_primary } else { fg },
                    bg: fill,
                });
                self.zones.push(HitZone { rect: r, hit: StatusBarHit::OpenTokens });
                right_x -= 2.0;
            }
        }

        // Passive info: model and counts.
        let mut info: Vec<(String, Rgb)> = Vec::new();
        if let Some(m) = p.model.filter(|m| !m.is_empty()) {
            info.push((icons::labeled(Icon::Model.prefix(), m, 30), pal.text_muted));
        }
        let ws = if p.tab_count == 1 { "1 thread".to_string() } else { format!("{} threads", p.tab_count) };
        let panes = if p.pane_count == 1 { "1 pane".to_string() } else { format!("{} panes", p.pane_count) };
        info.push((icons::labeled(Icon::Pane.prefix(), &format!("{ws} \u{00b7} {panes}"), 40), faint));
        for (label, fg) in info {
            let w = text_px(icons::cells(&label), cw) + 12.0;
            if right_x - w < win_w * 0.45 {
                break;
            }
            right_x -= w;
            text.push(OverlayTextLine { x: (right_x + 6.0).round(), y: text_y, text: label, fg, bg });
        }

        // Left: project path + branch.
        let mut cur_x = 10.0;
        let avail = ((right_x - cur_x - 12.0) / cw).floor().max(0.0) as usize;
        if avail < 4 {
            return;
        }
        let branch = p.git_branch.filter(|b| !b.is_empty());
        let branch_chars = branch.map_or(0, |b| b.chars().count().min(24) + 5);
        if let Some(path) = p.project_path.filter(|s| !s.is_empty()) {
            let path_max = avail.saturating_sub(branch_chars).max(4);
            let shown = ellipsize_left(path, path_max);
            let n = shown.chars().count();
            text.push(OverlayTextLine { x: cur_x, y: text_y, text: shown, fg: pal.text_muted, bg });
            cur_x += text_px(n + 2, cw);
        }
        if let Some(b) = branch {
            if (cur_x + text_px(4, cw)) < right_x {
                let room = ((right_x - cur_x - 8.0) / cw).floor().max(0.0) as usize;
                let label = icons::labeled(Icon::GitBranch.glyph(), b, room.min(27));
                text.push(OverlayTextLine { x: cur_x, y: text_y, text: label, fg: faint, bg });
            }
        }
    }
}

/// Keep the end of a path, prefixing `..` when cut.
fn ellipsize_left(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    if max <= 2 {
        return s.chars().skip(count - max).collect();
    }
    let tail: String = s.chars().skip(count - (max - 2)).collect();
    format!("..{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::theme::StudioThemeId;

    #[test]
    fn status_bar_shows_project_branch_and_actions() {
        let pal = StudioThemeId::default().palette();
        let mut bar = StatusBarLayout::default();
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        let params = StatusBarParams {
            window_width: 1200.0,
            window_height: 800.0,
            cell_w: 8.0,
            cell_h: 16.0,
            project_path: Some("F:\\jcode+"),
            git_branch: Some("main"),
            model: Some("claude-opus"),
            just_saved: false,
            tab_count: 2,
            pane_count: 3,
            hover: None,
            theme_name: Some("Aero Glass"),
            context: Some(("ctx 98.3k/400k 25%", Some(0.25))),
            mouse_capture: Some(true),
            dictating: None,
            update: None,
            harness: None,
        };
        bar.build(&params, &pal, &mut rects, &mut text);
        assert!(text.iter().any(|t| t.text == "F:\\jcode+"));
        assert!(text.iter().any(|t| t.text == "ctx 98.3k/400k 25%"));
        assert!(bar.zones.iter().any(|z| z.hit == StatusBarHit::OpenTokens));
        assert!(text.iter().any(|t| t.text.contains("main")));
        assert!(text.iter().any(|t| t.text.ends_with("claude-opus")));
        assert!(text.iter().any(|t| t.text == "\u{2442} main"));
        assert!(text.iter().any(|t| t.text == "\u{26ed}  Settings"), "gear overhangs one cell");
        assert!(bar.zones.iter().any(|z| z.hit == StatusBarHit::SaveStudio));
        assert!(bar.zones.iter().any(|z| z.hit == StatusBarHit::OpenSettings));
        assert!(bar.zones.iter().any(|z| z.hit == StatusBarHit::CycleTheme));
        assert!(!text.iter().any(|t| t.text.starts_with("Theme:")));
        assert!(!text.iter().any(|t| t.text.starts_with("Mouse")), "capture on is not shown");
        let flat_rects = rects.len();

        // Glass themes draw a gradient bar (Aero: ghost pills, Frutiger: visible glossy
        // pills), still within a small rect budget.
        for theme in [StudioThemeId::Aero, StudioThemeId::FrutigerAero] {
            let glass = theme.palette();
            let (mut rects, mut text) = (Vec::new(), Vec::new());
            bar.build(&params, &glass, &mut rects, &mut text);
            assert!(rects.len() > flat_rects + 6, "{theme:?}");
            assert!(rects.len() < 140, "{theme:?}: {} rects", rects.len());
        }
        assert!(bar.zones.iter().any(|z| z.hit == StatusBarHit::CycleTheme));
    }

    #[test]
    fn mouse_capture_off_shows_clickable_pill() {
        let pal = StudioThemeId::default().palette();
        let mut bar = StatusBarLayout::default();
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        let params = StatusBarParams {
            window_width: 1200.0,
            window_height: 800.0,
            cell_w: 8.0,
            cell_h: 16.0,
            project_path: None,
            git_branch: None,
            model: None,
            just_saved: false,
            tab_count: 1,
            pane_count: 1,
            hover: None,
            theme_name: None,
            context: None,
            mouse_capture: Some(false),
            dictating: Some(false),
            update: Some("\u{2191} Restart to update 0.1.2"),
            harness: None,
        };
        bar.build(&params, &pal, &mut rects, &mut text);
        assert!(text.iter().any(|t| t.text == "Mouse: select"));
        assert!(text.iter().any(|t| t.text == "\u{2191} Restart to update 0.1.2"));
        assert!(bar.zones.iter().any(|z| z.hit == StatusBarHit::Update));
        let zone = bar.zones.iter().find(|z| z.hit == StatusBarHit::ToggleAltWheel).unwrap();
        let (x, y) = (zone.rect.x + 2.0, zone.rect.y + 2.0);
        assert_eq!(bar.hit_test(x, y), Some(StatusBarHit::ToggleAltWheel));
    }

    #[test]
    fn ellipsize_left_keeps_tail() {
        assert_eq!(ellipsize_left("abcdefgh", 5), "..fgh");
        assert_eq!(ellipsize_left("abc", 5), "abc");
    }
}
