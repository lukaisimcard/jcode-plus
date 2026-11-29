//! T3-inspired top application bar & sortable workspace tabs rendered via WorkspaceRenderOverlay.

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
        (cell_h + 14.0).max(32.0)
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
        let text_y = ((bar_h - cell_h) * 0.5).max(3.0);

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

        // Leftmost brand + sidebar toggle pill: `◈ jcode+`
        let brand_label = if sidebar_open { " ◈ jcode+  ◧ " } else { " ◈ jcode+  ▸ " };
        let brand_w = (brand_label.chars().count() as f32) * cell_w + 10.0;
        let brand_bg = if sidebar_open { pal.pill_active_bg } else { pal.pill_bg };
        let brand_rect = PaneRect::new(8.0, 4.0, brand_w, bar_h - 9.0);
        rects.push(OverlayRect {
            x: brand_rect.x,
            y: brand_rect.y,
            width: brand_rect.width,
            height: brand_rect.height,
            color: pal.border,
            alpha: 1.0,
        });
        rects.push(OverlayRect {
            x: brand_rect.x + 1.0,
            y: brand_rect.y + 1.0,
            width: (brand_rect.width - 2.0).max(1.0),
            height: (brand_rect.height - 2.0).max(1.0),
            color: brand_bg,
            alpha: 1.0,
        });
        // Accent bar on left edge of brand pill.
        rects.push(OverlayRect {
            x: brand_rect.x + 1.0,
            y: brand_rect.y + 1.0,
            width: 3.0,
            height: (brand_rect.height - 2.0).max(1.0),
            color: pal.accent,
            alpha: 1.0,
        });
        text.push(OverlayTextLine {
            x: brand_rect.x + 6.0,
            y: text_y,
            text: brand_label.to_string(),
            fg: pal.text_primary,
            bg: brand_bg,
        });
        self.zones.push(HitZone { rect: brand_rect, hit: TabBarHit::ToggleSidebar });

        // Right-side studio action pills.
        let controls = [
            ("Detach".to_string(), TabBarHit::DetachActive, pal.text_muted),
            (format!("Sort:{}", sort_mode.label()), TabBarHit::CycleSort, pal.text_muted),
            ("Customize".to_string(), TabBarHit::OpenCustomize, pal.accent_alt),
            ("- Split".to_string(), TabBarHit::SplitDown, pal.text_primary),
            ("| Split".to_string(), TabBarHit::SplitRight, pal.text_primary),
            ("+ New".to_string(), TabBarHit::NewTerminalTab, pal.accent),
        ];

        let mut right_x = window_width - 8.0;
        let min_tabs_end = brand_rect.x + brand_rect.width + 12.0;
        for (label, hit, fg) in controls {
            let text_chars = label.chars().count() as f32;
            let w = text_chars * cell_w + 16.0;
            if right_x - w < min_tabs_end + 80.0 {
                break;
            }
            right_x -= w + 6.0;
            let r = PaneRect::new(right_x, 5.0, w, bar_h - 11.0);
            rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: pal.border,
                alpha: 1.0,
            });
            rects.push(OverlayRect {
                x: r.x + 1.0,
                y: r.y + 1.0,
                width: (r.width - 2.0).max(1.0),
                height: (r.height - 2.0).max(1.0),
                color: pal.pill_bg,
                alpha: 1.0,
            });
            text.push(OverlayTextLine {
                x: r.x + 8.0,
                y: text_y,
                text: label,
                fg,
                bg: pal.pill_bg,
            });
            self.zones.push(HitZone { rect: r, hit });
        }

        // Workspace tab pills between brand badge and right-side actions.
        let mut cur_x = brand_rect.x + brand_rect.width + 12.0;
        let max_tab_x = (right_x - 10.0).max(cur_x);
        for chip in chips {
            if cur_x + cell_w * 5.0 >= max_tab_x {
                break;
            }
            let dot = if chip.has_unread {
                "● "
            } else if chip.active {
                "◆ "
            } else {
                "○ "
            };
            let short_title: String = chip.title.chars().take(18).collect();
            let label = format!(" {dot}{}{short_title} ", chip.kind_tag);
            let close_str = "× ";
            let label_w = (label.chars().count() as f32) * cell_w;
            let close_w = (close_str.chars().count() as f32) * cell_w + 4.0;
            let total_w = (label_w + close_w + 6.0).min(max_tab_x - cur_x);
            if total_w < cell_w * 4.0 {
                break;
            }

            let chip_bg = if chip.active { pal.pill_active_bg } else { pal.pill_bg };
            let border_col = if chip.active { pal.accent } else { pal.border };
            let chip_fg = if chip.active { pal.text_primary } else { pal.text_muted };
            let r = PaneRect::new(cur_x, 4.0, total_w, bar_h - 9.0);

            rects.push(OverlayRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
                color: border_col,
                alpha: 1.0,
            });
            rects.push(OverlayRect {
                x: r.x + 1.0,
                y: r.y + 1.0,
                width: (r.width - 2.0).max(1.0),
                height: (r.height - 2.0).max(1.0),
                color: chip_bg,
                alpha: 1.0,
            });
            if chip.active {
                rects.push(OverlayRect {
                    x: r.x,
                    y: bar_h - 3.0,
                    width: r.width,
                    height: 2.0,
                    color: pal.accent,
                    alpha: 1.0,
                });
            }

            let max_chars = ((total_w - close_w - 4.0) / cell_w).floor().max(1.0) as usize;
            let drawn_label: String = label.chars().take(max_chars).collect();
            text.push(OverlayTextLine {
                x: cur_x + 4.0,
                y: text_y,
                text: drawn_label,
                fg: chip_fg,
                bg: chip_bg,
            });
            self.zones.push(HitZone {
                rect: PaneRect::new(cur_x, r.y, (total_w - close_w).max(4.0), r.height),
                hit: TabBarHit::SelectTab(chip.index),
            });

            if total_w > close_w + cell_w * 3.0 {
                let close_x = cur_x + total_w - close_w;
                text.push(OverlayTextLine {
                    x: close_x + 2.0,
                    y: text_y,
                    text: close_str.to_string(),
                    fg: if chip.active { pal.text_muted } else { pal.border },
                    bg: chip_bg,
                });
                self.zones.push(HitZone {
                    rect: PaneRect::new(close_x, r.y, close_w, r.height),
                    hit: TabBarHit::CloseTab(chip.index),
                });
            }

            cur_x += total_w + 6.0;
        }
    }
}
