//! Minimal t3code-style top bar: sidebar toggle, `project / thread` breadcrumb, optional
//! workspace chips, a reserved right-side slot (model picker pill), and subtle actions.

use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::chrome::{ellipsize, glass_button, glossy_bar, is_hover, mix, rounded_rect, text_px, GlassState};
use crate::workspace::icons::{self, Icon};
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
    /// Send the active tab back into another jcode+ window (shown only with 2+ windows).
    MergeBack,
}

/// Per-frame inputs for [`TabBarLayout::build`].
#[derive(Clone, Debug)]
pub struct TabBarParams<'a> {
    pub window_width: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub chips: &'a [TabChip<'a>],
    pub sidebar_open: bool,
    /// Project (folder) name shown as the first breadcrumb segment.
    pub project: Option<&'a str>,
    /// Current mouse position for hover backgrounds.
    pub hover: Option<(f32, f32)>,
    /// Another jcode+ window exists: show the "Merge back" action.
    pub merge_back: bool,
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
    /// Width requested for the right-side slot (model picker pill), 0 when unused.
    reserved_right_w: f32,
    /// Rect of the reserved right slot computed by the last `build`.
    right_slot: Option<PaneRect>,
    last_window_w: f32,
    last_cell_h: f32,
    /// Draggable tab rects `(tab index, rect)` from the last build, in tab order. With a
    /// single tab the breadcrumb acts as the drag handle for tab 0.
    chip_rects: Vec<(usize, PaneRect)>,
}

/// Gap between the right window edge and the reserved slot.
const EDGE_PAD: f32 = 8.0;

impl TabBarLayout {
    pub fn height_for_cell(cell_h: f32) -> f32 {
        (cell_h + 14.0).round().max(32.0)
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<TabBarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit)
    }

    /// Rect of the chip for tab `idx` from the last build.
    pub fn chip_rect(&self, idx: usize) -> Option<PaneRect> {
        self.chip_rects.iter().find(|(i, _)| *i == idx).map(|(_, r)| *r)
    }

    /// Insertion index for a tab dropped at window x `px`, ignoring tab `skip`.
    pub fn drop_index_at(&self, px: f32, skip: Option<usize>) -> usize {
        self.chip_rects
            .iter()
            .filter(|(i, _)| Some(*i) != skip)
            .filter(|(_, r)| r.x + r.width * 0.5 < px)
            .count()
    }

    /// Reserve `width` px at the far right of the bar (e.g. for the model picker pill).
    ///
    /// Call before [`Self::build`]; the reservation persists across frames until changed.
    /// Returns the slot rect based on the last built geometry (exact after the next build,
    /// see [`Self::right_slot`]).
    pub fn reserve_right_slot(&mut self, width: f32) -> PaneRect {
        self.reserved_right_w = width.max(0.0).round();
        self.slot_rect(self.last_window_w, self.last_cell_h)
    }

    /// Rect of the reserved right slot from the last build, if any width is reserved.
    pub fn right_slot(&self) -> Option<PaneRect> {
        self.right_slot
    }

    fn pill_metrics(cell_h: f32) -> (f32, f32) {
        let bar_h = Self::height_for_cell(cell_h);
        let pill_h = (cell_h + 8.0).round().min(bar_h - 6.0);
        let pill_y = ((bar_h - 1.0 - pill_h) * 0.5).round();
        (pill_y, pill_h)
    }

    fn slot_rect(&self, window_width: f32, cell_h: f32) -> PaneRect {
        let (pill_y, pill_h) = Self::pill_metrics(cell_h);
        let w = self.reserved_right_w;
        PaneRect::new((window_width - EDGE_PAD - w).round().max(0.0), pill_y, w, pill_h)
    }

    pub fn build(
        &mut self,
        p: &TabBarParams<'_>,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.zones.clear();
        self.chip_rects.clear();
        let (win_w, cw, ch) = (p.window_width, p.cell_w.max(1.0), p.cell_h);
        self.last_window_w = win_w;
        self.last_cell_h = ch;
        let bar_h = Self::height_for_cell(ch);
        self.height_px = bar_h;
        let (pill_y, pill_h) = Self::pill_metrics(ch);
        let text_y = (pill_y + (pill_h - ch) * 0.5).round();
        let bg = pal.topbar_bg;
        let hover_bg = mix(bg, pal.text_primary, if pal.is_light { 0.08 } else { 0.06 });

        // Bar background + hairline bottom border.
        let st = &pal.style;
        if st.glossy {
            // Glass bar with gloss, inner edge and dark outer edge (theme.rs StudioStyle).
            let bar = PaneRect::new(0.0, 0.0, win_w, bar_h);
            glossy_bar(rects, bar, st.bar_top, st.bar_bottom, true, st, st.bar_alpha);
        } else {
            rects.push(OverlayRect { x: 0.0, y: 0.0, width: win_w, height: bar_h - 1.0, color: bg, alpha: 1.0 });
            rects.push(OverlayRect {
                x: 0.0,
                y: bar_h - 1.0,
                width: win_w,
                height: 1.0,
                color: pal.border,
                alpha: 1.0,
            });
        }

        // Small helper: draw a ghost button (hover background only) and register it.
        let ghost = |zones: &mut Vec<HitZone>,
                         rects: &mut Vec<OverlayRect>,
                         text: &mut Vec<OverlayTextLine>,
                         r: PaneRect,
                         label: &str,
                         fg: Rgb,
                         hit: TabBarHit| {
            let hovered = is_hover(p.hover, r);
            let fill = if hovered { hover_bg } else { bg };
            if st.glossy {
                // Glass buttons; Frutiger gives the new-tab action its primary (lime) fill.
                let state = if hovered {
                    GlassState::Hover
                } else if hit == TabBarHit::NewTerminalTab && st.bubbles {
                    GlassState::Primary
                } else {
                    GlassState::Idle
                };
                glass_button(rects, r, state, st);
            } else if hovered {
                rounded_rect(rects, r, fill);
            }
            let lw = text_px(icons::cells(label), cw);
            text.push(OverlayTextLine {
                x: (r.x + (r.width - lw) * 0.5).round(),
                y: text_y,
                text: label.to_string(),
                fg: if hovered { pal.text_primary } else { fg },
                bg: fill,
            });
            zones.push(HitZone { rect: r, hit });
        };

        // Left: sidebar toggle icon.
        let toggle_w = (cw * 3.0).round().max(pill_h);
        let toggle = PaneRect::new(6.0, pill_y, toggle_w, pill_h);
        let toggle_fg = if p.sidebar_open { pal.text_muted } else { pal.text_primary };
        ghost(&mut self.zones, rects, text, toggle, "\u{2261}", toggle_fg, TabBarHit::ToggleSidebar);

        // Right: reserved slot, then subtle actions (right to left).
        let mut right_x = if self.reserved_right_w > 0.0 {
            let slot = self.slot_rect(win_w, ch);
            self.right_slot = Some(slot);
            slot.x - 6.0
        } else {
            self.right_slot = None;
            win_w - EDGE_PAD
        };
        let left_limit = toggle.x + toggle.width + cw * 12.0;
        let new_label = icons::labeled(Icon::NewThread.glyph(), "New thread", 24);
        let split_label = icons::labeled(Icon::Split.prefix(), "Split", 16);
        let merge_label = "Merge back";
        let mut actions: Vec<(&str, TabBarHit, Rgb)> = vec![
            (&new_label, TabBarHit::NewTerminalTab, pal.text_primary),
            (&split_label, TabBarHit::SplitRight, pal.text_muted),
        ];
        if p.merge_back {
            actions.push((merge_label, TabBarHit::MergeBack, pal.accent));
        }
        for (label, hit, fg) in actions {
            let w = (text_px(icons::cells(label), cw) + 16.0).round();
            if right_x - w < left_limit {
                break;
            }
            right_x -= w;
            let r = PaneRect::new(right_x, pill_y, w, pill_h);
            ghost(&mut self.zones, rects, text, r, label, fg, hit);
            right_x -= 4.0;
        }

        // Breadcrumb: `project / thread`.
        let mut cur_x = (toggle.x + toggle.width + 8.0).round();
        let crumb_x = cur_x;
        let active_title = p.chips.iter().find(|c| c.active).map(|c| c.title).unwrap_or("jcode");
        // Chip titles carry `project / thread`; the breadcrumb already shows the project.
        let active_title = p
            .project
            .and_then(|proj| active_title.strip_prefix(proj))
            .and_then(|rest| rest.strip_prefix(" / "))
            .unwrap_or(active_title);
        let avail_chars = ((right_x - cur_x - 12.0) / cw).floor().max(0.0) as usize;
        if avail_chars >= 4 {
            let project = p.project.filter(|s| !s.is_empty());
            let sep = " / ";
            let (proj_s, thread_s) = match project {
                Some(proj) => {
                    let proj_max = (avail_chars / 2).max(4);
                    let proj_s = ellipsize(proj, proj_max);
                    let used = proj_s.chars().count() + sep.len();
                    let thread_s = ellipsize(active_title, avail_chars.saturating_sub(used));
                    (Some(proj_s), thread_s)
                },
                None => (None, ellipsize(active_title, avail_chars)),
            };
            if let Some(proj_s) = proj_s {
                let n = proj_s.chars().count();
                text.push(OverlayTextLine { x: cur_x, y: text_y, text: proj_s, fg: pal.text_muted, bg });
                cur_x += text_px(n, cw);
                text.push(OverlayTextLine {
                    x: cur_x,
                    y: text_y,
                    text: sep.to_string(),
                    fg: mix(pal.text_muted, bg, 0.45),
                    bg,
                });
                cur_x += text_px(sep.len(), cw);
            }
            if !thread_s.is_empty() {
                let n = thread_s.chars().count();
                text.push(OverlayTextLine {
                    x: cur_x,
                    y: text_y,
                    text: thread_s,
                    fg: pal.text_primary,
                    bg,
                });
                cur_x += text_px(n, cw);
            }
            cur_x += 16.0;
        }

        // Workspace chips: only when more than one workspace exists.
        if p.chips.len() < 2 {
            // Single tab: the breadcrumb is the drag handle (drag the window / merge it).
            if p.chips.len() == 1 && cur_x > crumb_x {
                let r = PaneRect::new(crumb_x - 4.0, pill_y, cur_x - crumb_x - 8.0, pill_h);
                self.chip_rects.push((p.chips[0].index, r));
                self.zones.push(HitZone { rect: r, hit: TabBarHit::SelectTab(p.chips[0].index) });
            }
            return;
        }
        let max_x = right_x - 8.0;
        for chip in p.chips {
            let title = icons::labeled(chip_icon(chip.kind_tag).prefix(), chip.title, 18);
            let label_chars = icons::cells(&title) + usize::from(chip.has_unread) * 2;
            let close_w = (cw + 8.0).round();
            let w = (10.0 + text_px(label_chars, cw) + 6.0 + close_w).round();
            if cur_x + w > max_x {
                break;
            }
            let r = PaneRect::new(cur_x, pill_y, w, pill_h);
            let hovered = is_hover(p.hover, r);
            let fill = if chip.active {
                pal.pill_active_bg
            } else if hovered {
                hover_bg
            } else {
                bg
            };
            if st.glossy && (chip.active || hovered) {
                glass_button(rects, r, if chip.active { GlassState::Active } else { GlassState::Hover }, st);
            } else if chip.active || hovered {
                rounded_rect(rects, r, fill);
            }
            let mut tx = r.x + 10.0;
            if chip.has_unread {
                text.push(OverlayTextLine {
                    x: tx.round(),
                    y: text_y,
                    text: "\u{2022}".into(),
                    fg: pal.accent,
                    bg: fill,
                });
                tx += text_px(2, cw);
            }
            text.push(OverlayTextLine {
                x: tx.round(),
                y: text_y,
                text: title,
                fg: if chip.active || hovered { pal.text_primary } else { pal.text_muted },
                bg: fill,
            });
            let close = PaneRect::new(r.x + r.width - close_w - 2.0, r.y, close_w, r.height);
            let close_hover = is_hover(p.hover, close);
            if chip.active || hovered {
                text.push(OverlayTextLine {
                    x: (close.x + (close_w - cw) * 0.5).round(),
                    y: text_y,
                    text: Icon::Close.compact().into(),
                    fg: if close_hover { pal.danger } else { pal.text_muted },
                    bg: fill,
                });
            }
            self.chip_rects.push((chip.index, r));
            self.zones.push(HitZone { rect: close, hit: TabBarHit::CloseTab(chip.index) });
            self.zones.push(HitZone {
                rect: PaneRect::new(r.x, r.y, (close.x - r.x).max(1.0), r.height),
                hit: TabBarHit::SelectTab(chip.index),
            });
            cur_x += w + 4.0;
        }
    }
}

/// Tab icon from the pane kind tag (`Pane::kind_tag`: empty for jcode terminals).
fn chip_icon(kind_tag: &str) -> Icon {
    match kind_tag.trim() {
        "[S]" => Icon::Sessions,
        "[T]" => Icon::Tasks,
        "[I]" => Icon::Images,
        "[C]" => Icon::Settings,
        "[D]" => Icon::Diagnostics,
        _ => Icon::Thread,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::theme::StudioThemeId;

    fn params<'a>(chips: &'a [TabChip<'a>]) -> TabBarParams<'a> {
        TabBarParams {
            window_width: 1200.0,
            cell_w: 8.0,
            cell_h: 16.0,
            chips,
            sidebar_open: true,
            project: Some("jcode+"),
            hover: None,
            merge_back: false,
        }
    }

    #[test]
    fn reserved_right_slot_is_left_free() {
        let chips = [TabChip { index: 0, title: "main", kind_tag: "", active: true, has_unread: false }];
        let pal = StudioThemeId::default().palette();
        let mut bar = TabBarLayout::default();
        bar.reserve_right_slot(180.0);
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        bar.build(&params(&chips), &pal, &mut rects, &mut text);
        let slot = bar.right_slot().expect("slot");
        assert_eq!(slot.width, 180.0);
        assert!((slot.x + slot.width - (1200.0 - EDGE_PAD)).abs() < 1.0);
        // Nothing clickable inside the reserved slot.
        assert!(bar.hit_test(slot.x + 5.0, slot.y + 5.0).is_none());
        // Breadcrumb rendered.
        assert!(text.iter().any(|t| t.text == "jcode+"));
        assert!(text.iter().any(|t| t.text == "main"));
        assert_eq!(bar.hit_test(10.0, slot.y + 5.0), Some(TabBarHit::ToggleSidebar));
    }

    #[test]
    fn chips_only_with_multiple_workspaces() {
        let chips = [
            TabChip { index: 0, title: "a", kind_tag: "", active: true, has_unread: false },
            TabChip { index: 1, title: "b", kind_tag: "", active: false, has_unread: true },
        ];
        let pal = StudioThemeId::default().palette();
        let mut bar = TabBarLayout::default();
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        bar.build(&params(&chips), &pal, &mut rects, &mut text);
        assert!(bar.zones.iter().any(|z| z.hit == TabBarHit::SelectTab(1)));
        bar.build(&params(&chips[..1]), &pal, &mut rects, &mut text);
        assert!(!bar.zones.iter().any(|z| matches!(z.hit, TabBarHit::SelectTab(i) if i > 0)));
        // Single tab: only the breadcrumb drag handle for tab 0 remains.
        assert_eq!(bar.chip_rects.len(), 1);
        assert!(!bar.zones.iter().any(|z| matches!(z.hit, TabBarHit::CloseTab(_))));
    }
}
