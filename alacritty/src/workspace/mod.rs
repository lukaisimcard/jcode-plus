//! Workspace manager: sortable tabs, BSP split panes, detachable/reattachable live panes,
//! and sortable information views (`InfoPane`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use winit::event::{ElementState, KeyEvent, Modifiers, MouseButton, MouseScrollDelta};
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, NamedKey};
use winit::window::WindowId;

use alacritty_terminal::event::Event as TerminalEvent;
use alacritty_terminal::event_loop::{EventLoop as PtyEventLoop, Msg, Notifier};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;
use alacritty_terminal::tty;

use crate::cli::WindowOptions;
use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::display::{OverlayRect, PaneViewport, SizeInfo, WorkspaceRenderOverlay};
use crate::event::{Event, EventProxy, InlineSearchState, SearchState};
use crate::workspace::info_pane::{InfoContextSnapshot, InfoKind, InfoPane};
use crate::workspace::layout::{
    DividerRect, FocusDirection, PaneId, PaneNode, PaneRect, SplitAxis, TabId, next_pane_id,
    next_tab_id,
};
use crate::workspace::tab_bar::{TabBarLayout, TabChip, TabSortMode};

pub mod info_pane;
pub mod layout;
pub mod tab_bar;

const DIVIDER_PX: f32 = 3.0;

/// Live terminal session backing a terminal pane.
pub struct TerminalPaneData {
    pub terminal: Arc<FairMutex<Term<EventProxy>>>,
    pub notifier: Notifier,
    pub event_proxy: EventProxy,
    pub search_state: SearchState,
    pub inline_search_state: InlineSearchState,
    pub cursor_blink_timed_out: bool,
    pub last_size_info: Option<SizeInfo>,
    #[cfg(not(windows))]
    pub master_fd: std::os::unix::io::RawFd,
    #[cfg(not(windows))]
    pub shell_pid: u32,
}

impl Drop for TerminalPaneData {
    fn drop(&mut self) {
        let _ = self.notifier.0.send(Msg::Shutdown);
    }
}

pub enum PaneKind {
    Terminal(TerminalPaneData),
    Info(InfoPane),
}

pub struct Pane {
    pub id: PaneId,
    pub title: String,
    pub last_activity: Instant,
    pub has_unread: bool,
    pub kind: PaneKind,
}

impl Pane {
    pub fn is_terminal(&self) -> bool {
        matches!(self.kind, PaneKind::Terminal(_))
    }

    pub fn kind_tag(&self) -> &'static str {
        match &self.kind {
            PaneKind::Terminal(_) => "",
            PaneKind::Info(info) => match info.kind {
                InfoKind::Sessions => "[S] ",
                InfoKind::Tasks => "[T] ",
                InfoKind::Graphics => "[I] ",
                InfoKind::Diagnostics => "[D] ",
            },
        }
    }

    /// Spawn a fresh terminal pane using the window's config & PTY settings.
    pub fn spawn_terminal(
        config: &Rc<UiConfig>,
        size_info: SizeInfo,
        window_id: WindowId,
        proxy: EventLoopProxy<Event>,
        options: Option<&WindowOptions>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut pty_config = config.pty_config();
        if let Some(opts) = options {
            opts.terminal_options.override_pty_config(&mut pty_config);
        }
        let event_proxy = EventProxy::new(proxy, window_id);
        let mut term = Term::new(config.term_options(), &size_info, event_proxy.clone());
        term.set_cell_pixel_size(size_info.cell_width() as u16, size_info.cell_height() as u16);
        let terminal = Arc::new(FairMutex::new(term));

        let pty = tty::new(&pty_config, size_info.into(), window_id.into())?;
        #[cfg(not(windows))]
        let master_fd = {
            use std::os::unix::io::AsRawFd;
            pty.file().as_raw_fd()
        };
        #[cfg(not(windows))]
        let shell_pid = pty.child().id();

        let event_loop = PtyEventLoop::new(
            Arc::clone(&terminal),
            event_proxy.clone(),
            pty,
            pty_config.drain_on_exit,
            config.debug.ref_test,
        )?;
        let loop_tx = event_loop.channel();
        let _io_thread = event_loop.spawn();

        if config.cursor.style().blinking {
            event_proxy.send_event(TerminalEvent::CursorBlinkingChange.into());
        }

        Ok(Self {
            id: next_pane_id(),
            title: "jcode+".to_string(),
            last_activity: Instant::now(),
            has_unread: false,
            kind: PaneKind::Terminal(TerminalPaneData {
                terminal,
                notifier: Notifier(loop_tx),
                event_proxy,
                search_state: SearchState::default(),
                inline_search_state: InlineSearchState::default(),
                cursor_blink_timed_out: false,
                last_size_info: Some(size_info),
                #[cfg(not(windows))]
                master_fd,
                #[cfg(not(windows))]
                shell_pid,
            }),
        })
    }

    pub fn new_info(kind: InfoKind, ctx: &InfoContextSnapshot) -> Self {
        let mut info = InfoPane::new(kind);
        info.refresh(ctx);
        Self {
            id: next_pane_id(),
            title: kind.title().to_string(),
            last_activity: Instant::now(),
            has_unread: false,
            kind: PaneKind::Info(info),
        }
    }
}

/// Live pane/tab payload transferred when detaching a pane or tab into its own OS window
/// (or re-attaching back into another window).
pub struct DetachPayload {
    pub title: String,
    pub root: PaneNode,
    pub focused_pane: PaneId,
    pub panes: HashMap<PaneId, Pane>,
}

pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub root: PaneNode,
    pub focused_pane: PaneId,
    pub last_activity: Instant,
    pub created_order: u64,
}

impl Tab {
    pub fn from_single_pane(pane: Pane, created_order: u64) -> Self {
        let id = pane.id;
        let title = pane.title.clone();
        Self {
            id: next_tab_id(),
            title,
            root: PaneNode::Leaf(id),
            focused_pane: id,
            last_activity: Instant::now(),
            created_order,
        }
    }

    pub fn has_unread(&self, panes: &HashMap<PaneId, Pane>) -> bool {
        let mut ids = Vec::new();
        self.root.leaf_ids(&mut ids);
        ids.iter().any(|id| panes.get(id).is_some_and(|p| p.has_unread))
    }

    pub fn kind_tag(&self, panes: &HashMap<PaneId, Pane>) -> &'static str {
        panes.get(&self.focused_pane).map_or("", |p| p.kind_tag())
    }
}

pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub panes: HashMap<PaneId, Pane>,
    pub show_tab_bar: bool,
    pub tab_sort: TabSortMode,
    pub tab_bar: TabBarLayout,
    pub last_dividers: Vec<DividerRect>,
    pub last_pane_rects: Vec<(PaneId, PaneRect)>,
    pub dragging_divider: Option<PaneId>,
    pub alt_scroll_locked: bool,
    next_order: u64,
}

impl Workspace {
    pub fn from_initial_pane(initial_pane: Pane) -> Self {
        let tab = Tab::from_single_pane(initial_pane_placeholder(&initial_pane), 0);
        let mut panes = HashMap::new();
        panes.insert(initial_pane.id, initial_pane);
        Self {
            tabs: vec![tab],
            active_tab: 0,
            panes,
            show_tab_bar: false,
            tab_sort: TabSortMode::Manual,
            tab_bar: TabBarLayout::default(),
            last_dividers: Vec::new(),
            last_pane_rects: Vec::new(),
            dragging_divider: None,
            alt_scroll_locked: false,
            next_order: 1,
        }
    }

    pub fn from_detached(payload: DetachPayload) -> Self {
        let tab = Tab {
            id: next_tab_id(),
            title: payload.title,
            root: payload.root,
            focused_pane: payload.focused_pane,
            last_activity: Instant::now(),
            created_order: 0,
        };
        Self {
            tabs: vec![tab],
            active_tab: 0,
            panes: payload.panes,
            show_tab_bar: false,
            tab_sort: TabSortMode::Manual,
            tab_bar: TabBarLayout::default(),
            last_dividers: Vec::new(),
            last_pane_rects: Vec::new(),
            dragging_divider: None,
            alt_scroll_locked: false,
            next_order: 1,
        }
    }

    pub fn retarget_window(&self, window_id: WindowId) {
        for pane in self.panes.values() {
            if let PaneKind::Terminal(tp) = &pane.kind {
                tp.event_proxy.retarget(window_id);
            }
        }
    }

    pub fn active_terminal_pane(&self) -> Option<&TerminalPaneData> {
        self.active_pane().and_then(|p| match &p.kind {
            PaneKind::Terminal(tp) => Some(tp),
            PaneKind::Info(_) => None,
        })
    }

    pub fn active_terminal_pane_mut(&mut self) -> Option<&mut TerminalPaneData> {
        let id = self.active_pane_id();
        self.panes.get_mut(&id).and_then(|p| match &mut p.kind {
            PaneKind::Terminal(tp) => Some(tp),
            PaneKind::Info(_) => None,
        })
    }

    /// Borrow either the active terminal pane, or any other terminal pane in the workspace
    /// (needed when an InfoPane is focused while constructing `ActionContext`).
    pub fn focused_or_any_terminal_pane_mut(&mut self) -> Option<&mut TerminalPaneData> {
        let id = self.active_pane_id();
        if self.panes.get(&id).is_some_and(Pane::is_terminal) {
            return self.panes.get_mut(&id).and_then(|p| match &mut p.kind {
                PaneKind::Terminal(tp) => Some(tp),
                PaneKind::Info(_) => None,
            });
        }
        self.panes.values_mut().find_map(|p| match &mut p.kind {
            PaneKind::Terminal(tp) => Some(tp),
            PaneKind::Info(_) => None,
        })
    }

    pub fn attach_detached_tab(&mut self, mut payload: DetachPayload, target_window: WindowId) {
        for pane in payload.panes.values() {
            if let PaneKind::Terminal(tp) = &pane.kind {
                tp.event_proxy.retarget(target_window);
            }
        }
        let order = self.next_order;
        self.next_order += 1;
        let tab = Tab {
            id: next_tab_id(),
            title: payload.title,
            root: payload.root,
            focused_pane: payload.focused_pane,
            last_activity: Instant::now(),
            created_order: order,
        };
        let tab_id = tab.id;
        for (id, pane) in payload.panes.drain() {
            self.panes.insert(id, pane);
        }
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.apply_tab_sort_preserving(tab_id);
        self.show_tab_bar = true;
    }

    pub fn set_active_title(&mut self, title: &str) {
        let id = self.active_pane_id();
        if let Some(p) = self.panes.get_mut(&id) {
            p.title = title.to_string();
        }
        self.active_tab_mut().title = title.to_string();
    }

    pub fn set_options_all(&mut self, config: &UiConfig) {
        let opts = config.term_options();
        for pane in self.panes.values_mut() {
            if let PaneKind::Terminal(tp) = &mut pane.kind {
                tp.terminal.lock().set_options(opts.clone());
            }
        }
    }

    pub fn set_cell_pixel_size_all(&mut self, cell_width: u16, cell_height: u16) {
        for pane in self.panes.values_mut() {
            if let PaneKind::Terminal(tp) = &mut pane.kind {
                tp.terminal.lock().set_cell_pixel_size(cell_width, cell_height);
            }
        }
    }

    /// Stock single-tab single-terminal mode (zero visual overhead until tabs/splits/info are used).
    pub fn is_stock_single_terminal(&self) -> bool {
        !self.show_tab_bar
            && self.tabs.len() == 1
            && self.tabs[0].root.leaf_count() == 1
            && self.active_pane().is_some_and(Pane::is_terminal)
    }

    pub fn tab_bar_visible(&self) -> bool {
        self.show_tab_bar || self.tabs.len() > 1
    }

    pub fn content_bounds(&self, window_size: &SizeInfo) -> PaneRect {
        let top = if self.tab_bar_visible() {
            (window_size.cell_height() + 6.0).max(20.0)
        } else {
            0.0
        };
        PaneRect::new(0.0, top, window_size.width(), (window_size.height() - top).max(window_size.cell_height()))
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab.min(self.tabs.len().saturating_sub(1))]
    }

    pub fn active_tab_mut(&mut self) -> &mut Tab {
        let idx = self.active_tab.min(self.tabs.len().saturating_sub(1));
        &mut self.tabs[idx]
    }

    pub fn active_pane_id(&self) -> PaneId {
        self.active_tab().focused_pane
    }

    pub fn active_pane(&self) -> Option<&Pane> {
        self.panes.get(&self.active_pane_id())
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut Pane> {
        let id = self.active_pane_id();
        self.panes.get_mut(&id)
    }

    pub fn add_tab(&mut self, pane: Pane) {
        let order = self.next_order;
        self.next_order += 1;
        let tab = Tab::from_single_pane(pane_stub(&pane), order);
        let tab_id = tab.id;
        self.panes.insert(pane.id, pane);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.apply_tab_sort_preserving(tab_id);
        self.clear_active_unread();
    }

    pub fn select_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.active_tab = idx;
            self.clear_active_unread();
        }
    }

    pub fn cycle_tab(&mut self, delta: isize) {
        if self.tabs.is_empty() {
            return;
        }
        let len = self.tabs.len() as isize;
        let next = (self.active_tab as isize + delta).rem_euclid(len) as usize;
        self.active_tab = next;
        self.clear_active_unread();
    }

    pub fn move_active_tab(&mut self, delta: isize) {
        if self.tabs.len() <= 1 {
            return;
        }
        let len = self.tabs.len() as isize;
        let target = (self.active_tab as isize + delta).rem_euclid(len) as usize;
        self.tabs.swap(self.active_tab, target);
        self.active_tab = target;
        self.tab_sort = TabSortMode::Manual;
    }

    pub fn cycle_tab_sort(&mut self) {
        self.tab_sort = self.tab_sort.next();
        let active_id = self.active_tab().id;
        self.apply_tab_sort_preserving(active_id);
    }

    fn apply_tab_sort_preserving(&mut self, active_id: TabId) {
        match self.tab_sort {
            TabSortMode::Manual => {},
            TabSortMode::TitleAsc => {
                self.tabs.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));
            },
            TabSortMode::ActivityDesc => {
                self.tabs.sort_by(|a, b| b.last_activity.cmp(&a.last_activity));
            },
            TabSortMode::KindAsc => {
                self.tabs.sort_by(|a, b| {
                    a.kind_tag(&self.panes)
                        .cmp(b.kind_tag(&self.panes))
                        .then_with(|| a.created_order.cmp(&b.created_order))
                });
            },
        }
        if let Some(pos) = self.tabs.iter().position(|t| t.id == active_id) {
            self.active_tab = pos;
        }
    }

    pub fn split_active_pane(&mut self, new_pane: Pane, axis: SplitAxis, after: bool) {
        let new_id = new_pane.id;
        self.panes.insert(new_id, new_pane);
        let tab = self.active_tab_mut();
        let target = tab.focused_pane;
        if tab.root.split_pane(target, new_id, axis, after) {
            tab.focused_pane = new_id;
            tab.last_activity = Instant::now();
        }
    }

    pub fn focus_direction(&mut self, dir: FocusDirection, window_size: &SizeInfo) {
        let bounds = self.content_bounds(window_size);
        let tab = self.active_tab_mut();
        if let Some(next) = tab.root.navigate_focus(tab.focused_pane, dir, bounds, DIVIDER_PX) {
            tab.focused_pane = next;
            self.clear_active_unread();
        }
    }

    pub fn swap_with_direction(&mut self, dir: FocusDirection, window_size: &SizeInfo) {
        let bounds = self.content_bounds(window_size);
        let tab = self.active_tab_mut();
        if let Some(other) = tab.root.navigate_focus(tab.focused_pane, dir, bounds, DIVIDER_PX) {
            tab.root.swap_panes(tab.focused_pane, other);
        }
    }

    /// Close active pane; returns `true` if the whole window now has 0 tabs left and should close.
    pub fn close_active_pane(&mut self) -> bool {
        let tab_idx = self.active_tab;
        let target = self.tabs[tab_idx].focused_pane;
        self.close_pane_in_tab(tab_idx, target)
    }

    pub fn close_tab(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() {
            return false;
        }
        let tab = self.tabs.remove(idx);
        let mut ids = Vec::new();
        tab.root.leaf_ids(&mut ids);
        for id in ids {
            self.panes.remove(&id);
        }
        if self.tabs.is_empty() {
            return true;
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        false
    }

    fn close_pane_in_tab(&mut self, tab_idx: usize, target: PaneId) -> bool {
        if self.tabs[tab_idx].root.leaf_count() <= 1 {
            return self.close_tab(tab_idx);
        }
        if let Some(next_focus) = self.tabs[tab_idx].root.remove_pane(target) {
            self.tabs[tab_idx].focused_pane = next_focus;
            self.panes.remove(&target);
        }
        false
    }

    /// Detach the active pane (if split) OR the entire active tab (if >1 tab) into a `DetachPayload`
    /// that `Processor` turns into a brand-new standalone OS window!
    pub fn detach_active(&mut self) -> Option<DetachPayload> {
        let tab = self.active_tab();
        if tab.root.leaf_count() > 1 {
            let pane_id = tab.focused_pane;
            let next_focus = self.active_tab_mut().root.remove_pane(pane_id)?;
            self.active_tab_mut().focused_pane = next_focus;
            let pane = self.panes.remove(&pane_id)?;
            let mut panes = HashMap::new();
            let title = pane.title.clone();
            panes.insert(pane_id, pane);
            return Some(DetachPayload {
                title,
                root: PaneNode::Leaf(pane_id),
                focused_pane: pane_id,
                panes,
            });
        }

        if self.tabs.len() > 1 {
            let tab = self.tabs.remove(self.active_tab);
            if self.active_tab >= self.tabs.len() {
                self.active_tab = self.tabs.len() - 1;
            }
            let mut ids = Vec::new();
            tab.root.leaf_ids(&mut ids);
            let mut panes = HashMap::new();
            for id in ids {
                if let Some(p) = self.panes.remove(&id) {
                    panes.insert(id, p);
                }
            }
            return Some(DetachPayload {
                title: tab.title,
                root: tab.root,
                focused_pane: tab.focused_pane,
                panes,
            });
        }

        None
    }

    pub fn clear_active_unread(&mut self) {
        let id = self.active_pane_id();
        if let Some(p) = self.panes.get_mut(&id) {
            p.has_unread = false;
        }
    }

    pub fn compute_layout_and_resize_ptys(&mut self, window_size: &SizeInfo) {
        let bounds = self.content_bounds(window_size);
        let mut rects = Vec::new();
        let mut dividers = Vec::new();
        self.active_tab().root.compute_layout(bounds, DIVIDER_PX, &mut rects, &mut dividers);

        let cw = window_size.cell_width();
        let ch = window_size.cell_height();
        let stock_single = self.is_stock_single_terminal();

        for &(pane_id, rect) in &rects {
            let target_size = if stock_single { *window_size } else { rect.to_size_info(cw, ch) };
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                if let PaneKind::Terminal(tp) = &mut pane.kind {
                    let changed = tp.last_size_info.is_none_or(|prev| {
                        prev.columns() != target_size.columns()
                            || prev.screen_lines() != target_size.screen_lines()
                    });
                    if changed {
                        let _ = tp.notifier.0.send(Msg::Resize(target_size.into()));
                        tp.terminal.lock().resize(target_size);
                        tp.last_size_info = Some(target_size);
                    }
                }
            }
        }

        self.last_pane_rects = rects;
        self.last_dividers = dividers;
    }

    pub fn info_snapshot(&self) -> InfoContextSnapshot {
        let mut active_images = Vec::new();
        if let Some(pane) = self.active_pane() {
            if let PaneKind::Terminal(tp) = &pane.kind {
                let term = tp.terminal.lock();
                let gfx = term.renderable_graphics();
                for p in &gfx.placements {
                    if let Some(img) = gfx.images.iter().find(|i| i.id == p.image_id) {
                        active_images.push((img.id, img.width, img.height, p.cols, p.rows));
                    }
                }
            }
        }
        InfoContextSnapshot {
            open_tabs: self.tabs.len(),
            open_panes: self.panes.len(),
            alt_scroll_locked: self.alt_scroll_locked,
            active_images,
            jcode_home: std::env::var_os("JCODE_HOME").map(Into::into),
        }
    }

    /// Build `WorkspaceRenderOverlay` (tab bar + split dividers + pane focus borders + info tables).
    pub fn build_overlay(&mut self, window_size: &SizeInfo, config: &UiConfig) -> WorkspaceRenderOverlay {
        if self.is_stock_single_terminal() {
            return WorkspaceRenderOverlay::default();
        }

        let mut overlay = WorkspaceRenderOverlay::default();
        let cw = window_size.cell_width();
        let ch = window_size.cell_height();

        if self.tab_bar_visible() {
            let chips: Vec<TabChip<'_>> = self
                .tabs
                .iter()
                .enumerate()
                .map(|(i, t)| TabChip {
                    index: i,
                    title: &t.title,
                    kind_tag: t.kind_tag(&self.panes),
                    active: i == self.active_tab,
                    has_unread: t.has_unread(&self.panes),
                })
                .collect();
            self.tab_bar.build(
                window_size.width(),
                cw,
                ch,
                &chips,
                self.tab_sort,
                config,
                &mut overlay.rects,
                &mut overlay.text,
            );
        }

        let div_color = Rgb::new(70, 82, 105);
        for div in &self.last_dividers {
            overlay.rects.push(OverlayRect {
                x: div.rect.x,
                y: div.rect.y,
                width: div.rect.width,
                height: div.rect.height,
                color: div_color,
                alpha: 1.0,
            });
        }

        let focused = self.active_pane_id();
        let snapshot = self.info_snapshot();
        let rects_copy = self.last_pane_rects.clone();
        for (pane_id, rect) in rects_copy {
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                if let PaneKind::Info(info) = &mut pane.kind {
                    info.refresh_if_stale(&snapshot);
                    info.render_overlay(
                        rect,
                        cw,
                        ch,
                        pane_id == focused,
                        config,
                        &mut overlay.rects,
                        &mut overlay.text,
                    );
                }
            }
            if pane_id == focused && self.active_tab().root.leaf_count() > 1 {
                // Subtle top focus accent strip on focused split pane.
                overlay.rects.push(OverlayRect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: 2.0,
                    color: config.colors.normal.cyan,
                    alpha: 1.0,
                });
            }
        }

        overlay
    }

    pub fn build_pane_viewports(&self, window_size: &SizeInfo) -> Vec<(PaneId, PaneViewport)> {
        let cw = window_size.cell_width();
        let ch = window_size.cell_height();
        let focused = self.active_pane_id();
        self.last_pane_rects
            .iter()
            .filter_map(|&(id, rect)| {
                let pane = self.panes.get(&id)?;
                if !pane.is_terminal() {
                    return None;
                }
                Some((
                    id,
                    PaneViewport {
                        x: rect.x,
                        y: rect.y,
                        size_info: rect.to_size_info(cw, ch),
                        focused: id == focused,
                    },
                ))
            })
            .collect()
    }
}

fn initial_pane_placeholder(pane: &Pane) -> Pane {
    Pane {
        id: pane.id,
        title: pane.title.clone(),
        last_activity: pane.last_activity,
        has_unread: false,
        kind: PaneKind::Info(InfoPane::new(InfoKind::Diagnostics)),
    }
}

fn pane_stub(pane: &Pane) -> Pane {
    initial_pane_placeholder(pane)
}

pub enum WorkspaceInputResult {
    Ignored,
    Consumed,
    Detach(DetachPayload),
    AttachWindow,
    CloseWindow,
}

impl Workspace {
    pub fn handle_key_input(
        &mut self,
        key: &KeyEvent,
        modifiers: &Modifiers,
        window_size: &SizeInfo,
        config: &Rc<UiConfig>,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
        clipboard_copy: &mut dyn FnMut(&str),
    ) -> WorkspaceInputResult {
        if key.state != ElementState::Pressed {
            return WorkspaceInputResult::Ignored;
        }
        let mods = modifiers.state();
        let ctrl_shift = mods.control_key() && mods.shift_key() && !mods.alt_key();
        let ctrl_alt_shift = mods.control_key() && mods.alt_key() && mods.shift_key();
        let alt_shift = mods.alt_key() && mods.shift_key() && !mods.control_key();

        if ctrl_alt_shift {
            let dir = match &key.logical_key {
                Key::Named(NamedKey::ArrowLeft) => Some(FocusDirection::Left),
                Key::Named(NamedKey::ArrowRight) => Some(FocusDirection::Right),
                Key::Named(NamedKey::ArrowUp) => Some(FocusDirection::Up),
                Key::Named(NamedKey::ArrowDown) => Some(FocusDirection::Down),
                _ => None,
            };
            if let Some(dir) = dir {
                self.swap_with_direction(dir, window_size);
                return WorkspaceInputResult::Consumed;
            }
        }

        if alt_shift {
            match &key.logical_key {
                Key::Named(NamedKey::ArrowLeft) => {
                    self.move_active_tab(-1);
                    return WorkspaceInputResult::Consumed;
                },
                Key::Named(NamedKey::ArrowRight) => {
                    self.move_active_tab(1);
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("s") => {
                    self.alt_scroll_locked = !self.alt_scroll_locked;
                    return WorkspaceInputResult::Consumed;
                },
                _ => {},
            }
        }

        if ctrl_shift {
            match &key.logical_key {
                Key::Character(c) if c.eq_ignore_ascii_case("t") => {
                    if let Ok(pane) = Pane::spawn_terminal(config, *window_size, window_id, proxy.clone(), None) {
                        self.add_tab(pane);
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("i") => {
                    let snap = self.info_snapshot();
                    let pane = Pane::new_info(InfoKind::Sessions, &snap);
                    self.add_tab(pane);
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("w") => {
                    if self.close_active_pane() {
                        return WorkspaceInputResult::CloseWindow;
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c == "\\" || c == "|" => {
                    if let Ok(pane) = Pane::spawn_terminal(config, *window_size, window_id, proxy.clone(), None) {
                        self.split_active_pane(pane, SplitAxis::Horizontal, true);
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c == "-" || c == "_" => {
                    if let Ok(pane) = Pane::spawn_terminal(config, *window_size, window_id, proxy.clone(), None) {
                        self.split_active_pane(pane, SplitAxis::Vertical, true);
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("d") => {
                    if let Some(payload) = self.detach_active() {
                        return WorkspaceInputResult::Detach(payload);
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("a") => {
                    return WorkspaceInputResult::AttachWindow;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("s") => {
                    self.cycle_tab_sort();
                    return WorkspaceInputResult::Consumed;
                },
                Key::Character(c) if c.eq_ignore_ascii_case("b") => {
                    self.show_tab_bar = !self.show_tab_bar;
                    return WorkspaceInputResult::Consumed;
                },
                Key::Named(NamedKey::ArrowLeft) => {
                    if self.active_tab().root.leaf_count() > 1 {
                        self.focus_direction(FocusDirection::Left, window_size);
                    } else {
                        self.cycle_tab(-1);
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Named(NamedKey::ArrowRight) => {
                    if self.active_tab().root.leaf_count() > 1 {
                        self.focus_direction(FocusDirection::Right, window_size);
                    } else {
                        self.cycle_tab(1);
                    }
                    return WorkspaceInputResult::Consumed;
                },
                Key::Named(NamedKey::ArrowUp) => {
                    self.focus_direction(FocusDirection::Up, window_size);
                    return WorkspaceInputResult::Consumed;
                },
                Key::Named(NamedKey::ArrowDown) => {
                    self.focus_direction(FocusDirection::Down, window_size);
                    return WorkspaceInputResult::Consumed;
                },
                _ => {},
            }
        }

        // InfoPane keyboard controls when an info pane is focused.
        let snap = self.info_snapshot();
        let active_id = self.active_pane_id();
        if let Some(pane) = self.panes.get_mut(&active_id) {
            if let PaneKind::Info(info) = &mut pane.kind {
                match &key.logical_key {
                    Key::Named(NamedKey::ArrowUp) => {
                        info.move_selection(-1);
                        return WorkspaceInputResult::Consumed;
                    },
                    Key::Named(NamedKey::ArrowDown) => {
                        info.move_selection(1);
                        return WorkspaceInputResult::Consumed;
                    },
                    Key::Named(NamedKey::PageUp) => {
                        info.move_selection(-10);
                        return WorkspaceInputResult::Consumed;
                    },
                    Key::Named(NamedKey::PageDown) => {
                        info.move_selection(10);
                        return WorkspaceInputResult::Consumed;
                    },
                    Key::Named(NamedKey::Enter) => {
                        if let Some(payload) = info.selected_payload().map(str::to_string) {
                            clipboard_copy(&payload);
                            info.status_hint = format!("Copied: {payload}");
                        }
                        return WorkspaceInputResult::Consumed;
                    },
                    Key::Named(NamedKey::Backspace) => {
                        info.filter.pop();
                        return WorkspaceInputResult::Consumed;
                    },
                    Key::Character(c) if !mods.control_key() && !mods.alt_key() => {
                        if c.eq_ignore_ascii_case("k") {
                            info.cycle_kind(&snap);
                            pane.title = info.kind.title().to_string();
                            self.active_tab_mut().title = pane.title.clone();
                        } else if c.eq_ignore_ascii_case("s") {
                            info.cycle_sort_column();
                        } else if c.eq_ignore_ascii_case("r") {
                            info.toggle_sort_order();
                        } else if let Some(d) = c.chars().next().and_then(|ch| ch.to_digit(10)) {
                            if (1..=5).contains(&d) {
                                info.sort_by((d - 1) as usize);
                            }
                        } else {
                            info.filter.push_str(c);
                        }
                        return WorkspaceInputResult::Consumed;
                    },
                    _ => return WorkspaceInputResult::Consumed,
                }
            }
        }

        WorkspaceInputResult::Ignored
    }

    pub fn handle_mouse_input(
        &mut self,
        state: ElementState,
        button: MouseButton,
        px: f32,
        py: f32,
        window_size: &SizeInfo,
        config: &Rc<UiConfig>,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> WorkspaceInputResult {
        if state == ElementState::Released && button == MouseButton::Left && self.dragging_divider.is_some() {
            self.dragging_divider = None;
            return WorkspaceInputResult::Consumed;
        }
        if state != ElementState::Pressed || button != MouseButton::Left {
            return WorkspaceInputResult::Ignored;
        }

        if self.tab_bar_visible() {
            if let Some(hit) = self.tab_bar.hit_test(px, py) {
                match hit {
                    crate::workspace::tab_bar::TabBarHit::SelectTab(i) => self.select_tab(i),
                    crate::workspace::tab_bar::TabBarHit::CloseTab(i) => {
                        if self.close_tab(i) {
                            return WorkspaceInputResult::CloseWindow;
                        }
                    },
                    crate::workspace::tab_bar::TabBarHit::NewTerminalTab => {
                        if let Ok(pane) = Pane::spawn_terminal(config, *window_size, window_id, proxy.clone(), None) {
                            self.add_tab(pane);
                        }
                    },
                    crate::workspace::tab_bar::TabBarHit::NewInfoTab => {
                        let snap = self.info_snapshot();
                        self.add_tab(Pane::new_info(InfoKind::Sessions, &snap));
                    },
                    crate::workspace::tab_bar::TabBarHit::CycleSort => self.cycle_tab_sort(),
                    crate::workspace::tab_bar::TabBarHit::DetachActive => {
                        if let Some(payload) = self.detach_active() {
                            return WorkspaceInputResult::Detach(payload);
                        }
                    },
                }
                return WorkspaceInputResult::Consumed;
            }
        }

        for div in &self.last_dividers {
            let expanded = PaneRect::new(
                div.rect.x - 3.0,
                div.rect.y - 3.0,
                div.rect.width + 6.0,
                div.rect.height + 6.0,
            );
            if expanded.contains(px, py) {
                self.dragging_divider = Some(div.first_anchor);
                return WorkspaceInputResult::Consumed;
            }
        }

        // Click inside a pane: focus it, and if InfoPane handle sort/select clicks.
        let cw = window_size.cell_width();
        let ch = window_size.cell_height();
        let hit_pane = self.last_pane_rects.iter().find(|(_, r)| r.contains(px, py)).copied();
        if let Some((pane_id, rect)) = hit_pane {
            let changed_focus = self.active_pane_id() != pane_id;
            self.active_tab_mut().focused_pane = pane_id;
            self.clear_active_unread();
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                if let PaneKind::Info(info) = &mut pane.kind {
                    info.handle_click(px, py, rect, cw, ch);
                    return WorkspaceInputResult::Consumed;
                }
            }
            if changed_focus {
                return WorkspaceInputResult::Consumed;
            }
        }

        WorkspaceInputResult::Ignored
    }

    pub fn handle_cursor_moved(&mut self, px: f32, py: f32, window_size: &SizeInfo) -> bool {
        let Some(anchor) = self.dragging_divider else { return false };
        let bounds = self.content_bounds(window_size);
        self.active_tab_mut().root.set_ratio_at_mouse(anchor, bounds, px, py, DIVIDER_PX)
    }

    pub fn handle_mouse_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        let active_id = self.active_pane_id();
        let Some(pane) = self.panes.get_mut(&active_id) else { return false };
        let PaneKind::Info(info) = &mut pane.kind else { return false };
        let step = match delta {
            MouseScrollDelta::LineDelta(_, y) => if y > 0.0 { -2 } else if y < 0.0 { 2 } else { 0 },
            MouseScrollDelta::PixelDelta(pos) => if pos.y > 0.0 { -2 } else if pos.y < 0.0 { 2 } else { 0 },
        };
        if step != 0 {
            info.move_selection(step);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::info_pane::InfoKind;

    fn test_info_pane(title: &str, kind: InfoKind) -> Pane {
        let ctx = InfoContextSnapshot {
            open_tabs: 1,
            open_panes: 1,
            alt_scroll_locked: false,
            active_images: vec![],
            jcode_home: None,
        };
        let mut p = Pane::new_info(kind, &ctx);
        p.title = title.to_string();
        p
    }

    #[test]
    fn tabs_sort_and_detach_preserve_state() {
        let p1 = test_info_pane("Zebra", InfoKind::Diagnostics);
        let mut ws = Workspace::from_initial_pane(p1);
        ws.add_tab(test_info_pane("Alpha", InfoKind::Sessions));
        assert_eq!(ws.tabs.len(), 2);

        ws.cycle_tab_sort(); // TitleAsc
        assert_eq!(ws.tabs[0].title, "Alpha");
        assert_eq!(ws.tabs[1].title, "Zebra");

        ws.select_tab(0);
        let detached = ws.detach_active().expect("detaches active tab when >1 tabs");
        assert_eq!(detached.title, "Alpha");
        assert_eq!(ws.tabs.len(), 1);
        assert_eq!(ws.tabs[0].title, "Zebra");
    }

    #[test]
    fn split_pane_detach_leaves_sibling_tab_intact() {
        let p1 = test_info_pane("One", InfoKind::Diagnostics);
        let p2 = test_info_pane("Two", InfoKind::Graphics);
        let mut ws = Workspace::from_initial_pane(p1);
        ws.split_active_pane(p2, SplitAxis::Horizontal, true);
        assert_eq!(ws.tabs[0].root.leaf_count(), 2);

        let detached = ws.detach_active().expect("detaches focused split pane");
        assert_eq!(detached.title, "Two");
        assert_eq!(ws.tabs[0].root.leaf_count(), 1);
    }
}
