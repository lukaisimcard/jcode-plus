//! Bottom studio status & live customizer bar.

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
        (cell_h + 10.0).max(24.0)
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
        let top_y = (window_height - bar_h).max(0.0);
        let text_y = top_y + ((bar_h - cell_h) * 0.5).max(2.0);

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

        // Left clickable customizer pills.
        let left_pills = [
            (format!("Theme: {}", profile.theme.name()), StatusBarHit::CycleTheme, pal.accent),
            (format!("Accent: {}", profile.accent.label()), StatusBarHit::CycleAccent, pal.accent_alt),
            ("A-".to_string(), StatusBarHit::FontSmaller, pal.text_primary),
            (format!("{:.1}pt", profile.font_size_px), StatusBarHit::FontLarger, pal.text_muted),
            ("A+".to_string(), StatusBarHit::FontLarger, pal.text_primary),
        ];

        let mut cur_x = 8.0;
        for (label, hit, fg) in left_pills {
            let w = (label.chars().count() as f32) * cell_w + 12.0;
            if cur_x + w > window_width * 0.65 {
                break;
            }
            let r = PaneRect::new(cur_x, top_y + 3.0, w, bar_h - 6.0);
            rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: pal.pill_bg,
                alpha: 1.0,
            });
            text.push(OverlayTextLine {
                x: r.x + 6.0,
                y: text_y,
                text: label,
                fg,
                bg: pal.pill_bg,
            });
            self.zones.push(HitZone { rect: r, hit });
            cur_x += w + 5.0;
        }

        // Right clickable toggles & save button.
        let save_label = if just_saved { "✓ Saved".to_string() } else { "Save Layout".to_string() };
        let save_fg = if just_saved { pal.success } else { pal.accent };
        let wheel_label =
            if alt_scroll_locked { "Wheel: Scrollback" } else { "Wheel: App" }.to_string();
        let headers_label =
            if profile.show_pane_headers { "Headers: On" } else { "Headers: Off" }.to_string();
        let sidebar_label =
            if profile.show_sidebar { "Sidebar: On" } else { "Sidebar: Off" }.to_string();

        let right_pills = [
            (save_label, StatusBarHit::SaveStudio, save_fg),
            (wheel_label, StatusBarHit::ToggleAltWheel, pal.text_muted),
            (headers_label, StatusBarHit::TogglePaneHeaders, pal.text_muted),
            (sidebar_label, StatusBarHit::ToggleSidebar, pal.text_muted),
        ];

        let mut right_x = window_width - 8.0;
        for (label, hit, fg) in right_pills {
            let w = (label.chars().count() as f32) * cell_w + 12.0;
            if right_x - w < cur_x + 12.0 {
                break;
            }
            right_x -= w + 5.0;
            let r = PaneRect::new(right_x, top_y + 3.0, w, bar_h - 6.0);
            rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: pal.pill_bg,
                alpha: 1.0,
            });
            text.push(OverlayTextLine {
                x: r.x + 6.0,
                y: text_y,
                text: label,
                fg,
                bg: pal.pill_bg,
            });
            self.zones.push(HitZone { rect: r, hit });
        }

        let summary = format!("{tab_count}w · {pane_count}p");
        let sum_w = (summary.chars().count() as f32) * cell_w + 8.0;
        if right_x - sum_w > cur_x + 8.0 {
            text.push(OverlayTextLine {
                x: right_x - sum_w,
                y: text_y,
                text: summary,
                fg: pal.text_muted,
                bg: pal.statusbar_bg,
            });
        }
    }
}
