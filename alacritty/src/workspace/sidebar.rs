//! Collapsible, resizable left studio sidebar: running agents, projects, one thread list (open
//! tabs, then the active project's past jcode sessions), usage, and quick views. Narrow widths
//! render a slim icon rail (see `sidebar_geom`).

use std::path::PathBuf;

use crate::display::{OverlayRect, OverlayTextLine};
use crate::event::EventProxy;
use crate::workspace::active_agents::{self, ActiveAgent};
use crate::workspace::chrome::{self, is_hover, text_px};
use crate::workspace::history::{self, HistoryHit, HistoryUi};
use crate::workspace::icons::{self, Icon};
use crate::workspace::info_pane::InfoKind;
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::projects::{self, ProjectHit, ProjectsView, SectionMetrics};
use crate::workspace::sidebar_geom::{self, SidebarSection};
use crate::workspace::theme::StudioPalette;
use crate::workspace::threads;
use crate::workspace::usage;

/// Content below this many pixels past the scroll viewport top is not laid out at all.
const VIRTUAL_H: f32 = 12_000.0;
/// Wheel notch = this many sidebar rows.
const WHEEL_ROWS: f32 = 3.0;
/// Gap between a section body and the next header.
const SECTION_GAP: f32 = 14.0;
/// Gap after a folded section header.
const FOLDED_GAP: f32 = 6.0;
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
    OpenView(InfoKind),
    SplitRight,
    SplitDown,
    Project(ProjectHit),
    /// Fold/unfold a section header.
    ToggleSection(SidebarSection),
    /// Chevron button: collapse to rail / expand.
    ToggleCollapse,
    /// Rail icon: expand the sidebar with this section unfolded.
    ExpandTo(SidebarSection),
    /// USAGE status line: refetch account usage now.
    RefreshUsage,
    /// ACTIVE row: show this jcode pane's tab and focus it.
    FocusAgent(PaneId),
    /// ACTIVE row button: interrupt the running turn.
    StopAgent(PaneId),
    /// ACTIVE row button: continue a stopped turn.
    ResumeAgent(PaneId),
    /// THREADS past-session row (expand, resume, copy, show all).
    History(HistoryHit),
}

/// Per-frame sidebar presentation options (cheap `Copy`, no allocation).
#[derive(Clone, Copy, Debug, Default)]
pub struct SidebarOpts {
    /// Folded flags indexed like `SidebarSection::ALL`.
    pub folded: [bool; SidebarSection::ALL.len()],
    /// Highlight the right-edge resize hairline.
    pub edge_active: bool,
    pub hover: Option<(f32, f32)>,
    /// Unix seconds, for session ages.
    pub now_secs: u64,
    /// The top bar shows its own `+ New thread`: hide the sidebar CTA / rail button.
    pub topbar_new_thread: bool,
    /// The status bar shows Settings: hide the VIEWS Settings row / rail button.
    pub statusbar_settings: bool,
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
pub struct SidebarLayout {
    pub bounds: PaneRect,
    zones: Vec<HitZone>,
    /// Window wake handle for background results (set by `sync_projects_view`).
    pub wake: Option<EventProxy>,
    /// Past-session rows are rebuilt only when the project or the thread index generation
    /// changes.
    recent_dirty: bool,
    /// `threads::generation()` the rows were built from.
    recent_gen: u64,
    /// PROJECTS section snapshot, set by `Workspace::sync_projects_view` each frame.
    pub projects: Option<ProjectsView>,
    /// Active project: past sessions are only listed when they ran in this folder.
    project_filter: Option<PathBuf>,
    /// USAGE snapshot, set by the workspace each frame (None hides the section).
    pub usage: Option<usage::Snapshot>,
    /// Rows derived from `usage`, rebuilt when its generation changes.
    usage_rows: Vec<usage::Row>,
    usage_gen: u64,
    /// ACTIVE section rows, set by the workspace each frame (empty hides the section).
    pub agents: Vec<ActiveAgent>,
    /// Past sessions under the open tabs in THREADS.
    pub history: HistoryUi,
    /// Session ids already open in a pane (set by the workspace each frame); their past-session
    /// rows are hidden so a thread is listed once.
    pub open_sessions: Vec<String>,
    /// Vertical scroll offset of the section list (px, clamped to the overflow).
    scroll: f32,
    /// Height of the scrollable section content laid out last frame.
    content_h: f32,
    /// Height of the scroll viewport last frame (between the CTA and the footer).
    view_h: f32,
    /// Row height last frame, for line-based wheel steps.
    line_px: f32,
}

impl Default for SidebarLayout {
    fn default() -> Self {
        Self {
            bounds: PaneRect::new(0.0, 0.0, 0.0, 0.0),
            zones: Vec::new(),
            wake: None,
            recent_dirty: true,
            recent_gen: 0,
            projects: None,
            project_filter: None,
            usage: None,
            usage_rows: Vec::new(),
            usage_gen: u64::MAX,
            agents: Vec::new(),
            history: HistoryUi::default(),
            open_sessions: Vec::new(),
            scroll: 0.0,
            content_h: 0.0,
            view_h: 0.0,
            line_px: 24.0,
        }
    }
}

/// Icon for a sidebar section (header prefix and rail button).
fn section_icon(s: SidebarSection) -> Icon {
    match s {
        SidebarSection::Projects => Icon::Project,
        SidebarSection::Threads => Icon::Thread,
        SidebarSection::Usage => Icon::Tokens,
        SidebarSection::Views => Icon::Views,
        SidebarSection::Active => Icon::Running,
    }
}

/// `left` ellipsized to fit `max` cells, plus `right` right-aligned when there is room.
pub(crate) fn split_row(left: &str, right: &str, max: usize) -> (String, Option<usize>) {
    let rlen = icons::cells(right);
    if !right.is_empty() && max >= AGE_MIN_CHARS {
        let room = max.saturating_sub(rlen + 1);
        (icons::clip_cells(left, room), Some(max - rlen))
    } else {
        (icons::clip_cells(left, max), None)
    }
}

/// Clamp a scroll offset to `[0, content - view]`.
pub(crate) fn clamp_scroll(scroll: f32, content_h: f32, view_h: f32) -> f32 {
    scroll.clamp(0.0, (content_h - view_h).max(0.0)).round()
}

/// Vertically clip `r` to `[top, bottom)`; false when nothing is left.
fn clip_rect(r: &mut PaneRect, top: f32, bottom: f32) -> bool {
    let y0 = r.y.max(top);
    let y1 = (r.y + r.height).min(bottom);
    r.y = y0;
    r.height = y1 - y0;
    r.height >= 0.5
}

/// Section header label color: softer than row titles, still readable (>= 3:1, falling back
/// toward `text_muted` on low-contrast themes).
pub(crate) fn header_fg(pal: &StudioPalette) -> crate::display::color::Rgb {
    for t in [0.18, 0.12, 0.06] {
        let c = chrome::mix(pal.text_muted, pal.sidebar_bg, t);
        if crate::workspace::theme::contrast(c, pal.sidebar_bg) >= 3.2 {
            return c;
        }
    }
    pal.text_muted
}

/// Row title color (idle): between muted and primary so titles stand out from subtitles.
pub(crate) fn title_fg(pal: &StudioPalette) -> crate::display::color::Rgb {
    chrome::mix(pal.text_muted, pal.text_primary, 0.55)
}

/// Scrollbar thumb `(x, width, top, height)` for a sidebar whose right edge is at `right`.
pub(crate) fn scrollbar_thumb(right: f32, view_top: f32, view_h: f32, content_h: f32, scroll: f32) -> (f32, f32, f32, f32) {
    let w = 3.0;
    let x = (right - 1.0 - w - 3.0).round();
    let h = (view_h * (view_h / content_h.max(1.0))).clamp(view_h.min(24.0), view_h).round();
    let max_scroll = (content_h - view_h).max(1.0);
    let top = (view_top + (view_h - h) * (scroll / max_scroll).clamp(0.0, 1.0)).round();
    (x, w, top, h)
}

impl SidebarLayout {
    pub fn hit_test(&self, px: f32, py: f32) -> Option<SidebarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit.clone())
    }

    /// Current scroll offset (px).
    #[cfg(test)]
    pub fn scroll(&self) -> f32 {
        self.scroll
    }

    /// Whether the section list overflows its viewport.
    #[cfg(test)]
    pub fn overflows(&self) -> bool {
        self.content_h > self.view_h + 0.5
    }

    /// Scroll by a wheel delta (positive y = towards the top, like winit). Line deltas move
    /// `WHEEL_ROWS` rows per notch, pixel deltas (touchpads) move 1:1. Returns true when the
    /// offset changed.
    pub fn wheel(&mut self, delta: winit::event::MouseScrollDelta) -> bool {
        let dy = match delta {
            winit::event::MouseScrollDelta::LineDelta(_, y) => y * WHEEL_ROWS * self.line_px,
            winit::event::MouseScrollDelta::PixelDelta(p) => p.y as f32,
        };
        self.scroll_by(-dy)
    }

    /// Move the offset by `dy` px (positive = reveal content further down).
    pub fn scroll_by(&mut self, dy: f32) -> bool {
        let next = clamp_scroll(self.scroll + dy, self.content_h, self.view_h);
        let changed = (next - self.scroll).abs() >= 0.5;
        self.scroll = next;
        changed
    }

    /// Group past sessions under the active project folder.
    pub fn set_project_filter(&mut self, dir: Option<PathBuf>) {
        self.project_filter = dir;
        self.recent_dirty = true;
    }

    /// Rebuild past-session rows from the shared thread index (no IO: `index()` clones an `Arc`
    /// and kicks a background rescan when stale; the scan bumps `generation()` and wakes us).
    fn rebuild_history_if_dirty(&mut self) {
        let index = threads::index();
        let generation = threads::generation();
        if !std::mem::take(&mut self.recent_dirty)
            && generation == self.recent_gen
            && !self.history.stale()
        {
            return;
        }
        self.history.rebuild(&index, self.project_filter.as_deref());
        self.recent_gen = generation;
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
        let h = (cell_h + 8.0).round();
        let r = PaneRect::new(pad_x, (*cur_y - 4.0).round(), inner_w, h);
        let hovered = is_hover(opts.hover, r);
        let bg = if hovered { pal.hover_on(pal.sidebar_bg) } else { pal.sidebar_bg };
        if hovered {
            chrome::rounded_rect(rects, r, bg);
        }
        let folded = opts.is_folded(s);
        let chevron = if folded { Icon::Folded.glyph() } else { Icon::Unfolded.glyph() };
        let fg = if hovered { pal.text_primary } else { header_fg(pal) };
        // The chevron is a hint, not content: one step fainter than the label.
        let chev_fg = if hovered { pal.text_muted } else { pal.text_faint() };
        text.push(OverlayTextLine { x: pad_x + 2.0, y: *cur_y, text: chevron.into(), fg: chev_fg, bg });
        let max = ((inner_w - 4.0) / cell_w).floor().max(4.0) as usize - 2;
        text.push(OverlayTextLine {
            x: (pad_x + 2.0 + text_px(2, cell_w)).round(),
            y: *cur_y,
            text: icons::labeled(section_icon(s).prefix(), s.label(), max),
            fg,
            bg,
        });
        self.zones.push(HitZone { rect: r, hit: SidebarHit::ToggleSection(s) });
        *cur_y += h + 2.0;
        !folded
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        area: PaneRect,
        cell_w: f32,
        cell_h: f32,
        tabs: &[SidebarTabItem<'_>],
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
        // Roomy rows: ~10px of air around each line of text.
        let row_h = (cell_h + 10.0).round().max(24.0);
        self.line_px = row_h;
        let mut cur_y = (ay + 10.0).round();
        let limit_y = (ay + ah - row_h - 12.0).round();
        let hover_bg = pal.hover_on(pal.sidebar_bg);
        let text_y = |y: f32, h: f32| (y + (h - cell_h) * 0.5).round().max(y + 1.0);

        // Primary CTA `+ New Thread`, only when the top bar is not already showing its own
        // `+ New thread` button (one control per action).
        let cta_h = (cell_h + 8.0).round().max(24.0);
        if !opts.topbar_new_thread && cur_y + cta_h < limit_y {
            let cta_rect = PaneRect::new(pad_x, cur_y, inner_w, cta_h);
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
            cur_y += cta_h + 10.0;
        }

        // Pinned footer: a quiet `<< Collapse` row that folds the sidebar to the icon rail.
        let foot_h = (cell_h + 8.0).round().max(24.0);
        let foot = PaneRect::new(pad_x, (ay + ah - foot_h - 6.0).round(), inner_w, foot_h);
        {
            let hovered = is_hover(opts.hover, foot);
            let bg = if hovered { hover_bg } else { pal.sidebar_bg };
            if hovered {
                chrome::rounded_rect(rects, foot, bg);
            }
            chrome::fill(rects, PaneRect::new(foot.x, foot.y - 4.0, foot.width, 1.0), pal.border);
            text.push(OverlayTextLine {
                x: (foot.x + 6.0).round(),
                y: text_y(foot.y, foot_h),
                text: icons::labeled(Icon::CollapseSidebar.glyph(), "Collapse", max_chars),
                fg: if hovered { pal.text_primary } else { pal.text_faint() },
                bg,
            });
            self.zones.push(HitZone { rect: foot, hit: SidebarHit::ToggleCollapse });
        }

        // Scrollable section list between the pinned CTA and the footer. Sections are laid out
        // in content space (as if scroll were 0, with no height limit), then shifted by the
        // scroll offset and clipped to the viewport; hit zones follow the same mapping.
        let view_top = cur_y;
        let view_bottom = (foot.y - 8.0).round().max(view_top);
        let view = PaneRect::new(ax, view_top, (aw - 1.0).max(0.0), view_bottom - view_top);
        let (r0, t0, z0) = (rects.len(), text.len(), self.zones.len());
        self.view_h = view.height;
        self.scroll = clamp_scroll(self.scroll, self.content_h, self.view_h);
        let scroll = self.scroll;
        let in_view = opts.hover.is_some_and(|(x, y)| view.contains(x, y));
        let content_hover = opts.hover.filter(|_| in_view).map(|(x, y)| (x, y + scroll));
        let sidebar_hovered = opts.hover.is_some_and(|(x, y)| area.contains(x, y));
        let opts = &SidebarOpts { hover: content_hover, ..*opts };
        if let Some(view) = self.projects.as_mut() {
            view.hover = content_hover;
        }
        let limit_y = view_top + VIRTUAL_H;
        cur_y += 4.0;

        // Section ACTIVE: jcode panes working / stopped, with Stop / Resume.
        if !self.agents.is_empty() && cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Active, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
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
                cur_y = active_agents::build_section(
                    &self.agents, &metrics, cur_y, opts.hover, pal, rects, text, &mut zones,
                );
                self.zones.extend(zones.into_iter().map(|(rect, hit)| HitZone { rect, hit }));
                cur_y += SECTION_GAP;
            } else {
                cur_y += FOLDED_GAP;
            }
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
                    // build_section ends with its own 10px gap.
                    cur_y = projects::build_section(&view, &metrics, cur_y, pal, rects, text, &mut zones)
                        + (SECTION_GAP - 10.0);
                    self.zones.extend(zones.into_iter().map(|(rect, hit)| HitZone { rect, hit }));
                    self.projects = Some(view);
                }
            } else {
                cur_y += FOLDED_GAP;
            }
        }

        // Section 1: THREADS, one list: open tabs, then the active project's past sessions
        // (grouped by day, expandable to prompts / replies) that are not open in a pane.
        self.rebuild_history_if_dirty();
        if cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Threads, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
                for tab in tabs {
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
                    let fg = if tab.active || hovered { pal.text_primary } else { title_fg(pal) };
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
                if !self.history.rows.is_empty() {
                    if !tabs.is_empty() {
                        cur_y += 4.0;
                    }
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
                    cur_y = history::build_section(
                        &self.history, &self.open_sessions, &metrics, cur_y, opts.now_secs,
                        opts.hover, self.wake.as_ref(), pal, rects, text, &mut zones,
                    );
                    self.zones.extend(zones.into_iter().map(|(rect, hit)| HitZone { rect, hit }));
                }
                cur_y += SECTION_GAP;
            } else {
                cur_y += FOLDED_GAP;
            }
        }

        // Section 2: USAGE (subscription limits per account, with reset countdowns).
        if self.usage.is_some() && cur_y + cell_h + 4.0 < limit_y {
            let open = self.header(
                SidebarSection::Usage, opts, pad_x, inner_w, &mut cur_y, cell_w, cell_h, pal,
                rects, text,
            );
            if open {
                cur_y = self.build_usage(pad_x, inner_w, cur_y, limit_y, row_h, cell_w, cell_h, max_chars, opts, pal, rects, text);
                cur_y += SECTION_GAP;
            } else {
                cur_y += FOLDED_GAP;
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
                // Settings already has a status bar button; list it here only without one.
                let views = views
                    .into_iter()
                    .filter(|(_, k, _)| !(opts.statusbar_settings && *k == InfoKind::Customize));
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
                        fg: if hovered { pal.text_primary } else { title_fg(pal) },
                        bg,
                    });
                    self.zones.push(HitZone { rect: r, hit: SidebarHit::OpenView(kind) });
                    cur_y += row_h + 2.0;
                }
            }
        }

        // Map the section list into the viewport.
        self.content_h = (cur_y - view_top).max(0.0);
        self.scroll = clamp_scroll(self.scroll, self.content_h, self.view_h);
        let scroll = self.scroll;
        let mut tail = rects.split_off(r0);
        tail.retain_mut(|r| {
            let mut pr = PaneRect::new(r.x, r.y - scroll, r.width, r.height);
            let keep = clip_rect(&mut pr, view_top, view_bottom);
            r.y = pr.y;
            r.height = pr.height;
            keep
        });
        rects.append(&mut tail);
        let mut tail = text.split_off(t0);
        // Text cannot be clipped mid-glyph: keep only lines fully inside the viewport.
        tail.retain_mut(|l| {
            l.y -= scroll;
            l.y >= view_top - 1.0 && l.y + cell_h <= view_bottom + 1.0
        });
        text.append(&mut tail);
        let mut zones = self.zones.split_off(z0);
        zones.retain_mut(|z| {
            z.rect.y -= scroll;
            clip_rect(&mut z.rect, view_top, view_bottom)
        });
        self.zones.append(&mut zones);

        // Overflow affordances: hairlines where content is cut off, plus a slim scrollbar thumb
        // that brightens while the pointer is over the sidebar.
        let max_scroll = (self.content_h - self.view_h).max(0.0);
        if max_scroll > 0.5 && view.height > 8.0 {
            if scroll > 0.5 {
                chrome::fill_a(rects, PaneRect::new(pad_x, view_top, inner_w, 1.0), pal.border, 0.9);
            }
            if scroll < max_scroll - 0.5 {
                chrome::fill_a(rects, PaneRect::new(pad_x, view_bottom - 1.0, inner_w, 1.0), pal.border, 0.9);
            }
            let (x, w, top, h) = scrollbar_thumb(ax + aw, view_top, view.height, self.content_h, scroll);
            let alpha = if sidebar_hovered { 0.55 } else { 0.28 };
            chrome::rounded_rect_r(rects, PaneRect::new(x, top, w, h), pal.text_muted, alpha, 1);
        }

        // Frutiger style hook: a few soft bubbles in the free space under the list.
        if st.bubbles && self.content_h - scroll < self.view_h - 36.0 {
            let by = (foot.y - 22.0).round();
            for (dx, dy, d, c) in [(0.70, 0.0, 14.0, st.glow), (0.84, -9.0, 9.0, st.primary_top), (0.93, 2.0, 6.0, st.glow)] {
                chrome::bubble(rects, pad_x + inner_w * dx, by + dy, d, c, 0.55);
            }
        }
    }

    /// USAGE body: account headers, limit rows with a fill bar and reset countdown, and a
    /// clickable "updated ... ago" status line. Returns the new `cur_y`.
    #[allow(clippy::too_many_arguments)]
    fn build_usage(
        &mut self,
        pad_x: f32,
        inner_w: f32,
        mut cur_y: f32,
        limit_y: f32,
        row_h: f32,
        cell_w: f32,
        cell_h: f32,
        max_chars: usize,
        opts: &SidebarOpts,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) -> f32 {
        let Some(snap) = self.usage.clone() else { return cur_y };
        if snap.generation != self.usage_gen {
            self.usage_gen = snap.generation;
            self.usage_rows = snap.report.as_deref().map(usage::rows).unwrap_or_default();
        }
        let now = opts.now_secs as i64;
        let x = (pad_x + 8.0).round();
        let text_y = |y: f32, h: f32| (y + (h - cell_h) * 0.5).round().max(y + 1.0);
        let bar_h = 3.0;
        let limit_h = (row_h + bar_h + 1.0).round();
        for row in &self.usage_rows {
            match row {
                usage::Row::Provider { name, right } => {
                    if cur_y + row_h >= limit_y {
                        break;
                    }
                    cur_y += 2.0;
                    let right = right.clone().unwrap_or_default();
                    let rlen = icons::cells(&right);
                    let room = if rlen > 0 { max_chars.saturating_sub(rlen + 1) } else { max_chars };
                    let ty = text_y(cur_y, row_h);
                    text.push(OverlayTextLine {
                        x,
                        y: ty,
                        text: icons::clip_cells(name, room.max(4)),
                        fg: pal.text_primary,
                        bg: pal.sidebar_bg,
                    });
                    if rlen > 0 && room >= 6 {
                        text.push(OverlayTextLine {
                            x: (x + text_px(max_chars - rlen, cell_w)).round(),
                            y: ty,
                            text: right,
                            fg: pal.text_faint(),
                            bg: pal.sidebar_bg,
                        });
                    }
                    cur_y += row_h;
                },
                usage::Row::Note(note) => {
                    if cur_y + row_h >= limit_y {
                        break;
                    }
                    text.push(OverlayTextLine {
                        x: (x + text_px(1, cell_w)).round(),
                        y: text_y(cur_y, row_h),
                        text: icons::clip_cells(note, max_chars.saturating_sub(1)),
                        fg: pal.warning,
                        bg: pal.sidebar_bg,
                    });
                    cur_y += row_h;
                },
                usage::Row::Limit { label, pct, resets_unix, reset_in } => {
                    if cur_y + limit_h >= limit_y {
                        break;
                    }
                    let reset = match resets_unix {
                        Some(at) => Some(usage::fmt_countdown(at - now)),
                        None => reset_in.clone(),
                    };
                    let pct_s = format!("{:.0}%", pct.clamp(0.0, 999.0));
                    // Right column: "84% · 5d 3h", dropping the reset first when narrow.
                    let full = match &reset {
                        Some(r) => format!("{pct_s} \u{00b7} {r}"),
                        None => pct_s.clone(),
                    };
                    let indent = 1;
                    let avail = max_chars.saturating_sub(indent);
                    let right = if icons::cells(&full) + 5 <= avail { full } else { pct_s };
                    let rlen = icons::cells(&right);
                    let left = icons::clip_cells(label, avail.saturating_sub(rlen + 1).max(1));
                    let ty = (cur_y + 1.0).round();
                    let lx = (x + text_px(indent, cell_w)).round();
                    let fg = pal.text_muted;
                    text.push(OverlayTextLine { x: lx, y: ty, text: left, fg, bg: pal.sidebar_bg });
                    let col = match usage::level(*pct) {
                        usage::Level::Ok => pal.accent,
                        usage::Level::High => pal.warning,
                        usage::Level::Critical => pal.danger,
                    };
                    let rfg = if usage::level(*pct) == usage::Level::Ok { pal.text_faint() } else { col };
                    text.push(OverlayTextLine {
                        x: (lx + text_px(avail - rlen, cell_w)).round(),
                        y: ty,
                        text: right,
                        fg: rfg,
                        bg: pal.sidebar_bg,
                    });
                    // Fill bar under the text.
                    let bw = (text_px(avail, cell_w)).max(10.0);
                    let by = (cur_y + cell_h + 3.0).round();
                    rects.push(OverlayRect { x: lx, y: by, width: bw, height: bar_h, color: pal.border, alpha: 1.0 });
                    let fill = (bw * (pct / 100.0).clamp(0.0, 1.0)).round();
                    if fill >= 1.0 {
                        rects.push(OverlayRect { x: lx, y: by, width: fill, height: bar_h, color: col, alpha: 1.0 });
                    }
                    cur_y += limit_h + 2.0;
                },
            }
        }

        // Status / refresh line.
        if cur_y + row_h < limit_y {
            let status = if snap.loading {
                "Loading usage\u{2026}".to_string()
            } else if snap.report.is_none() {
                match &snap.error {
                    Some(e) => format!("Usage unavailable: {e}"),
                    None => "No usage yet".to_string(),
                }
            } else if self.usage_rows.is_empty() {
                "No accounts with limits \u{00b7} jcode login".to_string()
            } else {
                let age = sidebar_geom::short_age(opts.now_secs.saturating_sub(snap.fetched_unix));
                let age = if age == "now" { "just now".to_string() } else { format!("{age} ago") };
                match &snap.error {
                    Some(_) => format!("Updated {age} \u{00b7} refresh failed"),
                    None => format!("Updated {age} \u{00b7} refresh"),
                }
            };
            let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
            let hovered = is_hover(opts.hover, r);
            let bg = if hovered { pal.hover_on(pal.sidebar_bg) } else { pal.sidebar_bg };
            if hovered {
                chrome::rounded_rect(rects, r, bg);
            }
            text.push(OverlayTextLine {
                x,
                y: text_y(cur_y, row_h),
                text: icons::clip_cells(&status, max_chars),
                fg: if hovered { pal.text_primary } else { pal.text_faint() },
                bg,
            });
            self.zones.push(HitZone { rect: r, hit: SidebarHit::RefreshUsage });
            cur_y += row_h;
        }
        cur_y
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
        if !opts.topbar_new_thread {
            icon(&mut self.zones, rects, text, y, Icon::NewThread.glyph(), SidebarHit::NewSession, true);
            y += step;
        }
        y += 8.0;
        for s in SidebarSection::ALL {
            if s == SidebarSection::Active && self.agents.is_empty() {
                continue;
            }
            if y + btn >= bottom - 6.0 {
                break;
            }
            icon(&mut self.zones, rects, text, y, section_icon(s).glyph(), SidebarHit::ExpandTo(s), false);
            y += step;
        }
        if opts.statusbar_settings {
            return;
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
        sb.build(PaneRect::new(0.0, 30.0, w, 700.0), 8.0, 16.0, &tabs, opts, &pal, &mut rects, &mut text);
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
        let views = SidebarSection::ALL.iter().position(|s| *s == SidebarSection::Views).unwrap();
        opts.folded[views] = true;
        let (_, text) = build(220.0, &opts);
        assert!(!text.iter().any(|l| l.text.ends_with(" Settings")));
        assert!(text.iter().any(|l| l.text.ends_with("VIEWS")));
        assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::ToggleCollapse));
    }

    #[test]
    fn controls_shown_elsewhere_are_not_duplicated() {
        let has_hit = |sb: &SidebarLayout, h: &SidebarHit| sb.zones.iter().any(|z| z.hit == *h);
        let settings = SidebarHit::OpenView(InfoKind::Customize);
        // Bare window (no top bar / status bar): the sidebar carries New Thread and Settings.
        let (sb, text) = build(220.0, &SidebarOpts::default());
        assert!(has_hit(&sb, &SidebarHit::NewSession) && has_hit(&sb, &settings));
        assert!(text.iter().any(|l| l.text.ends_with("Collapse")));
        assert!(!text.iter().any(|l| l.text.contains("Theme:")));
        // With the top bar's `+ New thread` and the status bar's Settings: neither repeats here,
        // and the collapse control lives in the footer.
        let opts = SidebarOpts { topbar_new_thread: true, statusbar_settings: true, ..Default::default() };
        for w in [220.0, sidebar_geom::RAIL_W] {
            let (sb, text) = build(w, &opts);
            assert!(!has_hit(&sb, &SidebarHit::NewSession), "{w}");
            assert!(!has_hit(&sb, &settings), "{w}");
            assert!(has_hit(&sb, &SidebarHit::ToggleCollapse), "{w}");
            assert!(!text.iter().any(|l| l.text.ends_with("New Thread")));
        }
        let (sb, _) = build(220.0, &opts);
        let foot = sb.zones.iter().find(|z| z.hit == SidebarHit::ToggleCollapse).unwrap().rect;
        assert!(foot.y > 600.0, "collapse is pinned at the bottom: {}", foot.y);
        assert!(has_hit(&sb, &SidebarHit::OpenView(InfoKind::Shortcuts)));
    }

    #[test]
    fn rail_renders_icons() {
        let (sb, text) = build(sidebar_geom::RAIL_W, &SidebarOpts::default());
        for s in SidebarSection::ALL {
            if s == SidebarSection::Active {
                continue;
            }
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
                for s in SidebarSection::ALL.into_iter().filter(|s| *s != SidebarSection::Active) {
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
    fn usage_section_shows_limits_bars_and_countdowns() {
        let pal = StudioProfile::default().palette();
        let mut sb = SidebarLayout { recent_dirty: false, ..Default::default() };
        sb.recent_gen = threads::generation();
        let report = usage::UsageReport {
            providers: vec![usage::ProviderUsage {
                provider_name: "OpenAI - fox".into(),
                limits: vec![
                    usage::Limit {
                        name: "5-hour window".into(),
                        usage_percent: 20.0,
                        resets_at: Some("1970-01-01T02:00:00Z".into()),
                        reset_in: None,
                    },
                    usage::Limit {
                        name: "7-day window".into(),
                        usage_percent: 95.0,
                        resets_at: Some("1970-01-03T00:00:00Z".into()),
                        reset_in: None,
                    },
                ],
                extra_info: vec![("Plan".into(), "plus".into())],
                error: None,
            }],
        };
        sb.usage = Some(usage::Snapshot {
            report: Some(std::sync::Arc::new(report)),
            fetched_unix: 3600 - 120,
            error: None,
            loading: false,
            generation: 7,
        });
        let opts = SidebarOpts { now_secs: 3600, ..Default::default() };
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        sb.build(PaneRect::new(0.0, 0.0, 320.0, 1200.0), 8.0, 16.0, &[], &opts, &pal, &mut rects, &mut text);
        let has = |s: &str| text.iter().any(|l| l.text.contains(s));
        assert!(has("USAGE"));
        assert!(has("OpenAI - fox") && has("plus"));
        assert!(has("20% \u{00b7} 1h 00m"), "{:?}", text.iter().map(|l| &l.text).collect::<Vec<_>>());
        assert!(has("95% \u{00b7} 1d 23h"));
        assert!(has("Updated 2m ago"));
        // Critical limit draws a danger-colored fill bar.
        assert!(rects.iter().any(|r| r.color == pal.danger && r.height == 3.0));
        assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::RefreshUsage));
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

    fn build_tabs(sb: &mut SidebarLayout, n: usize, h: f32, hover: Option<(f32, f32)>) -> (Vec<OverlayRect>, Vec<OverlayTextLine>) {
        let pal = StudioProfile::default().palette();
        let titles: Vec<String> = (0..n).map(|i| format!("thread {i:02}")).collect();
        let tabs: Vec<_> = titles
            .iter()
            .enumerate()
            .map(|(i, t)| SidebarTabItem { index: i, title: t, active: i == 0, has_unread: false, pane_count: 1 })
            .collect();
        let opts = SidebarOpts { hover, ..Default::default() };
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        sb.build(PaneRect::new(0.0, 30.0, 240.0, h), 8.0, 16.0, &tabs, &opts, &pal, &mut rects, &mut text);
        (rects, text)
    }

    fn fresh() -> SidebarLayout {
        let mut sb = SidebarLayout { recent_dirty: false, ..Default::default() };
        sb.recent_gen = threads::generation();
        sb
    }

    fn tab_at(sb: &SidebarLayout, x: f32, y: f32) -> Option<usize> {
        match sb.hit_test(x, y) {
            Some(SidebarHit::SelectTab(i)) => Some(i),
            _ => None,
        }
    }

    #[test]
    fn overflowing_list_scrolls_with_wheel_and_clamps() {
        use winit::dpi::PhysicalPosition;
        use winit::event::MouseScrollDelta;
        let mut sb = fresh();
        let (_, text) = build_tabs(&mut sb, 40, 500.0, None);
        assert!(sb.overflows());
        // All rows are laid out (no 6-row cap) but the overflow is clipped away.
        assert!(text.iter().any(|l| l.text.contains("thread 00")));
        assert!(!text.iter().any(|l| l.text.contains("thread 39")));
        let first = sb.zones.iter().find(|z| matches!(z.hit, SidebarHit::SelectTab(_))).unwrap().rect;
        let (px, py) = (first.x + 20.0, first.y + first.height / 2.0);
        assert_eq!(tab_at(&sb, px, py), Some(0));

        // One wheel notch down scrolls three rows.
        assert!(sb.wheel(MouseScrollDelta::LineDelta(0.0, -1.0)));
        assert_eq!(sb.scroll(), (3.0 * sb.line_px).round());
        let (_, text) = build_tabs(&mut sb, 40, 500.0, None);
        let under = tab_at(&sb, px, py).expect("a thread row under the pointer");
        assert!(under >= 2, "hit-test follows the scroll offset: {under}");
        assert!(!text.iter().any(|l| l.text.contains("thread 00")));

        // Touchpad pixel deltas move 1:1; scrolling far past the end clamps.
        let before = sb.scroll();
        assert!(sb.wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -10.0))));
        assert_eq!(sb.scroll(), before + 10.0);
        sb.wheel(MouseScrollDelta::LineDelta(0.0, -500.0));
        let max = sb.scroll();
        assert!(!sb.wheel(MouseScrollDelta::LineDelta(0.0, -1.0)), "clamped at the bottom");
        let (_, text) = build_tabs(&mut sb, 40, 500.0, None);
        assert_eq!(sb.scroll(), max);
        assert!(text.iter().any(|l| l.text.ends_with(" Shortcuts")), "bottom of the list reachable");
        sb.wheel(MouseScrollDelta::LineDelta(0.0, 500.0));
        assert_eq!(sb.scroll(), 0.0);
    }

    #[test]
    fn clipped_content_stays_inside_viewport_and_pinned_chrome_is_kept() {
        let mut sb = fresh();
        build_tabs(&mut sb, 40, 500.0, None);
        sb.scroll_by(57.0);
        let (rects, text) = build_tabs(&mut sb, 40, 500.0, Some((100.0, 300.0)));
        let cta = sb.zones.iter().find(|z| z.hit == SidebarHit::NewSession).unwrap().rect;
        let bottom = 30.0 + 500.0 - 8.0;
        for z in &sb.zones {
            if matches!(z.hit, SidebarHit::NewSession | SidebarHit::ToggleCollapse) {
                continue;
            }
            assert!(z.rect.y >= cta.y + cta.height, "{:?}", z.hit);
            assert!(z.rect.y + z.rect.height <= bottom, "{:?}", z.hit);
        }
        for l in &text {
            if l.text.contains("thread") {
                assert!(l.y >= cta.y + cta.height && l.y + 16.0 <= bottom, "{}", l.text);
            }
        }
        assert!(text.iter().any(|l| l.text.ends_with("New Thread")));
        // Theme lives in the status bar / Settings only: no duplicate sidebar footer.
        assert!(!text.iter().any(|l| l.text.contains("Theme:")));
        // Slim scrollbar thumb at the right edge.
        assert!(rects.iter().any(|r| r.width == 3.0 && r.x > 220.0));
    }

    #[test]
    fn short_list_does_not_scroll() {
        use winit::event::MouseScrollDelta;
        let mut sb = fresh();
        let (rects, _) = build_tabs(&mut sb, 2, 900.0, None);
        assert!(!sb.overflows());
        assert!(!sb.wheel(MouseScrollDelta::LineDelta(0.0, -3.0)));
        assert_eq!(sb.scroll(), 0.0);
        assert!(!rects.iter().any(|r| r.width == 3.0 && r.x > 220.0));
    }

    #[test]
    fn threads_is_one_list_of_open_tabs_then_past_sessions() {
        use crate::workspace::history::{HistoryHit, SessionRow};
        let mut sb = fresh();
        let now = 10 * 86_400;
        sb.history.rows = vec![
            SessionRow { id: "s_open".into(), title: "already open session".into(), updated: now - 60 },
            SessionRow { id: "s_past".into(), title: "past session".into(), updated: now - 120 },
        ];
        sb.open_sessions = vec!["s_open".into()];
        let pal = StudioProfile::default().palette();
        let tabs = [SidebarTabItem { index: 0, title: "open tab", active: true, has_unread: false, pane_count: 1 }];
        let opts = SidebarOpts { now_secs: now, ..Default::default() };
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        sb.build(PaneRect::new(0.0, 0.0, 300.0, 900.0), 8.0, 16.0, &tabs, &opts, &pal, &mut rects, &mut text);
        let y_of = |s: &str| text.iter().find(|l| l.text.contains(s)).map(|l| l.y);
        // Only one session list header: no RECENT / HISTORY duplicates.
        for gone in ["RECENT", "HISTORY"] {
            assert!(y_of(gone).is_none(), "{gone}");
        }
        let (hdr, tab, past) = (y_of("THREADS").unwrap(), y_of("open tab").unwrap(), y_of("past session").unwrap());
        assert!(hdr < tab && tab < past);
        // A session open in a pane is listed once (as its tab), not again as a past session.
        assert!(y_of("already open").is_none());
        assert!(sb.zones.iter().any(|z| z.hit == SidebarHit::History(HistoryHit::Toggle("s_past".into()))));
        // Past sessions come before the next section.
        assert!(past < y_of("VIEWS").unwrap());
        // Folding THREADS hides both tabs and past sessions.
        let mut opts = opts;
        let i = SidebarSection::ALL.iter().position(|s| *s == SidebarSection::Threads).unwrap();
        opts.folded[i] = true;
        let (mut rects, mut text) = (Vec::new(), Vec::new());
        sb.build(PaneRect::new(0.0, 0.0, 300.0, 900.0), 8.0, 16.0, &tabs, &opts, &pal, &mut rects, &mut text);
        assert!(!text.iter().any(|l| l.text.contains("open tab") || l.text.contains("past session")));
    }

    #[test]
    fn scrollbar_thumb_geometry() {
        let (x, w, top, h) = scrollbar_thumb(240.0, 100.0, 400.0, 800.0, 0.0);
        assert_eq!((x, w, top, h), (233.0, 3.0, 100.0, 200.0));
        let (_, _, top, h) = scrollbar_thumb(240.0, 100.0, 400.0, 800.0, 400.0);
        assert_eq!(top + h, 500.0);
        let (_, _, _, h) = scrollbar_thumb(240.0, 100.0, 400.0, 100_000.0, 0.0);
        assert_eq!(h, 24.0);
        assert_eq!(clamp_scroll(-5.0, 800.0, 400.0), 0.0);
        assert_eq!(clamp_scroll(900.0, 800.0, 400.0), 400.0);
        assert_eq!(clamp_scroll(50.0, 300.0, 400.0), 0.0);
    }

    #[test]
    fn hierarchy_colors_are_readable_in_every_theme_and_style() {
        use crate::workspace::theme::{contrast, StudioThemeId, UiStyle};
        for theme in StudioThemeId::ALL {
            for ui_style in UiStyle::ALL {
                let pal = StudioProfile { theme, ui_style, ..Default::default() }.palette();
                let bg = pal.sidebar_bg;
                let (hdr, title, sub) = (header_fg(&pal), title_fg(&pal), pal.text_faint());
                let name = format!("{theme:?}/{ui_style:?}");
                assert!(contrast(title, bg) >= 4.5, "{name} title {}", contrast(title, bg));
                assert!(contrast(hdr, bg) >= contrast(pal.text_muted, bg).min(3.0), "{name} header {}", contrast(hdr, bg));
                assert!(contrast(title, bg) > contrast(hdr, bg), "{name}");
                assert!(contrast(hdr, bg) >= contrast(sub, bg) - 0.05, "{name}");
            }
        }
    }
}
