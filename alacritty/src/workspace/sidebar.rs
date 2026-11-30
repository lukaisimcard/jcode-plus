//! Collapsible, resizable left studio sidebar: projects, open threads, recent jcode sessions,
//! and quick views. Narrow widths render a slim icon rail (see `sidebar_geom`).

use std::path::PathBuf;

use crate::display::{OverlayRect, OverlayTextLine};
use crate::event::EventProxy;
use crate::workspace::chrome::{self, is_hover, text_px};
use crate::workspace::icons::{self, Icon};
use crate::workspace::info_pane::InfoKind;
use crate::workspace::layout::PaneRect;
use crate::workspace::projects::{self, ProjectHit, ProjectsView, SectionMetrics};
use crate::workspace::sidebar_geom::{self, SidebarSection};
use crate::workspace::theme::StudioPalette;
use crate::workspace::threads;

/// Max RECENT thread rows.
const RECENT_ROWS: usize = 6;
/// Show right-aligned ages only when a row has room for this many chars.
const AGE_MIN_CHARS: usize = 20;

#[derive(Clone, Debug)]
pub struct SidebarTabItem<'a> {
    pub index: usize,
    pub title: &'a str,
    pub active: bool,
    pub has_unread: bool,
    pub pane_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarHit {
    NewSession,
    SelectTab(usize),
    ResumeSession(String),
    OpenView(InfoKind),
    SplitRight,
    SplitDown,
    CycleTheme,
    Project(ProjectHit),
    /// Fold/unfold a section header.
    ToggleSection(SidebarSection),
    /// Chevron button: collapse to rail / expand.
    ToggleCollapse,
    /// Rail icon: expand the sidebar with this section unfolded.
    ExpandTo(SidebarSection),
}

/// Per-frame sidebar presentation options (cheap `Copy`, no allocation).
#[derive(Clone, Copy, Debug, Default)]
pub struct SidebarOpts {
    /// Folded flags indexed like `SidebarSection::ALL`.
    pub folded: [bool; 4],
    /// Highlight the right-edge resize hairline.
    pub edge_active: bool,
    pub hover: Option<(f32, f32)>,
    /// Unix seconds, for RECENT ages.
    pub now_secs: u64,
}

impl SidebarOpts {
    fn is_folded(&self, s: SidebarSection) -> bool {
        SidebarSection::ALL.iter().position(|x| *x == s).is_some_and(|i| self.folded[i])
    }
}

#[derive(Clone, Debug)]
struct HitZone {
    rect: PaneRect,
    hit: SidebarHit,
}

#[derive(Clone, Debug)]
struct RecentRow {
    id: String,
    label: String,
    updated: u64,
}

#[derive(Clone, Debug)]
pub struct SidebarLayout {
    pub bounds: PaneRect,
    zones: Vec<HitZone>,
    /// Window wake handle for background results (set by `sync_projects_view`).
    pub wake: Option<EventProxy>,
    /// RECENT rows for the active project, rebuilt only when the project or the thread index
    /// generation changes.
    recent_rows: Vec<RecentRow>,
    recent_dirty: bool,
    /// `threads::generation()` the rows were built from.
    recent_gen: u64,
    /// PROJECTS section snapshot, set by `Workspace::sync_projects_view` each frame.
    pub projects: Option<ProjectsView>,
    /// Active project: RECENT only lists sessions that ran in this folder.
    project_filter: Option<PathBuf>,
}

impl Default for SidebarLayout {
    fn default() -> Self {
        Self {
            bounds: PaneRect::new(0.0, 0.0, 0.0, 0.0),
            zones: Vec::new(),
            wake: None,
            recent_rows: Vec::new(),
            recent_dirty: true,
            recent_gen: 0,
            projects: None,
            project_filter: None,
        }
    }
}

/// Icon for a sidebar section (header prefix and rail button).
fn section_icon(s: SidebarSection) -> Icon {
    match s {
        SidebarSection::Projects => Icon::Project,
        SidebarSection::Threads => Icon::Thread,
        SidebarSection::Recent => Icon::Recent,
        SidebarSection::Views => Icon::Views,
    }
}

/// `left` ellipsized to fit `max` cells, plus `right` right-aligned when there is room.
fn split_row(left: &str, right: &str, max: usize) -> (String, Option<usize>) {
    let rlen = icons::cells(right);
    if !right.is_empty() && max >= AGE_MIN_CHARS {
        let room = max.saturating_sub(rlen + 1);
        (icons::clip_cells(left, room), Some(max - rlen))
    } else {
        (icons::clip_cells(left, max), None)
    }
}

impl SidebarLayout {
    pub fn hit_test(&self, px: f32, py: f32) -> Option<SidebarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit.clone())
    }

    /// Group RECENT sessions under the active project folder.
    pub fn set_project_filter(&mut self, dir: Option<PathBuf>) {
        self.project_filter = dir;
        self.recent_dirty = true;
    }

    /// Rebuild RECENT rows from the shared thread index (no IO: `index()` clones an `Arc` and
    /// kicks a background rescan when stale; the scan bumps `generation()` and wakes us).
    fn rebuild_recent_if_dirty(&mut self) {
        let index = threads::index();
        let generation = threads::generation();
        if !std::mem::take(&mut self.recent_dirty) && generation == self.recent_gen {
            return;
        }
        self.recent_gen = generation;
        let filter = self.project_filter.as_ref().map(|f| projects::path_key(f));
        self.recent_rows.clear();
        self.recent_rows.extend(
            index
                .iter()
                .filter(|t| match (&filter, &t.working_dir) {
                    (Some(f), Some(w)) => projects::path_key(w) == *f,
                    (Some(_), None) => false,
                    (None, _) => true,
                })
                .take(RECENT_ROWS)
                .map(|t| {
                    let label = if t.summary.is_empty() { &t.raw_title } else { &t.summary };
                    let label = if label.is_empty() { &t.id } else { label };
                    RecentRow { id: t.id.clone(), label: label.clone(), updated: t.updated }
                }),
        );
    }

    /// Foldable section header; advances `cur_y` and returns whether the body is open.
    #[allow(clippy::too_many_arguments)]
    fn header(
        &mut self,
        s: SidebarSection,
        opts: &SidebarOpts,
        pad_x: f32,
        inner_w: f32,
        cur_y: &mut f32,
        cell_w: f32,
        cell_h: f32,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) -> bool {
        let h = (cell_h + 6.0).round();
        let r = PaneRect::new(pad_x, (*cur_y - 3.0).round(), inner_w, h);
        let hovered = is_hover(opts.hover, r);
        let bg = if hovered { pal.hover_on(pal.sidebar_bg) } else { pal.sidebar_bg };
        if hovered {
            chrome::rounded_rect(rects, r, bg);
        }
        let folded = opts.is_folded(s);
        let chevron = if folded { Icon::Folded.glyph() } else { Icon::Unfolded.glyph() };
        let fg = if hovered { pal.text_primary } else { pal.text_muted };
        text.push(OverlayTextLine { x: pad_x + 2.0, y: *cur_y, text: chevron.into(), fg, bg });
        let max = ((inner_w - 4.0) / cell_w).floor().max(4.0) as usize - 2;
        text.push(OverlayTextLine {
            x: (pad_x + 2.0 + text_px(2, cell_w)).round(),
            y: *cur_y,
            text: icons::labeled(section_icon(s).prefix(), s.label(), max),
            fg,
            bg,
        });
        self.zones.push(HitZone { rect: r, hit: SidebarHit::ToggleSection(s) });
        *cur_y += h;
        !folded
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        area: PaneRect,
        cell_w: f32,
        cell_h: f32,
        tabs: &[SidebarTabItem<'_>],
        theme_name: &str,
        opts: &SidebarOpts,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.bounds = area;
        self.zones.clear();

        if area.width < 8.0 || area.height < 80.0 {
            return;
        }

        let ax = area.x.round();
        let ay = area.y.round();
        let aw = area.width.round();
        let ah = area.height.round();

        // Sidebar panel background + 1px right hairline border (accent while resizing).
        let st = &pal.style;
        if st.glossy {
            // Aero style hook: glass gradient panel.
            let panel = PaneRect::new(ax, ay, aw - 1.0, ah);
            chrome::vertical_gradient(rects, panel, st.side_top, st.side_bottom, st.gradient_steps, st.side_alpha);
        } else {
            rects.push(OverlayRect {
                x: ax,
                y: ay,
                width: aw - 1.0,
                height: ah,
                color: pal.sidebar_bg,
                alpha: 1.0,
            });
        }
        let (edge_w, edge_col) = if opts.edge_active { (2.0, pal.accent) } else { (1.0, pal.border) };
        rects.push(OverlayRect {
            x: ax + aw - edge_w,
            y: ay,
            width: edge_w,
            height: ah,
            color: edge_col,
            alpha: 1.0,
        });

        if aw < sidebar_geom::RAIL_RENDER_MAX {
            self.build_rail(ax, ay, aw, ah, cell_w, cell_h, opts, pal, rects, text);
            return;
        }

        let pad_x = (ax + 10.0).round();
        let inner_w = (aw - 21.0).max(40.0);
        let max_chars = ((inner_w - 14.0) / cell_w).floor().max(4.0) as usize;
        let row_h = (cell_h + 6.0).round().max(20.0);
        let mut cur_y = (ay + 10.0).round();
        let limit_y = (ay + ah - row_h - 12.0).round();
        let hover_bg = pal.hover_on(pal.sidebar_bg);
        let text_y = |y: f32, h: f32| (y + (h - cell_h) * 0.5).round().max(y + 1.0);

        // Primary CTA button `+ New Thread`, with a collapse chevron button to its right.
        let cta_h = (cell_h + 8.0).round().max(24.0);
        if cur_y + cta_h < limit_y {
            let chev_w = cta_h;
            let cta_rect = PaneRect::new(pad_x, cur_y, (inner_w - chev_w - 4.0).max(20.0), cta_h);
            if st.glossy {
                // Aero style hook: glossy primary button (theme-driven fill).
                chrome::glass_button(rects, cta_rect, chrome::GlassState::Primary, st);
            } else {
                rects.push(OverlayRect {
                    x: cta_rect.x,
                    y: cta_rect.y,
                    width: cta_rect.width,
                    height: cta_rect.height,
                    color: pal.border_focus,
                    alpha: 1.0,
                });
                rects.push(OverlayRect {
                    x: cta_rect.x + 1.0,
                    y: cta_rect.y + 1.0,
                    width: (cta_rect.width - 2.0).max(1.0),
                    height: (cta_rect.height - 2.0).max(1.0),
                    color: pal.pill_active_bg,
                    alpha: 1.0,
                });
            }
            let cta_chars = ((cta_rect.width - 12.0) / cell_w).floor().max(1.0) as usize;
            text.push(OverlayTextLine {
                x: (cta_rect.x + 8.0).round(),
                y: text_y(cur_y, cta_h),
                text: icons::labeled(Icon::NewThread.glyph(), "New Thread", cta_chars),
                fg: if st.glossy { st.primary_text } else { pal.text_primary },
                bg: pal.pill_active_bg,
            });
            self.zones.push(HitZone { rect: cta_rect, hit: SidebarHit::NewSession });

            let chev = PaneRect::new(pad_x + inner_w - chev_w, cur_y, chev_w, cta_h);
            let inner = if is_hover(opts.hover, chev) { hover_bg } else { pal.sidebar_bg };
            if st.glossy {
                let state = if is_hover(opts.hover, chev) { chrome::GlassState::Hover } else { chrome::GlassState::Idle };
                chrome::glass_button(rects, chev, state, st);
            } else {
                chrome::rounded_outline(rects, chev, pal.border, inner);
            }
            text.push(OverlayTextLine {
                x: (chev.x + (chev_w - cell_w) * 0.5).round(),
                y: text_y(cur_y, cta_h),
                text: Icon::CollapseSidebar.glyph().into(),
                fg: pal.text_muted,
                bg: inner,
            });
            self.zones.push(HitZone { rect: chev, hit: SidebarHit::ToggleCollapse });
            cur_y += cta_h + 14.0;
        }

        // Section 0: PROJECTS (rows owned by workspace/projects.rs).
        if self.projects.is_some() && cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Projects, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
                if let Some(view) = self.projects.take() {
                    let metrics = SectionMetrics {
                        pad_x,
                        inner_w,
                        row_h,
                        cell_w,
                        cell_h,
                        limit_y,
                        draw_header: false,
                    };
                    let mut zones = Vec::new();
                    cur_y = projects::build_section(&view, &metrics, cur_y, pal, rects, text, &mut zones);
                    self.zones.extend(zones.into_iter().map(|(rect, hit)| HitZone { rect, hit }));
                    self.projects = Some(view);
                }
            } else {
                cur_y += 4.0;
            }
        }

        // Section 1: THREADS (open tabs).
        if cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Threads, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
                for tab in tabs.iter().take(6) {
                    if cur_y + row_h >= limit_y {
                        break;
                    }
                    let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                    let hovered = is_hover(opts.hover, r);
                    let bg = if tab.active {
                        pal.pill_active_bg
                    } else if hovered {
                        hover_bg
                    } else {
                        pal.sidebar_bg
                    };
                    if tab.active || hovered {
                        chrome::rounded_rect(rects, r, bg);
                    }
                    if tab.active {
                        chrome::fill(
                            rects,
                            PaneRect::new(r.x, r.y + 3.0, 2.0, (r.height - 6.0).max(1.0)),
                            pal.accent,
                        );
                    }
                    let dot = match (tab.has_unread, icons::style()) {
                        (true, _) => "\u{2022}",
                        (false, icons::IconStyle::Off) if tab.active => ">",
                        (false, icons::IconStyle::Off) => "-",
                        (false, style) => Icon::Thread.get(style),
                    };
                    let left = format!("{dot} {}", tab.title);
                    let right =
                        if tab.pane_count > 1 { format!("[{}]", tab.pane_count) } else { String::new() };
                    let (line, rcol) = split_row(&left, &right, max_chars);
                    let ty = text_y(cur_y, row_h);
                    let fg = if tab.active { pal.text_primary } else { pal.text_muted };
                    text.push(OverlayTextLine { x: (r.x + 8.0).round(), y: ty, text: line, fg, bg });
                    if let Some(col) = rcol {
                        text.push(OverlayTextLine {
                            x: (r.x + 8.0 + text_px(col, cell_w)).round(),
                            y: ty,
                            text: right,
                            fg: pal.text_faint(),
                            bg,
                        });
                    }
                    self.zones.push(HitZone { rect: r, hit: SidebarHit::SelectTab(tab.index) });
                    cur_y += row_h + 2.0;
                }
                cur_y += 10.0;
            } else {
                cur_y += 4.0;
            }
        }

        // Section 2: RECENT sessions for the active project.
        self.rebuild_recent_if_dirty();
        if !self.recent_rows.is_empty() && cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Recent, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
                let rows = std::mem::take(&mut self.recent_rows);
                for row in &rows {
                    if cur_y + row_h >= limit_y {
                        break;
                    }
                    let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                    let hovered = is_hover(opts.hover, r);
                    let bg = if hovered { hover_bg } else { pal.sidebar_bg };
                    if hovered {
                        chrome::rounded_rect(rects, r, bg);
                    }
                    let age = if row.updated > 0 {
                        sidebar_geom::short_age(opts.now_secs.saturating_sub(row.updated))
                    } else {
                        String::new()
                    };
                    let (line, rcol) = split_row(&row.label, &age, max_chars);
                    let ty = text_y(cur_y, row_h);
                    let fg = if hovered { pal.text_primary } else { pal.text_muted };
                    text.push(OverlayTextLine { x: (r.x + 8.0).round(), y: ty, text: line, fg, bg });
                    if let Some(col) = rcol {
                        text.push(OverlayTextLine {
                            x: (r.x + 8.0 + text_px(col, cell_w)).round(),
                            y: ty,
                            text: age,
                            fg: pal.text_faint(),
                            bg,
                        });
                    }
                    self.zones.push(HitZone {
                        rect: r,
                        hit: SidebarHit::ResumeSession(row.id.clone()),
                    });
                    cur_y += row_h + 1.0;
                }
                self.recent_rows = rows;
                cur_y += 10.0;
            } else {
                cur_y += 4.0;
            }
        }

        // Section 3: VIEWS (compact flat list).
        if cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Views, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
                let views = [
                    ("Sessions", InfoKind::Sessions, Icon::Sessions),
                    ("Tokens", InfoKind::Tokens, Icon::Tokens),
                    ("Skills", InfoKind::Skills, Icon::Skills),
                    ("Plugins", InfoKind::Plugins, Icon::Plugins),
                    ("Tasks", InfoKind::Tasks, Icon::Tasks),
                    ("Images", InfoKind::Graphics, Icon::Images),
                    ("Settings", InfoKind::Customize, Icon::Settings),
                    ("Shortcuts", InfoKind::Shortcuts, Icon::Shortcuts),
                ];
                for (label, kind, icon) in views {
                    if cur_y + row_h >= limit_y {
                        break;
                    }
                    let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                    let hovered = is_hover(opts.hover, r);
                    let bg = if hovered { hover_bg } else { pal.sidebar_bg };
                    if hovered {
                        chrome::rounded_rect(rects, r, bg);
                    }
                    text.push(OverlayTextLine {
                        x: (r.x + 8.0).round(),
                        y: text_y(cur_y, row_h),
                        text: icons::labeled(icon.prefix(), label, max_chars),
                        fg: if hovered { pal.text_primary } else { pal.text_muted },
                        bg,
                    });
                    self.zones.push(HitZone { rect: r, hit: SidebarHit::OpenView(kind) });
                    cur_y += row_h + 1.0;
                }
            }
        }

        // Bottom theme selector line pinned at the footer.
        let footer_r = PaneRect::new(pad_x, (ay + ah - row_h - 6.0).round(), inner_w, row_h);
        if st.bubbles {
            // Frutiger style hook: a few soft bubbles above the footer.
            let by = footer_r.y - 14.0;
            for (dx, dy, d, c) in [(0.70, 0.0, 14.0, st.glow), (0.84, -9.0, 9.0, st.primary_top), (0.93, 2.0, 6.0, st.glow)] {
                chrome::bubble(rects, footer_r.x + footer_r.width * dx, by + dy, d, c, 0.55);
            }
        }
        rects.push(OverlayRect {
            x: footer_r.x,
            y: footer_r.y,
            width: footer_r.width,
            height: 1.0,
            color: pal.border,
            alpha: 1.0,
        });
        text.push(OverlayTextLine {
            x: (footer_r.x + 4.0).round(),
            y: (footer_r.y + (row_h - cell_h) * 0.5).round().max(footer_r.y + 2.0),
            text: icons::labeled(Icon::Theme.prefix(), &format!("Theme: {theme_name}"), max_chars),
            fg: pal.text_muted,
            bg: pal.sidebar_bg,
        });
        self.zones.push(HitZone { rect: footer_r, hit: SidebarHit::CycleTheme });
    }

    /// Slim icon rail: expand chevron, new thread, section icons, settings at the bottom.
    #[allow(clippy::too_many_arguments)]
    fn build_rail(
        &mut self,
        ax: f32,
        ay: f32,
        aw: f32,
        ah: f32,
        cell_w: f32,
        cell_h: f32,
        opts: &SidebarOpts,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        let btn = (cell_h + 12.0).round().max(26.0).min((aw - 8.0).max(8.0));
        let bx = (ax + (aw - 1.0 - btn) * 0.5).round();
        let mut y = (ay + 10.0).round();
        let icon = |zones: &mut Vec<HitZone>,
                        rects: &mut Vec<OverlayRect>,
                        text: &mut Vec<OverlayTextLine>,
                        y: f32,
                        glyph: &str,
                        hit: SidebarHit,
                        primary: bool| {
            let r = PaneRect::new(bx, y, btn, btn);
            let hovered = is_hover(opts.hover, r);
            let bg = match (primary, hovered) {
                (true, _) => pal.pill_active_bg,
                (false, true) => pal.hover_on(pal.sidebar_bg),
                (false, false) => pal.sidebar_bg,
            };
            let border = if primary { pal.border_focus } else if hovered { pal.border } else { bg };
            chrome::rounded_outline(rects, r, border, bg);
            let chars = icons::cells(glyph);
            text.push(OverlayTextLine {
                x: (r.x + (btn - text_px(chars, cell_w)) * 0.5).round(),
                y: (r.y + (btn - cell_h) * 0.5).round(),
                text: glyph.to_string(),
                fg: if primary || hovered { pal.text_primary } else { pal.text_muted },
                bg,
            });
            zones.push(HitZone { rect: r, hit });
        };
        let step = btn + 6.0;
        let bottom = ay + ah - btn - 8.0;
        icon(&mut self.zones, rects, text, y, Icon::ExpandSidebar.glyph(), SidebarHit::ToggleCollapse, false);
        y += step;
        icon(&mut self.zones, rects, text, y, Icon::NewThread.glyph(), SidebarHit::NewSession, true);
        y += step + 8.0;
        for s in SidebarSection::ALL {
            if y + btn >= bottom - 6.0 {
                break;
            }
            icon(&mut self.zones, rects, text, y, section_icon(s).glyph(), SidebarHit::ExpandTo(s), false);
            y += step;
        }
        chrome::fill(rects, PaneRect::new(bx, (bottom - 5.0).round(), btn, 1.0), pal.border);
        icon(
            &mut self.zones,
            rects,
            text,
            bottom.round(),
            Icon::Settings.glyph(),
            SidebarHit::OpenView(InfoKind::Customize),
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::icons::IconStyle;
    use crate::workspace::theme::StudioProfile;

    fn build(w: f32, opts: &SidebarOpts) -> (SidebarLayout, Vec<OverlayTextLine>) {
        let pal = StudioProfile::default().palette();
        let mut sb = SidebarLayout { recent_dirty: false, ..Default::default() };
        sb.recent_gen = threads::generation();
        let tabs = [SidebarTabItem {
            index: 0,
            title: "Repo F:\\jcode+ (jcode+ = Alacritty fork hosting the jcode coding agent)",
            active: true,
            has_unread: false,
            pane_count: 2,
        }];
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        sb.build(PaneRect::new(0.0, 30.0, w, 700.0), 8.0, 16.0, &tabs, "T3", opts, &pal, &mut rects, &mut text);
        (sb, text)
    }

    #[test]
    fn wide_rows_use_width_with_ellipsis_and_right_column() {
        let opts = SidebarOpts::default();
        let (_, narrow) = build(192.0, &opts);
        let (_, wide) = build(420.0, &opts);
        let row = |t: &[OverlayTextLine]| t.iter().find(|l| l.text.contains(" Repo")).unwrap().text.clone();
        let (n, w) = (row(&narrow), row(&wide));
        assert!(n.ends_with(".."), "{n}");
        assert!(w.chars().count() > n.chars().count() + 15, "{w}");
        // Pane count goes right-aligned only once there is room.
        assert!(!narrow.iter().any(|l| l.text == "[2]"));
        assert!(wide.iter().any(|l| l.text == "[2]"));
    }

    #[test]
    fn headers_fold_and_hit_test() {
        let mut opts = SidebarOpts::default();
        let (sb, text) = build(220.0, &opts);
        assert!(text.iter().any(|l| l.text.ends_with(" Settings")));
        let hdr = sb.zones.iter().find(|z| z.hit == SidebarHit::ToggleSection(SidebarSection::Views)).unwrap();
        let (cx, cy) = (hdr.rect.x + 4.0, hdr.rect.y + 4.0);
        assert_eq!(sb.hit_test(cx, cy), Some(SidebarHit::ToggleSection(SidebarSection::Views)));
        opts.folded[3] = true;
        let (_, text) = build(220.0, &opts);
        assert!(!text.iter().any(|l| l.text.ends_with(" Settings")));
        assert!(text.iter().any(|l| l.text.ends_with("VIEWS")));
        assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::ToggleCollapse));
    }

    #[test]
    fn rail_renders_icons() {
        let (sb, text) = build(sidebar_geom::RAIL_W, &SidebarOpts::default());
        for s in SidebarSection::ALL {
            assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::ExpandTo(s)));
        }
        assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::ToggleCollapse));
        assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::OpenView(InfoKind::Customize)));
        assert!(!text.iter().any(|l| l.text.contains("Repo")));
        // Rail shows real icons, not the old P/T/R/V/S letters, in every icon style.
        for style in IconStyle::ALL {
            icons::set_style(style);
            let (_, text) = build(sidebar_geom::RAIL_W, &SidebarOpts::default());
            if style != IconStyle::Off {
                for s in SidebarSection::ALL {
                    let g = section_icon(s).get(style);
                    assert!(text.iter().any(|l| l.text == g), "{style:?} {s:?}");
                }
                assert!(!text.iter().any(|l| ["P", "T", "R", "V", "S"].contains(&l.text.as_str())));
            }
        }
        icons::set_style(IconStyle::Symbols);
    }

    #[test]
    fn icon_rows_fit_width_in_every_style() {
        for style in IconStyle::ALL {
            icons::set_style(style);
            let (_, text) = build(192.0, &SidebarOpts::default());
            let max = ((192.0f32 - 21.0 - 14.0) / 8.0).floor() as usize;
            for l in &text {
                assert!(icons::cells(&l.text) <= max + 2, "{style:?}: {}", l.text);
            }
            assert!(text.iter().any(|l| l.text.ends_with("New Thread")));
        }
        icons::set_style(IconStyle::Symbols);
    }

    #[test]
    fn split_row_right_aligns_when_wide() {
        let (l, c) = split_row("a long thread summary title", "2h", 30);
        assert_eq!(c, Some(28));
        assert!(l.chars().count() <= 27);
        let (l, c) = split_row("a long thread summary title", "2h", 12);
        assert_eq!(c, None);
        assert_eq!(l.chars().count(), 12);
    }
}
