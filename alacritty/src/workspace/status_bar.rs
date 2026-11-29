//! Minimal bottom studio status & customizer bar.

use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::{StudioPalette, StudioProfile};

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
        (cell_h + 6.0).round().max(22.0)
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<StatusBarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        window_width: f32,
        window_height: f32,
        cell_w: f32,
        cell_h: f32,
        profile: &StudioProfile,
        alt_scroll_locked: bool,
        just_saved: bool,
        tab_count: usize,
        pane_count: usize,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.zones.clear();
        let bar_h = Self::height_for_cell(cell_h);
        self.height_px = bar_h;
        let top_y = (window_height - bar_h).round().max(0.0);
        let text_y = (top_y + 1.0 + (bar_h - 1.0 - cell_h) * 0.5).round().max(top_y + 2.0);

        // Background + 1px top hairline border.
        rects.push(OverlayRect {
            x: 0.0,
            y: top_y,
            width: window_width,
            height: 1.0,
            color: pal.border,
            alpha: 1.0,
        });
        rects.push(OverlayRect {
            x: 0.0,
            y: top_y + 1.0,
            width: window_width,
            height: (bar_h - 1.0).max(1.0),
            color: pal.statusbar_bg,
            alpha: 1.0,
        });

        // Left flat customizer actions.
        let left_items = [
            (format!("Theme:{}", profile.theme.name()), StatusBarHit::CycleTheme, pal.text_muted),
            (format!("Accent:{}", profile.accent.label()), StatusBarHit::CycleAccent, pal.text_muted),
            ("A-".to_string(), StatusBarHit::FontSmaller, pal.text_muted),
            (format!("{:.1}pt", profile.font_size_px), StatusBarHit::FontLarger, pal.text_muted),
            ("A+".to_string(), StatusBarHit::FontLarger, pal.text_muted),
        ];

        let mut cur_x = 8.0;
        for (label, hit, fg) in left_items {
            let pad = 6.0;
            let w = ((label.len() as f32) * cell_w + pad * 2.0).round();
            if cur_x + w > window_width * 0.62 {
                break;
            }
            let r = PaneRect::new(cur_x, top_y + 2.0, w, bar_h - 3.0);
            text.push(OverlayTextLine {
                x: (r.x + pad).round(),
                y: text_y,
                text: label,
                fg,
                bg: pal.statusbar_bg,
            });
            self.zones.push(HitZone { rect: r, hit });
            cur_x += w + 4.0;
        }

        // Right flat toggles & save action.
        let save_label = if just_saved { "Saved" } else { "Save" }.to_string();
        let save_fg = if just_saved { pal.success } else { pal.accent };
        let wheel_label =
            if alt_scroll_locked { "Wheel:Scroll" } else { "Wheel:App" }.to_string();
        let headers_label =
            if profile.show_pane_headers { "Hdr:On" } else { "Hdr:Off" }.to_string();
        let sidebar_label =
            if profile.show_sidebar { "Rail:On" } else { "Rail:Off" }.to_string();

        let right_items = [
            (save_label, StatusBarHit::SaveStudio, save_fg),
            (wheel_label, StatusBarHit::ToggleAltWheel, pal.text_muted),
            (headers_label, StatusBarHit::TogglePaneHeaders, pal.text_muted),
            (sidebar_label, StatusBarHit::ToggleSidebar, pal.text_muted),
        ];

        let mut right_x = (window_width - 8.0).round();
        for (label, hit, fg) in right_items {
            let pad = 6.0;
            let w = ((label.len() as f32) * cell_w + pad * 2.0).round();
            if right_x - w < cur_x + 12.0 {
                break;
            }
            right_x -= w + 4.0;
            let r = PaneRect::new(right_x, top_y + 2.0, w, bar_h - 3.0);
            text.push(OverlayTextLine {
                x: (r.x + pad).round(),
                y: text_y,
                text: label,
                fg,
                bg: pal.statusbar_bg,
            });
            self.zones.push(HitZone { rect: r, hit });
        }

        let summary = format!("{tab_count}w {pane_count}p");
        let sum_w = ((summary.len() as f32) * cell_w + 8.0).round();
        if right_x - sum_w > cur_x + 8.0 {
            text.push(OverlayTextLine {
                x: (right_x - sum_w).round(),
                y: text_y,
                text: summary,
                fg: pal.text_muted,
                bg: pal.statusbar_bg,
            });
        }
    }
}
