//! Minimal studio top bar & workspace tabs rendered via WorkspaceRenderOverlay.

use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioPalette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabSortMode {
    Manual,
    TitleAsc,
    ActivityDesc,
    KindAsc,
}

impl TabSortMode {
    pub fn next(self) -> Self {
        match self {
            Self::Manual => Self::TitleAsc,
            Self::TitleAsc => Self::ActivityDesc,
            Self::ActivityDesc => Self::KindAsc,
            Self::KindAsc => Self::Manual,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::TitleAsc => "Name",
            Self::ActivityDesc => "Recent",
            Self::KindAsc => "Kind",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TabChip<'a> {
    pub index: usize,
    pub title: &'a str,
    pub kind_tag: &'a str,
    pub active: bool,
    pub has_unread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabBarHit {
    ToggleSidebar,
    SelectTab(usize),
    CloseTab(usize),
    NewTerminalTab,
    SplitRight,
    SplitDown,
    OpenCustomize,
    CycleSort,
    DetachActive,
}

#[derive(Clone, Debug)]
struct HitZone {
    rect: PaneRect,
    hit: TabBarHit,
}

#[derive(Clone, Debug, Default)]
pub struct TabBarLayout {
    pub height_px: f32,
    zones: Vec<HitZone>,
}

impl TabBarLayout {
    pub fn height_for_cell(cell_h: f32) -> f32 {
        (cell_h + 10.0).round().max(28.0)
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<TabBarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        window_width: f32,
        cell_w: f32,
        cell_h: f32,
        chips: &[TabChip<'_>],
        sort_mode: TabSortMode,
        sidebar_open: bool,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.zones.clear();
        let bar_h = Self::height_for_cell(cell_h);
        self.height_px = bar_h;
        let text_y = ((bar_h - cell_h) * 0.5).round().max(2.0);
        let pill_y = 4.0;
        let pill_h = (bar_h - 9.0).max(cell_h + 2.0);

        // Top studio header background + 1px hairline bottom border.
        rects.push(OverlayRect {
            x: 0.0,
            y: 0.0,
            width: window_width,
            height: bar_h - 1.0,
            color: pal.topbar_bg,
            alpha: 1.0,
        });
        rects.push(OverlayRect {
            x: 0.0,
            y: bar_h - 1.0,
            width: window_width,
            height: 1.0,
            color: pal.border,
            alpha: 1.0,
        });

        // Leftmost brand + sidebar toggle pill: crisp ASCII.
        let brand_label = if sidebar_open { "< jcode+" } else { "> jcode+" };
        let brand_pad = 8.0;
        let brand_w = ((brand_label.len() as f32) * cell_w + brand_pad * 2.0).round();
        let brand_bg = if sidebar_open { pal.pill_active_bg } else { pal.pill_bg };
        let brand_rect = PaneRect::new(6.0, pill_y, brand_w, pill_h);
        rects.push(OverlayRect {
            x: brand_rect.x,
            y: brand_rect.y,
            width: brand_rect.width,
            height: brand_rect.height,
            color: brand_bg,
            alpha: 1.0,
        });
        text.push(OverlayTextLine {
            x: (brand_rect.x + brand_pad).round(),
            y: text_y,
            text: brand_label.to_string(),
            fg: pal.text_primary,
            bg: brand_bg,
        });
        self.zones.push(HitZone { rect: brand_rect, hit: TabBarHit::ToggleSidebar });

        // Right-side minimal studio action controls.
        let controls = [
            ("Theme", TabBarHit::OpenCustomize, pal.text_muted),
            ("-", TabBarHit::SplitDown, pal.text_muted),
            ("|", TabBarHit::SplitRight, pal.text_muted),
            ("+ New", TabBarHit::NewTerminalTab, pal.accent),
        ];

        let mut right_x = (window_width - 8.0).round();
        let min_tabs_end = brand_rect.x + brand_rect.width + 10.0;
        for (label, hit, fg) in controls {
            let pad = 7.0;
            let w = ((label.len() as f32) * cell_w + pad * 2.0).round();
            if right_x - w < min_tabs_end + 48.0 {
                break;
            }
            right_x -= w + 4.0;
            let r = PaneRect::new(right_x, pill_y, w, pill_h);
            let bg = if hit == TabBarHit::NewTerminalTab { pal.pill_bg } else { pal.topbar_bg };
            rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: bg,
                alpha: 1.0,
            });
            text.push(OverlayTextLine {
                x: (r.x + pad).round(),
                y: text_y,
                text: label.to_string(),
                fg,
                bg,
            });
            self.zones.push(HitZone { rect: r, hit });
        }
        let _ = sort_mode;

        // Clean workspace tab strip between brand badge and right-side actions.
        let mut cur_x = (brand_rect.x + brand_rect.width + 10.0).round();
        let max_tab_x = (right_x - 8.0).max(cur_x);
        for chip in chips {
            if cur_x + cell_w * 5.0 >= max_tab_x {
                break;
            }
            let prefix = if chip.has_unread { "* " } else { "" };
            let short_title: String = chip.title.chars().take(18).collect();
            let label = format!("{prefix}{}{short_title}", chip.kind_tag);
            let close_str = "x";
            let pad_l = 8.0;
            let pad_r = 6.0;
            let label_w = (label.chars().count() as f32) * cell_w;
            let close_w = cell_w + pad_r;
            let total_w = (pad_l + label_w + cell_w + close_w).round().min(max_tab_x - cur_x);
            if total_w < cell_w * 4.0 {
                break;
            }

            let chip_bg = if chip.active { pal.pill_active_bg } else { pal.topbar_bg };
            let chip_fg = if chip.active { pal.text_primary } else { pal.text_muted };
            let r = PaneRect::new(cur_x, pill_y, total_w, pill_h);

            rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: chip_bg,
                alpha: 1.0,
            });
            if chip.active {
                rects.push(OverlayRect {
                    x: r.x,
                    y: bar_h - 2.0,
                    width: r.width,
                    height: 1.0,
                    color: pal.accent,
                    alpha: 1.0,
                });
            }

            let max_chars = ((total_w - pad_l - close_w - 4.0) / cell_w).floor().max(1.0) as usize;
            let drawn_label: String = label.chars().take(max_chars).collect();
            text.push(OverlayTextLine {
                x: (cur_x + pad_l).round(),
                y: text_y,
                text: drawn_label,
                fg: chip_fg,
                bg: chip_bg,
            });

            let close_x = (cur_x + total_w - close_w).round();
            let close_rect = PaneRect::new(close_x - 2.0, r.y, close_w + 2.0, r.height);
            text.push(OverlayTextLine {
                x: close_x,
                y: text_y,
                text: close_str.to_string(),
                fg: pal.text_muted,
                bg: chip_bg,
            });

            self.zones.push(HitZone {
                rect: PaneRect::new(r.x, r.y, (close_rect.x - r.x).max(1.0), r.height),
                hit: TabBarHit::SelectTab(chip.index),
            });
            self.zones.push(HitZone { rect: close_rect, hit: TabBarHit::CloseTab(chip.index) });

            cur_x += total_w + 4.0;
        }
    }
}
