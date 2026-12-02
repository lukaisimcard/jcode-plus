//! Sidebar geometry and interaction state: drag-resize, snap to icon rail, collapse/expand
//! animation, and persisted fold state. Pure logic (no rendering) so it is easy to test.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::display::SizeInfo;
use crate::workspace::Workspace;
use crate::workspace::sidebar::{SidebarHit, SidebarOpts};
use crate::workspace::theme::StudioProfile;

/// Width of the collapsed icon rail.
pub const RAIL_W: f32 = 44.0;
/// Narrowest expanded sidebar.
pub const MIN_W: f32 = 150.0;
/// Dragging narrower than this snaps to the icon rail.
pub const SNAP_W: f32 = 110.0;
/// Widest sidebar as a fraction of the window width.
pub const MAX_FRAC: f32 = 0.5;
/// Half-width of the grab zone around the sidebar's right edge (6px total).
pub const EDGE_GRAB: f32 = 3.0;
/// Below this rendered width the sidebar draws the icon rail instead of full rows.
pub const RAIL_RENDER_MAX: f32 = 120.0;
/// Windows narrower than this never show the sidebar.
pub const MIN_WINDOW_W: f32 = 420.0;

const ANIM: Duration = Duration::from_millis(120);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Minimum spacing between PTY resizes while the sidebar is being dragged or animated.
pub const PTY_THROTTLE: Duration = Duration::from_millis(50);

/// Sidebar sections (fold keys and rail icons).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarSection {
    Projects,
    /// Open tabs, then the active project's past sessions (expandable to prompts / replies).
    Threads,
    Usage,
    Views,
    /// jcode panes working / stopped in this window.
    Active,
}

impl SidebarSection {
    pub const ALL: [SidebarSection; 5] =
        [Self::Projects, Self::Threads, Self::Views, Self::Usage, Self::Active];

    pub fn key(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Threads => "threads",
            Self::Usage => "usage",
            Self::Views => "views",
            Self::Active => "active",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Projects => "PROJECTS",
            Self::Threads => "THREADS",
            Self::Usage => "USAGE",
            Self::Views => "VIEWS",
            Self::Active => "ACTIVE",
        }
    }
}

pub fn is_folded(profile: &StudioProfile, s: SidebarSection) -> bool {
    profile.sidebar_folded.iter().any(|k| k == s.key())
}

/// Flip a section's fold state; returns the new folded value.
pub fn toggle_fold(profile: &mut StudioProfile, s: SidebarSection) -> bool {
    if let Some(i) = profile.sidebar_folded.iter().position(|k| k == s.key()) {
        profile.sidebar_folded.remove(i);
        false
    } else {
        profile.sidebar_folded.push(s.key().to_string());
        true
    }
}

pub fn set_folded(profile: &mut StudioProfile, s: SidebarSection, folded: bool) {
    if is_folded(profile, s) != folded {
        toggle_fold(profile, s);
    }
}

/// Clamp an expanded width to `[MIN_W, MAX_FRAC * window]`.
pub fn clamp_width(w: f32, win_w: f32) -> f32 {
    let max = (win_w * MAX_FRAC).max(MIN_W);
    w.clamp(MIN_W, max).round()
}

/// Map a raw dragged width to `(collapsed, expanded_width)`.
pub fn drag_target(raw: f32, win_w: f32) -> (bool, f32) {
    if raw < SNAP_W { (true, MIN_W) } else { (false, clamp_width(raw, win_w)) }
}

/// Resting (non-animated) sidebar width for a profile.
pub fn target_width(profile: &StudioProfile, win_w: f32) -> f32 {
    if !profile.show_sidebar || win_w <= MIN_WINDOW_W {
        0.0
    } else if profile.sidebar_collapsed {
        RAIL_W
    } else {
        clamp_width(profile.sidebar_width_px, win_w)
    }
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Compact relative age: `now`, `5m`, `2h`, `3d`, `6w`.
pub fn short_age(secs: u64) -> String {
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        86_400..=1_209_599 => format!("{}d", secs / 86_400),
        _ => format!("{}w", secs / 604_800),
    }
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    start_x: f32,
    start_w: f32,
    /// Expanded width before the drag (restored when the drag ends collapsed).
    orig_width: f32,
    moved: bool,
}

#[derive(Clone, Copy, Debug)]
struct Anim {
    from: f32,
    to: f32,
    start: Instant,
}

/// Per-window sidebar interaction state.
#[derive(Debug, Default)]
pub struct SidebarUi {
    drag: Option<Drag>,
    anim: Option<Anim>,
    /// Animated width override for the current frame (set by `tick`).
    cur_w: Option<f32>,
    last_edge_press: Option<Instant>,
    /// Cursor is over the resize grab zone.
    pub edge_hover: bool,
    cursor_change: Option<bool>,
    pub last_pty_resize: Option<Instant>,
}

impl SidebarUi {
    /// Width to lay out this frame.
    pub fn width(&self, profile: &StudioProfile, win_w: f32) -> f32 {
        let target = target_width(profile, win_w);
        if target <= 0.0 { 0.0 } else { self.cur_w.unwrap_or(target).round() }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    #[cfg(test)]
    pub fn animating(&self) -> bool {
        self.anim.is_some()
    }

    /// Dragging or animating: PTY resizes are throttled.
    pub fn resizing(&self) -> bool {
        self.drag.is_some() || self.anim.is_some()
    }

    /// Whether a window pixel is inside the right-edge grab zone of a sidebar of width `w`
    /// spanning `[top, bottom)` vertically.
    pub fn in_edge(w: f32, top: f32, bottom: f32, px: f32, py: f32) -> bool {
        w > 0.0 && py >= top && py < bottom && (px - w).abs() <= EDGE_GRAB
    }

    /// Advance the animation; returns true while still animating.
    pub fn tick(&mut self, now: Instant) -> bool {
        let Some(a) = self.anim else {
            self.cur_w = None;
            return false;
        };
        let t = now.saturating_duration_since(a.start).as_secs_f32() / ANIM.as_secs_f32();
        if t >= 1.0 {
            self.anim = None;
            self.cur_w = None;
            return false;
        }
        self.cur_w = Some(a.from + (a.to - a.from) * ease_out_cubic(t));
        true
    }

    fn start_anim(&mut self, from: f32, to: f32, now: Instant) {
        if (from - to).abs() < 1.0 || from <= 0.0 {
            self.anim = None;
            self.cur_w = None;
            return;
        }
        self.anim = Some(Anim { from, to, start: now });
        self.cur_w = Some(from);
    }

    /// Animate between the rail and the last expanded width.
    pub fn set_collapsed(&mut self, profile: &mut StudioProfile, collapsed: bool, win_w: f32, now: Instant) {
        if profile.sidebar_collapsed == collapsed {
            return;
        }
        let from = self.width(profile, win_w);
        profile.sidebar_collapsed = collapsed;
        let to = target_width(profile, win_w);
        self.start_anim(from, to, now);
    }

    pub fn toggle_collapsed(&mut self, profile: &mut StudioProfile, win_w: f32, now: Instant) {
        let c = !profile.sidebar_collapsed;
        self.set_collapsed(profile, c, win_w, now);
    }

    /// Mouse press on the grab zone. Returns true when it was a double-click (collapse toggled).
    pub fn press_edge(&mut self, profile: &mut StudioProfile, px: f32, win_w: f32, now: Instant) -> bool {
        if self.last_edge_press.is_some_and(|t| now.saturating_duration_since(t) <= DOUBLE_CLICK) {
            self.last_edge_press = None;
            self.drag = None;
            self.toggle_collapsed(profile, win_w, now);
            return true;
        }
        self.last_edge_press = Some(now);
        self.anim = None;
        self.cur_w = None;
        self.drag = Some(Drag {
            start_x: px,
            start_w: self.width(profile, win_w),
            orig_width: profile.sidebar_width_px,
            moved: false,
        });
        false
    }

    /// Drag motion; returns true when the layout changed.
    pub fn drag_to(&mut self, profile: &mut StudioProfile, px: f32, win_w: f32) -> bool {
        let Some(d) = self.drag.as_mut() else { return false };
        let raw = d.start_w + (px - d.start_x);
        if !d.moved && (px - d.start_x).abs() < 2.0 {
            return false;
        }
        d.moved = true;
        let (collapsed, w) = drag_target(raw, win_w);
        let new_w = if collapsed { d.orig_width } else { w };
        let changed = profile.sidebar_collapsed != collapsed || profile.sidebar_width_px != new_w;
        profile.sidebar_collapsed = collapsed;
        profile.sidebar_width_px = new_w;
        changed
    }

    /// Mouse release; returns true when the drag changed geometry (caller persists).
    pub fn release(&mut self) -> bool {
        self.drag.take().is_some_and(|d| d.moved)
    }

    /// Update hover; records a cursor-icon transition for the window to apply.
    pub fn set_edge_hover(&mut self, on: bool) -> bool {
        let on = on || self.drag.is_some();
        if on == self.edge_hover {
            return false;
        }
        self.edge_hover = on;
        self.cursor_change = Some(on);
        true
    }

    /// Pending cursor change: `Some(true)` = show EW resize cursor, `Some(false)` = restore.
    pub fn take_cursor_change(&mut self) -> Option<bool> {
        self.cursor_change.take()
    }
}

/// Persist sidebar geometry/fold state to studio.toml off the UI thread, merging into the
/// on-disk profile so unrelated fields edited elsewhere are kept.
pub fn persist(profile: &StudioProfile) {
    let width = profile.sidebar_width_px;
    let collapsed = profile.sidebar_collapsed;
    let folded = profile.sidebar_folded.clone();
    std::thread::spawn(move || {
        let mut on_disk = StudioProfile::load_or_default();
        on_disk.sidebar_width_px = width;
        on_disk.sidebar_collapsed = collapsed;
        on_disk.sidebar_folded = folded;
        let _ = on_disk.save();
    });
}

/// Whether the sidebar is currently showing its USAGE limits: visible, expanded past the icon
/// rail, and the section not folded. Other surfaces (harness Details panel) skip their copy then.
pub fn usage_in_sidebar(visible: bool, width: f32, usage_folded: bool) -> bool {
    visible && width >= RAIL_RENDER_MAX && !usage_folded
}

impl Workspace {
    /// The sidebar shows USAGE limits right now (see [`usage_in_sidebar`]).
    pub(super) fn sidebar_shows_usage(&self) -> bool {
        let visible = self.profile.show_sidebar && !self.is_stock_single_terminal();
        usage_in_sidebar(visible, self.sidebar.bounds.width, is_folded(&self.profile, SidebarSection::Usage))
    }

    /// Whether a window pixel is on the sidebar's right-edge resize grab zone.
    fn sidebar_edge_hit(&self, px: f32, py: f32, ws: &SizeInfo) -> bool {
        if !self.profile.show_sidebar || self.is_stock_single_terminal() {
            return false;
        }
        let r = self.sidebar_rect(ws);
        SidebarUi::in_edge(r.width, r.y, r.y + r.height, px, py)
    }

    /// Left press: start a resize drag (or double-click toggle). True when consumed.
    pub fn sidebar_press(&mut self, px: f32, py: f32, ws: &SizeInfo) -> bool {
        if !self.sidebar_edge_hit(px, py, ws) {
            return false;
        }
        if self.sidebar_ui.press_edge(&mut self.profile, px, ws.width(), Instant::now()) {
            persist(&self.profile);
        }
        self.sidebar_ui.set_edge_hover(true);
        true
    }

    /// Left release: finish a drag and persist. True when a drag was active.
    pub fn sidebar_release(&mut self, ws: &SizeInfo) -> bool {
        if !self.sidebar_ui.dragging() {
            return false;
        }
        if self.sidebar_ui.release() {
            persist(&self.profile);
        }
        let over = self.hover_pos.is_some_and(|(x, y)| self.sidebar_edge_hit(x, y, ws));
        self.sidebar_ui.set_edge_hover(over);
        true
    }

    /// Cursor motion: live drag, or edge hover tracking. Returns `Some(redraw)` while dragging
    /// (event consumed), `None` otherwise (hover changes set `hover_dirty`).
    pub fn sidebar_motion(&mut self, px: f32, py: f32, ws: &SizeInfo) -> Option<bool> {
        if self.sidebar_ui.dragging() {
            return Some(self.sidebar_ui.drag_to(&mut self.profile, px, ws.width()));
        }
        let over = self.sidebar_edge_hit(px, py, ws);
        let changed = self.sidebar_ui.set_edge_hover(over);
        if over {
            // Consume so terminal mouse handling does not reset the resize cursor.
            return Some(changed);
        }
        if changed {
            self.hover_dirty = true;
        }
        None
    }

    /// Advance the collapse/expand animation; true while another frame is needed.
    pub fn sidebar_tick(&mut self) -> bool {
        self.sidebar_ui.tick(Instant::now())
    }

    /// Throttle PTY resizes while the sidebar is dragged or animating. Returns false when this
    /// frame should skip resizing PTYs (the final size is applied once motion stops).
    pub(super) fn sidebar_allow_pty_resize(&mut self) -> bool {
        if !self.sidebar_ui.resizing() {
            return true;
        }
        let now = Instant::now();
        if self.sidebar_ui.last_pty_resize.is_some_and(|t| now.duration_since(t) < PTY_THROTTLE) {
            return false;
        }
        self.sidebar_ui.last_pty_resize = Some(now);
        true
    }

    /// Cheap per-frame render options for `SidebarLayout::build`.
    pub(super) fn sidebar_opts(&self) -> SidebarOpts {
        let mut folded = [false; SidebarSection::ALL.len()];
        for (i, s) in SidebarSection::ALL.iter().enumerate() {
            folded[i] = is_folded(&self.profile, *s);
        }
        SidebarOpts {
            folded,
            edge_active: self.sidebar_ui.edge_hover || self.sidebar_ui.dragging(),
            hover: self.hover_pos,
            now_secs: SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            topbar_new_thread: self.tab_bar_visible(),
            statusbar_settings: self.profile.show_status_bar,
        }
    }

    /// Handle sidebar chrome hits (fold headers, collapse chevron, rail icons).
    /// Returns false for hits that belong to other handlers.
    pub(super) fn sidebar_chrome_hit(&mut self, hit: &SidebarHit, ws: &SizeInfo) -> bool {
        let now = Instant::now();
        match hit {
            SidebarHit::ToggleSection(s) => {
                toggle_fold(&mut self.profile, *s);
            },
            SidebarHit::ToggleCollapse => {
                self.sidebar_ui.toggle_collapsed(&mut self.profile, ws.width(), now);
            },
            SidebarHit::ExpandTo(s) => {
                set_folded(&mut self.profile, *s, false);
                self.sidebar_ui.set_collapsed(&mut self.profile, false, ws.width(), now);
            },
            _ => return false,
        }
        persist(&self.profile);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> StudioProfile {
        StudioProfile { sidebar_width_px: 200.0, ..Default::default() }
    }

    #[test]
    fn clamp_and_snap() {
        assert_eq!(clamp_width(80.0, 1200.0), MIN_W);
        assert_eq!(clamp_width(900.0, 1200.0), 600.0);
        assert_eq!(clamp_width(300.4, 1200.0), 300.0);
        // Tiny window: max never drops below MIN_W.
        assert_eq!(clamp_width(400.0, 200.0), MIN_W);
        assert_eq!(drag_target(100.0, 1200.0), (true, MIN_W));
        assert_eq!(drag_target(120.0, 1200.0), (false, MIN_W));
        assert_eq!(drag_target(260.0, 1200.0), (false, 260.0));
    }

    #[test]
    fn target_width_modes() {
        let mut p = profile();
        assert_eq!(target_width(&p, 1200.0), 200.0);
        p.sidebar_collapsed = true;
        assert_eq!(target_width(&p, 1200.0), RAIL_W);
        p.show_sidebar = false;
        assert_eq!(target_width(&p, 1200.0), 0.0);
        p.show_sidebar = true;
        assert_eq!(target_width(&p, 400.0), 0.0);
    }

    #[test]
    fn drag_resize_snaps_and_restores_width() {
        let mut p = profile();
        let mut ui = SidebarUi::default();
        let t0 = Instant::now();
        assert!(!ui.press_edge(&mut p, 200.0, 1200.0, t0));
        assert!(ui.dragging());
        assert!(ui.drag_to(&mut p, 320.0, 1200.0));
        assert_eq!((p.sidebar_collapsed, p.sidebar_width_px), (false, 320.0));
        // Past 50% clamps.
        ui.drag_to(&mut p, 2000.0, 1200.0);
        assert_eq!(p.sidebar_width_px, 600.0);
        // Below snap threshold: collapses, remembering the pre-drag width.
        ui.drag_to(&mut p, 60.0, 1200.0);
        assert!(p.sidebar_collapsed);
        assert_eq!(p.sidebar_width_px, 200.0);
        assert_eq!(ui.width(&p, 1200.0), RAIL_W);
        assert!(ui.release());
        assert!(!ui.dragging());

        // Drag back out of the rail.
        let t1 = t0 + Duration::from_secs(2);
        ui.press_edge(&mut p, RAIL_W, 1200.0, t1);
        ui.drag_to(&mut p, 250.0, 1200.0);
        assert_eq!((p.sidebar_collapsed, p.sidebar_width_px), (false, 250.0));
        assert!(ui.release());
    }

    #[test]
    fn click_without_motion_does_not_persist() {
        let mut p = profile();
        let mut ui = SidebarUi::default();
        ui.press_edge(&mut p, 200.0, 1200.0, Instant::now());
        assert!(!ui.drag_to(&mut p, 201.0, 1200.0));
        assert!(!ui.release());
        assert_eq!(p.sidebar_width_px, 200.0);
    }

    #[test]
    fn double_click_toggles_and_animates() {
        let mut p = profile();
        let mut ui = SidebarUi::default();
        let t0 = Instant::now();
        ui.press_edge(&mut p, 200.0, 1200.0, t0);
        ui.release();
        assert!(ui.press_edge(&mut p, 200.0, 1200.0, t0 + Duration::from_millis(200)));
        assert!(p.sidebar_collapsed);
        assert!(ui.animating());
        let t = t0 + Duration::from_millis(200);
        assert!(ui.tick(t + Duration::from_millis(60)));
        let mid = ui.width(&p, 1200.0);
        assert!(mid > RAIL_W && mid < 200.0, "mid {mid}");
        assert!(!ui.tick(t + Duration::from_millis(130)));
        assert_eq!(ui.width(&p, 1200.0), RAIL_W);
        assert!(!ui.resizing());

        // Toggle back expands to the remembered width.
        ui.toggle_collapsed(&mut p, 1200.0, t);
        assert!(!p.sidebar_collapsed);
        ui.tick(t + Duration::from_secs(1));
        assert_eq!(ui.width(&p, 1200.0), 200.0);
    }

    #[test]
    fn folds_toggle_and_ages() {
        let mut p = profile();
        assert!(!is_folded(&p, SidebarSection::Threads));
        assert!(toggle_fold(&mut p, SidebarSection::Threads));
        assert!(is_folded(&p, SidebarSection::Threads));
        set_folded(&mut p, SidebarSection::Threads, false);
        assert!(p.sidebar_folded.is_empty());
        assert_eq!(short_age(5), "now");
        assert_eq!(short_age(7200), "2h");
        assert_eq!(short_age(3 * 86_400), "3d");
        assert_eq!(short_age(30 * 86_400), "4w");
    }

    #[test]
    fn usage_shown_in_sidebar_only_when_expanded_and_unfolded() {
        assert!(usage_in_sidebar(true, 240.0, false));
        assert!(!usage_in_sidebar(false, 240.0, false), "hidden sidebar");
        assert!(!usage_in_sidebar(true, RAIL_W, false), "icon rail");
        assert!(!usage_in_sidebar(true, 240.0, true), "USAGE folded");
    }

    #[test]
    fn edge_zone_and_cursor_transitions() {
        assert!(SidebarUi::in_edge(200.0, 30.0, 500.0, 198.0, 100.0));
        assert!(SidebarUi::in_edge(200.0, 30.0, 500.0, 203.0, 100.0));
        assert!(!SidebarUi::in_edge(200.0, 30.0, 500.0, 205.0, 100.0));
        assert!(!SidebarUi::in_edge(200.0, 30.0, 500.0, 200.0, 10.0));
        let mut ui = SidebarUi::default();
        assert!(ui.set_edge_hover(true));
        assert_eq!(ui.take_cursor_change(), Some(true));
        assert!(!ui.set_edge_hover(true));
        assert!(ui.set_edge_hover(false));
        assert_eq!(ui.take_cursor_change(), Some(false));
    }
}
