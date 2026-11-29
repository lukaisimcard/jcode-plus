//! Sortable, draggable top tab bar rendered via WorkspaceRenderOverlay.

use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::layout::PaneRect;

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
    SelectTab(usize),
    CloseTab(usize),
    NewTerminalTab,
    NewInfoTab,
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
    pub fn hit_test(&self, px: f32, py: f32) -> Option<TabBarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit)
    }

    pub fn build(
        &mut self,
        window_width: f32,
        cell_w: f32,
        cell_h: f32,
        chips: &[TabChip<'_>],
        sort_mode: TabSortMode,
        config: &UiConfig,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.zones.clear();
        let bar_h = (cell_h + 6.0).max(20.0);
        self.height_px = bar_h;

        let bg = config.colors.primary.background;
        let bar_bg = Rgb::new(bg.r.saturating_add(10), bg.g.saturating_add(10), bg.b.saturating_add(16));
        let active_bg = Rgb::new(bg.r.saturating_add(34), bg.g.saturating_add(40), bg.b.saturating_add(58));
        let pill_bg = Rgb::new(bg.r.saturating_add(20), bg.g.saturating_add(22), bg.b.saturating_add(30));

        rects.push(OverlayRect { x: 0.0, y: 0.0, width: window_width, height: bar_h, color: bar_bg, alpha: 1.0 });

        // Right-side action pills: [Detach] [Sort: X] [+Info] [+]
        let controls = [
            (format!("[Detach]"), TabBarHit::DetachActive),
            (format!("[Sort:{}]", sort_mode.label()), TabBarHit::CycleSort),
            ("[+Info]".to_string(), TabBarHit::NewInfoTab),
            ("[+]".to_string(), TabBarHit::NewTerminalTab),
        ];

        let mut right_x = window_width - 4.0;
        for (label, hit) in controls {
            let w = (label.chars().count() as f32) * cell_w + 8.0;
            right_x -= w + 4.0;
            if right_x < 120.0 {
                break;
            }
            let r = PaneRect::new(right_x, 2.0, w, bar_h - 4.0);
            rects.push(OverlayRect { x: r.x, y: r.y, width: r.width, height: r.height, color: pill_bg, alpha: 1.0 });
            text.push(OverlayTextLine {
                x: r.x + 4.0,
                y: 3.0,
                text: label,
                fg: config.colors.normal.cyan,
                bg: pill_bg,
            });
            self.zones.push(HitZone { rect: r, hit });
        }

        // Left-side tab chips.
        let mut cur_x = 4.0;
        let max_tab_x = (right_x - 8.0).max(80.0);
        for chip in chips {
            if cur_x >= max_tab_x {
                break;
            }
            let badge = if chip.has_unread { "*" } else { "" };
            let short_title: String = chip.title.chars().take(16).collect();
            let label = format!(" {}:{}{}{} ", chip.index + 1, chip.kind_tag, short_title, badge);
            let close_str = "x ";
            let label_w = (label.chars().count() as f32) * cell_w;
            let close_w = (close_str.chars().count() as f32) * cell_w;
            let total_w = (label_w + close_w + 4.0).min(max_tab_x - cur_x);
            if total_w < cell_w * 4.0 {
                break;
            }

            let chip_bg = if chip.active { active_bg } else { pill_bg };
            let chip_fg = if chip.active { config.colors.normal.white } else { config.colors.primary.foreground };
            let r = PaneRect::new(cur_x, 2.0, total_w, bar_h - 4.0);
            rects.push(OverlayRect { x: r.x, y: r.y, width: r.width, height: r.height, color: chip_bg, alpha: 1.0 });
            if chip.active {
                rects.push(OverlayRect {
                    x: r.x,
                    y: bar_h - 2.0,
                    width: r.width,
                    height: 2.0,
                    color: config.colors.normal.cyan,
                    alpha: 1.0,
                });
            }

            let max_chars = ((total_w - close_w) / cell_w).floor().max(1.0) as usize;
            let drawn_label: String = label.chars().take(max_chars).collect();
            text.push(OverlayTextLine { x: cur_x + 2.0, y: 3.0, text: drawn_label, fg: chip_fg, bg: chip_bg });
            self.zones.push(HitZone {
                rect: PaneRect::new(cur_x, 2.0, (total_w - close_w).max(4.0), bar_h - 4.0),
                hit: TabBarHit::SelectTab(chip.index),
            });

            if total_w > close_w + cell_w * 3.0 {
                let close_x = cur_x + total_w - close_w;
                text.push(OverlayTextLine {
                    x: close_x,
                    y: 3.0,
                    text: close_str.to_string(),
                    fg: config.colors.normal.red,
                    bg: chip_bg,
                });
                self.zones.push(HitZone {
                    rect: PaneRect::new(close_x, 2.0, close_w, bar_h - 4.0),
                    hit: TabBarHit::CloseTab(chip.index),
                });
            }

            cur_x += total_w + 4.0;
        }
    }
}
