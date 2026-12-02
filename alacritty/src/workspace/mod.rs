//! Workspace manager: T3-inspired studio chrome, collapsible sidebar, sortable tabs,
//! BSP split panes, framed pane headers, detachable/reattachable live panes, and Info/Customize views.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
use crate::display::{OverlayRect, OverlayTextLine, PaneViewport, SizeInfo, WorkspaceRenderOverlay};
use crate::event::{Event, EventProxy, InlineSearchState, SearchState};
use crate::workspace::info_pane::{InfoContextSnapshot, InfoKind, InfoPane};
use crate::workspace::layout::{
    DividerRect, FocusDirection, PaneId, PaneNode, PaneRect, SplitAxis, TabId, next_pane_id,
    next_tab_id,
};
use crate::workspace::sidebar::{SidebarHit, SidebarLayout, SidebarTabItem};
use crate::workspace::status_bar::{StatusBarHit, StatusBarLayout};
use crate::workspace::tab_bar::{TabBarHit, TabBarLayout, TabChip, TabSortMode};
use crate::workspace::icons::Icon;
use crate::workspace::theme::StudioProfile;

pub mod active_agents;
pub mod chrome;
pub mod agent_notify;
pub mod code_blocks;
pub mod code_picker;
pub mod copy_media;
pub mod dictation;
pub mod dropdown;
pub mod effort_picker;
pub mod harness;
pub mod harness_attach;
pub mod harness_panel;
pub mod history;
pub mod ext_views;
pub mod icons;
pub mod info_pane;
pub mod jconfig;
pub mod keybinds;
pub mod layout;
pub mod model_picker;
pub mod models;
pub mod plugins;
pub mod projects;
pub mod proc_reap;
pub mod session_store;
pub mod shortcuts_ui;
pub mod sidebar;
pub mod sidebar_geom;
pub mod skills;
pub mod status_bar;
pub mod stop_queue;
pub mod tab_bar;
pub mod tab_drag;
pub mod theme;
pub mod theme_custom;
pub mod theme_editor;
pub mod threads;
pub mod tokens;
pub mod usage;
pub mod zoom;
#[cfg(all(test, windows))]
mod pty_reply_tests;

const DIVIDER_PX: f32 = 4.0;
const CANVAS_MARGIN_PX: f32 = 4.0;

/// Live terminal session backing a terminal pane.
pub struct TerminalPaneData {
    pub terminal: Arc<FairMutex<Term<EventProxy>>>,
    pub notifier: Notifier,
    pub event_proxy: EventProxy,
    pub search_state: SearchState,
    pub inline_search_state: InlineSearchState,
    pub cursor_blink_timed_out: bool,
    pub last_size_info: Option<SizeInfo>,
    /// jcode busy / queued state for the Stop + Queue composer.
    pub stopq: stop_queue::PaneStopq,
    #[cfg(not(windows))]
    pub master_fd: std::os::unix::io::RawFd,
    #[cfg(not(windows))]
    pub shell_pid: u32,
    /// PID of the pane's PTY child (0 when unknown), for Stop / close process cleanup.
    pub child_pid: u32,
}

impl Drop for TerminalPaneData {
    fn drop(&mut self) {
        session_store::pane_dropped(Arc::as_ptr(&self.terminal) as usize);
        proc_reap::reap_pane(self.child_pid);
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
                InfoKind::Customize => "[C] ",
                InfoKind::Diagnostics => "[D] ",
                InfoKind::Shortcuts => "[K] ",
                InfoKind::Tokens => "[O] ",
                InfoKind::Skills => "[L] ",
                InfoKind::Plugins => "[P] ",
                InfoKind::Themes => "[H] ",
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
        Self::spawn_terminal_with_args(config, size_info, window_id, proxy, options, None, None)
    }

    /// Spawn a terminal pane optionally passing extra arguments (e.g. `["--resume", id]`) to jcode.
    pub fn spawn_terminal_with_args(
        config: &Rc<UiConfig>,
        size_info: SizeInfo,
        window_id: WindowId,
        proxy: EventLoopProxy<Event>,
        options: Option<&WindowOptions>,
        extra_args: Option<Vec<String>>,
        title_override: Option<String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let spawn = SpawnOptions { extra_args: extra_args.unwrap_or_default(), ..Default::default() };
        Self::spawn_terminal_opts(config, size_info, window_id, proxy, options, &spawn, title_override)
    }

    /// Spawn a terminal pane with full jcode+ spawn options (cwd, model, provider, extra args).
    pub fn spawn_terminal_opts(
        config: &Rc<UiConfig>,
        size_info: SizeInfo,
        window_id: WindowId,
        proxy: EventLoopProxy<Event>,
        options: Option<&WindowOptions>,
        spawn: &SpawnOptions,
        title_override: Option<String>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut pty_config = config.pty_config();
        if let Some(opts) = options {
            opts.terminal_options.override_pty_config(&mut pty_config);
        }
        if let Some(cwd) = spawn.cwd.as_ref().filter(|p| p.is_dir()) {
            pty_config.working_directory = Some(cwd.clone());
        }
        let args = spawn.jcode_args();
        pty_config.env.extend(spawn.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        if !args.is_empty() {
            if let Some(shell) = pty_config.shell.take() {
                pty_config.shell = Some(shell.with_extra_args(args));
            }
        }
        let event_proxy = EventProxy::new(proxy, window_id);
        let mut term = Term::new(config.term_options(), &size_info, event_proxy.clone());
        term.set_cell_pixel_size(size_info.cell_width() as u16, size_info.cell_height() as u16);
        let terminal = Arc::new(FairMutex::new(term));

        if let Some(shell) = pty_config.shell.as_ref() {
            crate::config::jcode::ensure_jcode_server(shell.program());
        }
        let pty = tty::new(&pty_config, size_info.into(), window_id.into())?;
        #[cfg(not(windows))]
        let master_fd = {
            use std::os::unix::io::AsRawFd;
            pty.file().as_raw_fd()
        };
        #[cfg(not(windows))]
        let shell_pid = pty.child().id();
        #[cfg(not(windows))]
        let child_pid = shell_pid;
        #[cfg(windows)]
        let child_pid = pty.child_watcher().pid().map_or(0, |p| p.get());

        let event_loop = PtyEventLoop::new(
            Arc::clone(&terminal),
            event_proxy.clone(),
            pty,
            pty_config.drain_on_exit,
            config.debug.ref_test,
        )?;
        let loop_tx = event_loop.channel();
        // Terminal replies go straight back to this pane's PTY (see `EventProxy::bind_pty`).
        event_proxy.bind_pty(loop_tx.clone());
        let _io_thread = event_loop.spawn();
        let id = next_pane_id();
        session_store::note_spawn(id, Arc::as_ptr(&terminal) as usize, spawn);

        if config.cursor.style().blinking {
            event_proxy.send_event(TerminalEvent::CursorBlinkingChange.into());
        }

        Ok(Self {
            id,
            title: title_override.unwrap_or_else(|| "jcode".to_string()),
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
                stopq: Default::default(),
                #[cfg(not(windows))]
                master_fd,
                #[cfg(not(windows))]
                shell_pid,
                child_pid,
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

/// Launch options for new jcode terminal panes (project folder, model, provider).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpawnOptions {
    /// Working directory (project folder) for the new pane.
    pub cwd: Option<std::path::PathBuf>,
    /// `-m/--model` passed to jcode.
    pub model: Option<String>,
    /// `-p/--provider` passed to jcode.
    pub provider: Option<String>,
    /// Additional raw jcode arguments (e.g. `--resume <id>`).
    pub extra_args: Vec<String>,
    /// Extra environment for the jcode process (e.g. reasoning effort overrides).
    pub env: std::collections::BTreeMap<String, String>,
}

impl SpawnOptions {
    /// Build the jcode CLI argument list for these options.
    pub fn jcode_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(p) = self.provider.as_ref().filter(|s| !s.is_empty()) {
            args.push("--provider".into());
            args.push(p.clone());
        }
        if let Some(m) = self.model.as_ref().filter(|s| !s.is_empty()) {
            args.push("--model".into());
            args.push(m.clone());
        }
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

/// Live pane/tab payload transferred when detaching a pane or tab into its own OS window.
pub struct DetachPayload {
    pub title: String,
    pub root: PaneNode,
    pub focused_pane: PaneId,
    pub panes: HashMap<PaneId, Pane>,
    /// Live (possibly unsaved) studio profile of the source window, so a popped-out window
    /// keeps the same theme/font/opacity instead of reloading studio.toml from disk.
    pub profile: StudioProfile,
    /// Project folder / model / provider defaults of the source window.
    pub spawn_defaults: SpawnOptions,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneHeaderAction {
    SplitRight(PaneId),
    SplitDown(PaneId),
    Detach(PaneId),
    Close(PaneId),
    Focus(PaneId),
    /// Switch a jcode pane between terminal and harness view.
    ToggleView(PaneId),
}

#[derive(Clone, Debug)]
struct PaneHeaderHitZone {
    rect: PaneRect,
    action: PaneHeaderAction,
}

pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub panes: HashMap<PaneId, Pane>,
    pub profile: StudioProfile,
    pub profile_dirty: bool,
    /// Chrome (UI scale) cell size in pixels, synced from the display's UI glyph cache.
    /// `(0, 0)` falls back to the terminal cell size (tests, before the first sync).
    pub ui_cell: (f32, f32),
    pub tab_sort: TabSortMode,
    pub tab_bar: TabBarLayout,
    pub sidebar: SidebarLayout,
    pub status_bar: StatusBarLayout,
    pub last_dividers: Vec<DividerRect>,
    pub last_pane_rects: Vec<(PaneId, PaneRect)>,
    pane_header_hits: Vec<PaneHeaderHitZone>,
    /// "copy" badges on visible jcode code block / diff headers (rebuilt every frame).
    pub code_badges: Vec<code_blocks::CodeBadge>,
    /// Numbered code block / diff picker (copy_code_block_picker keybind).
    pub code_picker: code_picker::CodePicker,
    /// Keyboard modifiers as of the last ModifiersChanged (Ctrl+Click on images).
    pub modifiers: winit::keyboard::ModifiersState,
    /// A Ctrl+Click opened an image: swallow the matching release.
    pub image_click_down: bool,
    pub dragging_divider: Option<PaneId>,
    pub alt_scroll_locked: bool,
    /// Defaults applied to every new jcode pane (selected project folder, model, provider).
    pub spawn_defaults: SpawnOptions,
    save_flash_until: Option<Instant>,
    next_order: u64,
    /// Last cursor position in window pixels, used for chrome hover backgrounds.
    pub hover_pos: Option<(f32, f32)>,
    /// Set when the hovered chrome element changed and a redraw is needed.
    pub hover_dirty: bool,
    /// Cached git branch of the project folder (status bar).
    pub git_branch: chrome::GitBranchCache,
    /// Top-bar model picker pill + dropdown.
    pub model_picker: model_picker::ModelPicker,
    /// Project folders (sidebar PROJECTS, folder picker, new-project input).
    pub projects: projects::ProjectsState,
    /// Sidebar drag-resize / collapse animation state.
    pub sidebar_ui: sidebar_geom::SidebarUi,
    /// Tab strip drag (reorder / tear-off / merge) and right-click tab menu.
    pub tab_drag: tab_drag::TabDragState,
    /// Number of other jcode+ windows (set by the event processor), drives the Merge back action.
    pub peer_windows: usize,
    /// ACTIVE agents of the other jcode+ windows (set by the event processor).
    pub peer_agents: Vec<active_agents::ActiveAgent>,
    /// Another window is dragging a tab/window over this tab strip: highlight it as a drop target.
    pub drop_hover: bool,
    /// Stop / Queue composer popover and hit zones.
    pub stopq: stop_queue::StopqUi,
    /// Finished-turn tracker (notifications, Ctrl+Alt+J jump target).
    pub agent_notify: agent_notify::AgentNotify,
    /// Voice prompting session (Ctrl+Alt+D).
    pub dictation: dictation::Dictation,
    /// Resolved shortcut map (rebuilt only when `profile.keybinds` changes).
    pub keymap: keybinds::Keymap,
    /// Keyboard Shortcuts view + cheat sheet state.
    pub shortcuts: shortcuts_ui::ShortcutsUi,
    /// Workspace save / restore requests and toast.
    pub save_ui: session_store::SaveUi,
    /// Tokens / Skills / Plugins views (background data, prompts, context meter).
    pub ext: ext_views::ExtState,
    /// Theme Studio gallery / editor state.
    pub themes: theme_editor::ThemeStudioUi,
    /// Harness (T3-style chat) view of jcode panes.
    pub harness: harness::HarnessUi,
}

impl Workspace {
    /// Spawn a terminal pane using the workspace's current project/model defaults.
    pub fn spawn_default_pane(
        &self,
        config: &Rc<UiConfig>,
        size_info: SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> Result<Pane, Box<dyn std::error::Error>> {
        let title = self
            .spawn_defaults
            .cwd
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        Pane::spawn_terminal_opts(
            config,
            size_info,
            window_id,
            proxy.clone(),
            None,
            &self.spawn_defaults,
            title,
        )
    }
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
            profile: StudioProfile::load_or_default(),
            profile_dirty: true,
            ui_cell: (0.0, 0.0),
            tab_sort: TabSortMode::Manual,
            tab_bar: TabBarLayout::default(),
            sidebar: SidebarLayout::default(),
            status_bar: StatusBarLayout::default(),
            last_dividers: Vec::new(),
            last_pane_rects: Vec::new(),
            pane_header_hits: Vec::new(),
            code_badges: Vec::new(),
            code_picker: Default::default(),
            modifiers: Default::default(),
            image_click_down: false,
            dragging_divider: None,
            alt_scroll_locked: false,
            spawn_defaults: model_picker::spawn_defaults_from_profile(),
            save_flash_until: None,
            next_order: 1,
            hover_pos: None,
            hover_dirty: false,
            git_branch: chrome::GitBranchCache::default(),
            model_picker: Default::default(),
            projects: Default::default(),
            sidebar_ui: Default::default(),
            tab_drag: Default::default(),
            peer_windows: 0,
            peer_agents: Vec::new(),
            drop_hover: false,
            stopq: Default::default(),
            agent_notify: Default::default(),
            dictation: Default::default(),
            keymap: Default::default(),
            shortcuts: Default::default(),
            save_ui: Default::default(),
            ext: Default::default(),
            themes: Default::default(),
            harness: Default::default(),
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
            profile: payload.profile,
            profile_dirty: true,
            ui_cell: (0.0, 0.0),
            tab_sort: TabSortMode::Manual,
            tab_bar: TabBarLayout::default(),
            sidebar: SidebarLayout::default(),
            status_bar: StatusBarLayout::default(),
            last_dividers: Vec::new(),
            last_pane_rects: Vec::new(),
            pane_header_hits: Vec::new(),
            code_badges: Vec::new(),
            code_picker: Default::default(),
            modifiers: Default::default(),
            image_click_down: false,
            dragging_divider: None,
            alt_scroll_locked: false,
            spawn_defaults: payload.spawn_defaults,
            save_flash_until: None,
            next_order: 1,
            hover_pos: None,
            hover_dirty: false,
            git_branch: chrome::GitBranchCache::default(),
            model_picker: Default::default(),
            projects: Default::default(),
            sidebar_ui: Default::default(),
            tab_drag: Default::default(),
            peer_windows: 0,
            peer_agents: Vec::new(),
            drop_hover: false,
            stopq: Default::default(),
            agent_notify: Default::default(),
            dictation: Default::default(),
            keymap: Default::default(),
            shortcuts: Default::default(),
            save_ui: Default::default(),
            ext: Default::default(),
            themes: Default::default(),
            harness: Default::default(),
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

    pub fn attach_detached_tab(&mut self, payload: DetachPayload, target_window: WindowId) {
        for pane in payload.panes.values() {
            if let PaneKind::Terminal(tp) = &pane.kind {
                tp.event_proxy.retarget(target_window);
            }
        }
        self.insert_detached_tab(payload, None);
    }

    /// Insert a transferred tab at `index` (manual order) or append + re-sort, and focus it.
    /// Panes must already be retargeted to this window.
    pub fn insert_detached_tab(&mut self, mut payload: DetachPayload, index: Option<usize>) {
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
        match index {
            Some(i) => {
                let i = i.min(self.tabs.len());
                self.tabs.insert(i, tab);
                self.active_tab = i;
                self.tab_sort = TabSortMode::Manual;
            },
            None => {
                self.tabs.push(tab);
                self.active_tab = self.tabs.len() - 1;
                self.apply_tab_sort_preserving(tab_id);
            },
        }
        self.clear_active_unread();
    }

    pub fn set_active_title(&mut self, title: &str) {
        let id = self.active_pane_id();
        // Info views (Settings, Theme Studio, ...) keep their own titles.
        if self.panes.get(&id).is_some_and(|p| !p.is_terminal()) {
            return;
        }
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

    /// Minimal distraction-free single-pane mode (only active when all studio chrome is toggled off).
    pub fn is_stock_single_terminal(&self) -> bool {
        !self.tab_bar_visible()
            && !self.profile.show_sidebar
            && !self.profile.show_status_bar
            && !self.profile.show_pane_headers
            && self.tabs.len() == 1
            && self.tabs[0].root.leaf_count() == 1
            && self.active_pane().is_some_and(Pane::is_terminal)
            && !self.harness_on(self.active_pane_id())
    }

    pub fn tab_bar_visible(&self) -> bool {
        self.profile.show_top_bar || self.tabs.len() > 1
    }

    pub fn pane_header_height(&self, cell_h: f32) -> f32 {
        let multi = self.active_tab().root.leaf_count() > 1;
        if (self.profile.show_pane_headers || multi) && !self.is_stock_single_terminal() {
            (cell_h + 6.0).round().max(20.0)
        } else {
            0.0
        }
    }

    /// Chrome cell size: the UI glyph cache metrics, or the terminal cell before the first sync.
    pub fn ui_metrics(&self, window_size: &SizeInfo) -> (f32, f32) {
        ui_or_term(self.ui_cell, window_size)
    }

    /// First pane size: chrome sized from `ui_cell`, the grid from the terminal cell.
    pub fn initial_pane_size(
        window_size: &SizeInfo,
        ui_cell: (f32, f32),
        profile: &StudioProfile,
    ) -> SizeInfo {
        let cw = window_size.cell_width();
        let ch = window_size.cell_height();
        let (_, ui_ch) = ui_or_term(ui_cell, window_size);
        let top = if profile.show_top_bar { TabBarLayout::height_for_cell(ui_ch) } else { 0.0 };
        let bottom =
            if profile.show_status_bar { StatusBarLayout::height_for_cell(ui_ch) } else { 0.0 };
        let sidebar_w = sidebar_geom::target_width(profile, window_size.width());
        let stock_single = !profile.show_top_bar
            && !profile.show_sidebar
            && !profile.show_status_bar
            && !profile.show_pane_headers;
        if stock_single {
            return *window_size;
        }
        let margin = CANVAS_MARGIN_PX;
        let outer_w = (window_size.width() - sidebar_w - 2.0 * margin).round().max(cw * 4.0);
        let outer_h = (window_size.height() - top - bottom - 2.0 * margin).round().max(ch * 2.0);
        let header_h =
            if profile.show_pane_headers { (ui_ch + 6.0).round().max(20.0) } else { 0.0 };
        let header_h = header_h + stop_queue::footer_height(ui_ch);
        let border = 1.0;
        let (pad_x, pad_y) = profile.terminal_look.padding();
        let inner = PaneRect::new(
            0.0,
            0.0,
            (outer_w - 2.0 * (border + pad_x)).max(16.0),
            (outer_h - (2.0 * border + header_h + 2.0 * pad_y)).max(ch),
        );
        inner.to_size_info(cw, ch)
    }

    pub fn pane_inner_rect(&self, outer: PaneRect, cell_h: f32) -> PaneRect {
        if self.is_stock_single_terminal() {
            return outer;
        }
        // Pane headers are chrome (UI scale); `cell_h` (terminal) bounds the content height.
        let ui_ch = if self.ui_cell.1 > 0.0 { self.ui_cell.1 } else { cell_h };
        let header_h = self.pane_header_height(ui_ch);
        let footer_h = stop_queue::footer_height(ui_ch);
        let border = 1.0;
        let (pad_x, pad_y) = self.profile.terminal_look.padding();
        let x = (outer.x + border + pad_x).round();
        let y = (outer.y + border + header_h + pad_y).round();
        let w = (outer.width - 2.0 * (border + pad_x)).round().max(16.0);
        let h = (outer.height - (2.0 * border + header_h + footer_h + 2.0 * pad_y)).round().max(cell_h);
        PaneRect::new(x, y, w, h)
    }

    pub(crate) fn sidebar_rect(&self, window_size: &SizeInfo) -> PaneRect {
        let (_, ch) = self.ui_metrics(window_size);
        let top = if self.tab_bar_visible() { TabBarLayout::height_for_cell(ch) } else { 0.0 };
        let bottom =
            if self.profile.show_status_bar { StatusBarLayout::height_for_cell(ch) } else { 0.0 };
        let w = self.sidebar_ui.width(&self.profile, window_size.width());
        PaneRect::new(0.0, top, w, (window_size.height() - top - bottom).round().max(0.0))
    }

    pub fn content_bounds(&self, window_size: &SizeInfo) -> PaneRect {
        let (_, ch) = self.ui_metrics(window_size);
        let top = if self.tab_bar_visible() { TabBarLayout::height_for_cell(ch) } else { 0.0 };
        let bottom =
            if self.profile.show_status_bar { StatusBarLayout::height_for_cell(ch) } else { 0.0 };
        let sidebar = self.sidebar_rect(window_size);
        let margin = if self.is_stock_single_terminal() { 0.0 } else { CANVAS_MARGIN_PX };

        let x = (sidebar.width + margin).round();
        let y = (top + margin).round();
        let w = (window_size.width() - sidebar.width - 2.0 * margin)
            .round()
            .max(window_size.cell_width() * 4.0);
        let h = (window_size.height() - top - bottom - 2.0 * margin).round().max(ch * 2.0);
        PaneRect::new(x, y, w, h)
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

    pub fn open_or_focus_info_tab(&mut self, kind: InfoKind, ctx: &InfoContextSnapshot) {
        if let Some(idx) = self.tabs.iter().position(|t| {
            self.panes
                .get(&t.focused_pane)
                .is_some_and(|p| matches!(&p.kind, PaneKind::Info(info) if info.kind == kind))
        }) {
            self.select_tab(idx);
            return;
        }
        self.add_tab(Pane::new_info(kind, ctx));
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
        let target = self.active_tab().focused_pane;
        self.split_pane(target, new_pane, axis, after);
    }

    pub fn split_pane(&mut self, target: PaneId, new_pane: Pane, axis: SplitAxis, after: bool) {
        let new_id = new_pane.id;
        self.panes.insert(new_id, new_pane);
        let tab = self.active_tab_mut();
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

    pub fn close_active_pane(&mut self) -> bool {
        if self.tabs.is_empty() {
            return true;
        }
        let tab_idx = self.active_tab.min(self.tabs.len() - 1);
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
        if tab_idx >= self.tabs.len() {
            return self.tabs.is_empty();
        }
        if self.tabs[tab_idx].root.leaf_count() <= 1 {
            return self.close_tab(tab_idx);
        }
        if let Some(next_focus) = self.tabs[tab_idx].root.remove_pane(target) {
            self.tabs[tab_idx].focused_pane = next_focus;
            self.panes.remove(&target);
        }
        false
    }

    pub fn detach_active(&mut self) -> Option<DetachPayload> {
        let tab = self.active_tab();
        if tab.root.leaf_count() > 1 {
            let pane_id = tab.focused_pane;
            return self.detach_pane(pane_id);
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
                profile: self.profile.clone(),
                spawn_defaults: self.spawn_defaults.clone(),
            });
        }

        None
    }

    pub fn detach_pane(&mut self, pane_id: PaneId) -> Option<DetachPayload> {
        if self.active_tab().root.leaf_count() > 1 {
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
                profile: self.profile.clone(),
                spawn_defaults: self.spawn_defaults.clone(),
            });
        }
        self.detach_active()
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
        // Sidebar drag/animation: relayout every frame but resize PTYs at most every 50ms
        // (and only on column/line changes) to avoid a ConPTY resize storm.
        let allow_resize = self.sidebar_allow_pty_resize();

        for &(pane_id, outer_rect) in &rects {
            if !allow_resize {
                break;
            }
            let inner = self.pane_inner_rect(outer_rect, ch);
            let target_size = if stock_single { *window_size } else { inner.to_size_info(cw, ch) };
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
        // The Images view is itself the focused pane, so list every terminal's visible images.
        for pane in self.panes.values() {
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
            profile: self.profile.clone(),
        }
    }

    fn apply_studio_action(&mut self, action: &str) -> bool {
        match action {
            "custom:theme" => {
                let next = self.profile.theme.next();
                self.profile.set_builtin_theme(next);
                self.profile_dirty = true;
                true
            },
            "custom:ui_style" => {
                self.profile.ui_style = self.profile.ui_style.next();
                self.profile_dirty = true;
                true
            },
            "custom:terminal_look" => {
                self.profile.terminal_look = self.profile.terminal_look.next();
                self.profile_dirty = true;
                true
            },
            "custom:jcode_view" => {
                self.profile.jcode_view = self.profile.jcode_view.next();
                self.apply_jcode_view_default();
                self.profile_dirty = true;
                true
            },
            "custom:accent" => {
                self.profile.accent = self.profile.accent.next();
                self.profile_dirty = true;
                true
            },
            "custom:font_up" => {
                self.zoom(1);
                true
            },
            "custom:font_down" => {
                self.zoom(-1);
                true
            },
            "custom:font_reset" => {
                self.zoom(0);
                true
            },
            "custom:ui_scale" => {
                self.profile.ui_scale = self.profile.next_ui_scale();
                self.profile_dirty = true;
                true
            },
            "custom:sidebar" => {
                self.profile.show_sidebar = !self.profile.show_sidebar;
                true
            },
            "custom:topbar" => {
                self.profile.show_top_bar = !self.profile.show_top_bar;
                true
            },
            "custom:statusbar" => {
                self.profile.show_status_bar = !self.profile.show_status_bar;
                true
            },
            "custom:headers" => {
                self.profile.show_pane_headers = !self.profile.show_pane_headers;
                true
            },
            "custom:opacity" => {
                self.profile.opacity = if self.profile.opacity > 0.97 {
                    0.95
                } else if self.profile.opacity > 0.92 {
                    0.90
                } else if self.profile.opacity > 0.87 {
                    0.85
                } else {
                    1.0
                };
                self.profile_dirty = true;
                true
            },
            "custom:wheel" => {
                self.alt_scroll_locked = !self.alt_scroll_locked;
                true
            },
            "custom:icons" => {
                self.profile.icons = self.profile.icons.next();
                true
            },
            "custom:jcode_emoji" => {
                let hint = match icons::toggle_jcode_emoji() {
                    Ok(on) => format!("jcode emoji {}: open a new thread to apply", if on { "on" } else { "off" }),
                    Err(e) => format!("jcode config not saved: {e}"),
                };
                if let Some(Pane { kind: PaneKind::Info(info), .. }) = self.active_pane_mut() {
                    info.status_hint = hint;
                }
                true
            },
            "custom:save" => {
                self.request_workspace_save();
                self.save_flash_until = Some(Instant::now() + Duration::from_secs(2));
                true
            },
            "custom:shortcuts" => {
                let snap = self.info_snapshot();
                self.open_or_focus_info_tab(InfoKind::Shortcuts, &snap);
                true
            },
            "custom:theme_studio" => {
                self.open_theme_studio();
                true
            },
            "update:auto" => {
                self.profile.auto_update = !self.profile.auto_update;
                let on = self.profile.auto_update;
                crate::updater::set_auto(on);
                std::thread::spawn(move || {
                    let mut on_disk = crate::workspace::theme::StudioProfile::load_or_default();
                    on_disk.auto_update = on;
                    let _ = on_disk.save();
                });
                true
            },
            "update:check" => {
                crate::updater::activate();
                true
            },
            other if other.starts_with("voice:") => self.voice_action(other),
            other => self.session_action(other),
        }
    }

    /// Build `WorkspaceRenderOverlay` (studio canvas framing, top bar, sidebar, pane headers,
    /// split dividers, bottom customizer bar, and Info/Customize views).
    pub fn build_overlay(&mut self, window_size: &SizeInfo, _config: &UiConfig) -> WorkspaceRenderOverlay {
        self.sync_thread_titles();
        self.stopq_poll();
        self.ext_poll();
        self.dictation_poll();
        icons::set_style(self.profile.icons);
        if self.is_stock_single_terminal() {
            return WorkspaceRenderOverlay::default();
        }

        let mut overlay = WorkspaceRenderOverlay::default();
        let pal = self.profile.palette();
        overlay.transparent_text = pal.style.glossy;
        overlay.text_shadow = pal.style.text_shadow.then_some(pal.style.text_shadow_color);
        // Chrome is laid out on the UI scale cell, independent of the terminal zoom.
        let (cw, ch) = self.ui_metrics(window_size);
        let sidebar_rect = self.sidebar_rect(window_size);
        let bounds = self.content_bounds(window_size);

        // Outer studio canvas gutters around the pane bounds (painted in window_bg).
        let right_x = bounds.x + bounds.width;
        let bottom_y = bounds.y + bounds.height;
        let win_w = window_size.width();
        let win_h = window_size.height();
        let top_bar_h = if self.tab_bar_visible() { TabBarLayout::height_for_cell(ch) } else { 0.0 };
        let status_h =
            if self.profile.show_status_bar { StatusBarLayout::height_for_cell(ch) } else { 0.0 };
        // Glass themes let the blurred desktop tint the canvas gutters.
        let gutter_alpha = if pal.style.glossy { pal.style.bar_alpha } else { 1.0 };

        // Top gutter between top bar and pane bounds.
        if bounds.y > top_bar_h {
            overlay.rects.push(OverlayRect {
                x: sidebar_rect.width,
                y: top_bar_h,
                width: (win_w - sidebar_rect.width).max(0.0),
                height: bounds.y - top_bar_h,
                color: pal.window_bg,
                alpha: gutter_alpha,
            });
        }
        // Bottom gutter between pane bounds and status bar.
        if win_h - status_h > bottom_y {
            overlay.rects.push(OverlayRect {
                x: sidebar_rect.width,
                y: bottom_y,
                width: (win_w - sidebar_rect.width).max(0.0),
                height: (win_h - status_h - bottom_y).max(0.0),
                color: pal.window_bg,
                alpha: gutter_alpha,
            });
        }
        // Left gutter between sidebar and pane bounds.
        if bounds.x > sidebar_rect.width {
            overlay.rects.push(OverlayRect {
                x: sidebar_rect.width,
                y: bounds.y,
                width: bounds.x - sidebar_rect.width,
                height: bounds.height,
                color: pal.window_bg,
                alpha: gutter_alpha,
            });
        }
        // Right gutter.
        if win_w > right_x {
            overlay.rects.push(OverlayRect {
                x: right_x,
                y: bounds.y,
                width: win_w - right_x,
                height: bounds.height,
                color: pal.window_bg,
                alpha: gutter_alpha,
            });
        }

        // Split dividers (canvas background + crisp 1px hairline).
        for div in &self.last_dividers {
            overlay.rects.push(OverlayRect {
                x: div.rect.x,
                y: div.rect.y,
                width: div.rect.width,
                height: div.rect.height,
                color: pal.window_bg,
                alpha: gutter_alpha,
            });
            if div.rect.width > div.rect.height {
                overlay.rects.push(OverlayRect {
                    x: div.rect.x,
                    y: div.rect.y + (div.rect.height * 0.5).floor(),
                    width: div.rect.width,
                    height: 1.0,
                    color: pal.border,
                    alpha: 1.0,
                });
            } else {
                overlay.rects.push(OverlayRect {
                    x: div.rect.x + (div.rect.width * 0.5).floor(),
                    y: div.rect.y,
                    width: 1.0,
                    height: div.rect.height,
                    color: pal.border,
                    alpha: 1.0,
                });
            }
        }

        // Pane card borders, headers, mini controls, and info views.
        self.pane_header_hits.clear();
        self.harness_sync();
        self.harness_begin_frame();
        let mut harness_views: Vec<(PaneId, PaneRect, bool)> = Vec::new();
        let focused = self.active_pane_id();
        let mut snapshot = self.info_snapshot();
        snapshot.profile = self.profile.clone();
        let header_h = self.pane_header_height(ch);
        let rects_copy = self.last_pane_rects.clone();
        let mut shortcuts_view = None;
        let mut themes_view = None;
        let mut ext_view = None;

        for (pane_id, outer) in rects_copy {
            let is_focused = pane_id == focused;
            let border_col = if is_focused { pal.border_focus } else { pal.border };

            if pal.style.glossy {
                // Glass card: soft glow ring on focus, theme border, faint inner light edge.
                let st = &pal.style;
                if is_focused {
                    let glow = PaneRect::new(outer.x - 1.0, outer.y - 1.0, outer.width + 2.0, outer.height + 2.0);
                    chrome::rounded_frame_r(&mut overlay.rects, glow, st.glow, 0.35, st.radius);
                }
                let (bc, ba) = if is_focused {
                    (st.active_border, st.active_border_alpha)
                } else {
                    (st.outer_border, st.outer_border_alpha)
                };
                chrome::rounded_frame_r(&mut overlay.rects, outer, bc, ba, st.radius);
                let shine = PaneRect::new(outer.x + 1.0, outer.y + 1.0, outer.width - 2.0, outer.height - 2.0);
                chrome::rounded_frame_r(&mut overlay.rects, shine, st.highlight, st.edge_alpha, st.radius.saturating_sub(1));
            } else {
                // 1px rounded-look card frame around the pane.
                chrome::rounded_frame(&mut overlay.rects, outer, border_col);
            }

            // Optional minimal t3-style pane header.
            if header_h > 0.0 {
                let hdr_rect = PaneRect::new(outer.x + 1.0, outer.y + 1.0, (outer.width - 2.0).max(1.0), header_h);
                let hdr_bg = if is_focused { pal.pane_header_bg } else { pal.pane_bg };
                if pal.style.glossy {
                    let st = &pal.style;
                    let (top, bottom) = if is_focused {
                        (st.bar_top, chrome::mix(st.bar_bottom, st.bar_top, 0.35))
                    } else {
                        (st.status_top, st.status_bottom)
                    };
                    let body = PaneRect::new(hdr_rect.x + 1.0, hdr_rect.y + 1.0, hdr_rect.width - 2.0, hdr_rect.height - 2.0);
                    chrome::glossy_bar(&mut overlay.rects, body, top, bottom, true, st, 1.0);
                } else {
                    overlay.rects.push(OverlayRect {
                        x: hdr_rect.x + 1.0,
                        y: hdr_rect.y,
                        width: (hdr_rect.width - 2.0).max(1.0),
                        height: hdr_rect.height - 1.0,
                        color: hdr_bg,
                        alpha: 1.0,
                    });
                    overlay.rects.push(OverlayRect {
                        x: hdr_rect.x,
                        y: hdr_rect.y + 1.0,
                        width: hdr_rect.width,
                        height: (hdr_rect.height - 2.0).max(1.0),
                        color: hdr_bg,
                        alpha: 1.0,
                    });
                }
                overlay.rects.push(OverlayRect {
                    x: hdr_rect.x,
                    y: hdr_rect.y + hdr_rect.height - 1.0,
                    width: hdr_rect.width,
                    height: 1.0,
                    color: pal.border,
                    alpha: 1.0,
                });

                let text_y = (hdr_rect.y + (hdr_rect.height - ch) * 0.5).round().max(hdr_rect.y + 1.0);
                let pane = self.panes.get(&pane_id);
                let pane_title = pane.map(|p| p.title.as_str()).unwrap_or("jcode");
                let pane_icon = match pane.map(|p| &p.kind) {
                    Some(PaneKind::Info(info)) => icons::info_icon(info.kind),
                    _ => Icon::Thread,
                };

                // Right-aligned subtle icon buttons; background only on hover.
                let is_term = pane.is_some_and(Pane::is_terminal);
                let mut btns = vec![
                    (Icon::Close.glyph(), PaneHeaderAction::Close(pane_id), pal.danger),
                    (Icon::Popout.glyph(), PaneHeaderAction::Detach(pane_id), pal.text_muted),
                    ("\u{2500}", PaneHeaderAction::SplitDown(pane_id), pal.text_muted),
                    ("\u{2502}", PaneHeaderAction::SplitRight(pane_id), pal.text_muted),
                ];
                // Terminal -> harness switch. In harness view the status bar pill is the one switch back.
                if is_term && !self.harness_on(pane_id) {
                    btns.push(("\u{2630}", PaneHeaderAction::ToggleView(pane_id), pal.accent));
                }
                let mut bx = (hdr_rect.x + hdr_rect.width - 4.0).round();
                let btn_w = (cw * 2.0).round().max(16.0);
                for (sym, action, hover_fg) in btns {
                    if bx - btn_w < hdr_rect.x + 60.0 {
                        break;
                    }
                    bx -= btn_w + 2.0;
                    let r = PaneRect::new(bx, hdr_rect.y + 2.0, btn_w, (hdr_rect.height - 5.0).max(12.0));
                    let hovered = chrome::is_hover(self.hover_pos, r);
                    let (bg, fg) = if hovered {
                        let bg = pal.hover_on(hdr_bg);
                        chrome::rounded_rect(&mut overlay.rects, r, bg);
                        (bg, hover_fg)
                    } else {
                        (hdr_bg, pal.text_faint())
                    };
                    overlay.text.push(OverlayTextLine {
                        x: (r.x + (btn_w - chrome::text_px(icons::cells(sym), cw)) * 0.5).round().max(r.x + 1.0),
                        y: text_y,
                        text: sym.to_string(),
                        fg,
                        bg,
                    });
                    self.pane_header_hits.push(PaneHeaderHitZone { rect: r, action });
                }

                // Focus dot + title.
                let title_x = (hdr_rect.x + 8.0).round();
                let dot_fg = if is_focused { pal.accent } else { pal.border_focus };
                overlay.text.push(OverlayTextLine {
                    x: title_x,
                    y: text_y,
                    text: "\u{25cf}".to_string(),
                    fg: if is_focused { dot_fg } else { pal.text_faint() },
                    bg: hdr_bg,
                });
                let max_title_chars =
                    ((bx - title_x - cw * 2.0 - 6.0) / cw.max(1.0)).floor().max(1.0) as usize;
                overlay.text.push(OverlayTextLine {
                    x: (title_x + cw * 2.0).round(),
                    y: text_y,
                    text: icons::labeled(pane_icon.prefix(), pane_title, max_title_chars),
                    fg: if is_focused { pal.text_primary } else { pal.text_muted },
                    bg: hdr_bg,
                });
                self.pane_header_hits.push(PaneHeaderHitZone {
                    rect: PaneRect::new(hdr_rect.x, hdr_rect.y, (bx - hdr_rect.x).max(1.0), hdr_rect.height),
                    action: PaneHeaderAction::Focus(pane_id),
                });
            }

            // Inner padding fill around terminal / info content so card looks clean.
            if self.harness_on(pane_id) {
                harness_views.push((pane_id, self.harness_rect(outer, ch), is_focused));
                continue;
            }
            let inner = self.pane_inner_rect(outer, ch);
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                if let PaneKind::Info(info) = &mut pane.kind {
                    if info.kind == InfoKind::Shortcuts {
                        shortcuts_view = Some((inner, is_focused));
                        continue;
                    }
                    if info.kind == InfoKind::Themes {
                        themes_view = Some((inner, is_focused));
                        continue;
                    }
                    if ext_views::is_ext(info.kind) {
                        info.sync_ext(&self.ext.rows());
                        if is_focused {
                            ext_view = Some(inner);
                        }
                    } else if info.kind == InfoKind::Customize {
                        info.refresh(&snapshot);
                    } else {
                        info.refresh_if_stale(&snapshot);
                    }
                    info.render_overlay(
                        inner,
                        cw,
                        ch,
                        is_focused,
                        &pal,
                        &mut overlay.rects,
                        &mut overlay.text,
                    );
                }
            }
        }
        for (id, r, f) in harness_views {
            self.build_harness(id, r, f, cw, ch, &pal, &mut overlay);
        }
        self.build_shortcuts_view(shortcuts_view, cw, ch, &pal, &mut overlay);
        self.build_theme_studio(themes_view, cw, ch, &pal, &mut overlay);
        self.build_ext_overlay(ext_view, cw, ch, &pal, &mut overlay);

        // Top studio header & workspace tabs.
        if self.tab_bar_visible() {
            self.reserve_model_pill(cw);
            let chip_titles: Vec<String> = (0..self.tabs.len()).map(|i| self.tab_display_title(i)).collect();
            let chips: Vec<TabChip<'_>> = self
                .tabs
                .iter()
                .enumerate()
                .map(|(i, t)| TabChip {
                    index: i,
                    title: &chip_titles[i],
                    kind_tag: t.kind_tag(&self.panes),
                    active: i == self.active_tab,
                    has_unread: t.has_unread(&self.panes),
                })
                .collect();
            let project_name = self.tab_project_name(self.active_tab).or_else(|| {
                self.project_dir().as_deref().and_then(project_label)
            });
            let params = tab_bar::TabBarParams {
                window_width: win_w,
                cell_w: cw,
                cell_h: ch,
                chips: &chips,
                sidebar_open: self.profile.show_sidebar,
                project: project_name.as_deref(),
                hover: self.hover_pos,
                merge_back: self.peer_windows > 0,
            };
            self.tab_bar.build(&params, &pal, &mut overlay.rects, &mut overlay.text);
            drop(chips);
            self.build_model_pill(cw, ch, &pal, &mut overlay);
        }

        // Collapsible left T3-inspired sidebar.
        if self.profile.show_sidebar && sidebar_rect.width >= 8.0 {
            self.sync_projects_view();
            self.sidebar.usage = Some(usage::snapshot(self.sidebar.wake.as_ref()));
            self.sidebar.agents = self.all_agents();
            let side_opts = self.sidebar_opts();
            let side_tabs: Vec<SidebarTabItem<'_>> = self
                .tabs
                .iter()
                .enumerate()
                .map(|(i, t)| SidebarTabItem {
                    index: i,
                    title: &t.title,
                    active: i == self.active_tab,
                    has_unread: t.has_unread(&self.panes),
                    pane_count: t.root.leaf_count(),
                })
                .collect();
            self.sidebar.build(
                sidebar_rect,
                cw,
                ch,
                &side_tabs,
                self.profile.theme_label(),
                &side_opts,
                &pal,
                &mut overlay.rects,
                &mut overlay.text,
            );
        }

        // Bottom studio customizer & status strip.
        if self.profile.show_status_bar {
            let just_saved = self.save_flash_until.is_some_and(|t| t > Instant::now());
            let project_dir = self.project_dir();
            let branch = project_dir
                .as_ref()
                .and_then(|d| self.git_branch.branch_for(d));
            let path_s = project_dir.as_ref().map(|d| d.display().to_string());
            // The focused harness pane's details panel already shows the context meter.
            let panel_meter = self.harness_focused().is_some_and(|id| self.harness_panel_open(id));
            let context = self.ext.meter().filter(|_| !panel_meter).map(|m| (m.label(), m.frac()));
            let update_pill = crate::updater::pill();
            let params = status_bar::StatusBarParams {
                window_width: win_w,
                window_height: win_h,
                cell_w: cw,
                cell_h: ch,
                project_path: path_s.as_deref(),
                git_branch: branch.as_deref(),
                model: self.spawn_defaults.model.as_deref(),
                just_saved,
                tab_count: self.tabs.len(),
                pane_count: self.panes.len(),
                hover: self.hover_pos,
                theme_name: Some(self.profile.theme_label()),
                context: context.as_ref().map(|(l, f)| (l.as_str(), *f)),
                mouse_capture: self.active_terminal_pane().map(|_| !self.alt_scroll_locked),
                dictating: self.active_terminal_pane().map(|_| self.dictation.is_active()),
                update: update_pill.as_deref(),
                harness: self.active_terminal_pane().map(|_| self.harness_on(self.active_pane_id())),
            };
            self.status_bar.build(
                &params,
                &pal,
                &mut overlay.rects,
                &mut overlay.text,
            );
        }

        self.build_model_popup(window_size, &pal, &mut overlay);
        self.build_code_badges(window_size, &pal, &mut overlay);
        self.build_code_picker(window_size, &pal, &mut overlay);
        self.build_dictation_pill(window_size, &pal, &mut overlay);
        self.build_stopq_overlay(window_size, &pal, &mut overlay);
        self.build_tab_drag_overlay(win_w, win_h, cw, ch, &pal, &mut overlay);
        self.build_cheat_sheet(win_w, win_h, cw, ch, &pal, &mut overlay);
        self.build_save_toast(win_w, win_h, cw, ch, &pal, &mut overlay);
        overlay
    }

    pub fn build_pane_viewports(&self, window_size: &SizeInfo) -> Vec<(PaneId, PaneViewport)> {
        let cw = window_size.cell_width();
        let ch = window_size.cell_height();
        let focused = self.active_pane_id();
        self.last_pane_rects
            .iter()
            .filter_map(|&(id, outer)| {
                let pane = self.panes.get(&id)?;
                if !pane.is_terminal() || self.harness_on(id) {
                    return None;
                }
                let inner = self.pane_inner_rect(outer, ch);
                Some((
                    id,
                    PaneViewport {
                        x: inner.x,
                        y: inner.y,
                        size_info: inner.to_size_info(cw, ch),
                        focused: id == focused,
                    },
                ))
            })
            .collect()
    }
}

/// Display name of a project directory: its last component, or the drive (`F:`) for a root.
pub fn project_label(dir: &std::path::Path) -> Option<String> {
    if let Some(name) = dir.file_name() {
        let s = name.to_string_lossy().into_owned();
        return (!s.is_empty()).then_some(s);
    }
    let s = dir.to_string_lossy();
    let s = s.trim_end_matches(['\\', '/']);
    (!s.is_empty()).then(|| s.to_string())
}

/// UI cell when known, else the terminal cell of `window_size`.
fn ui_or_term(ui_cell: (f32, f32), window_size: &SizeInfo) -> (f32, f32) {
    if ui_cell.0 > 0.0 && ui_cell.1 > 0.0 {
        ui_cell
    } else {
        (window_size.cell_width(), window_size.cell_height())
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
    /// Move a whole tab to another / a new window (executed by the event `Processor`).
    /// `grab` is the cursor offset inside the dragged chip, used to place a new window.
    MoveTab { tab_id: TabId, target: tab_drag::TabMoveTarget, grab: (f32, f32) },
    /// Pull every tab of every other jcode+ window into this one.
    MergeAllWindows,
    /// ACTIVE row action on a pane that lives in another window (executed by the `Processor`).
    PeerAgent(PaneId, active_agents::AgentAction),
}

impl Workspace {
    #[allow(clippy::too_many_arguments)]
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
            // Swallow releases of picker shortcuts so kitty release sequences do not reach jcode.
            if self.picker_key_release(&key.logical_key)
                || self.stopq_key_release(&key.logical_key)
                || self.code_picker_key_release(&key.logical_key)
            {
                return WorkspaceInputResult::Consumed;
            }
            // Releases must not reach a jcode hidden behind the harness view.
            if self.harness_focused().is_some() {
                return WorkspaceInputResult::Consumed;
            }
            return WorkspaceInputResult::Ignored;
        }
        let mods = modifiers.state();
        if let Some(res) = self.shortcuts_modal_key(key, &mods) {
            return res;
        }
        if let Some(res) = self.themes_modal_key(key, &mods) {
            return res;
        }
        if self.stopq_key(key, mods) {
            return WorkspaceInputResult::Consumed;
        }
        if let Some(res) = self.tab_menu_key(&key.logical_key) {
            return res;
        }
        if self.projects_handle_key(key, config, window_size, window_id, proxy) {
            return WorkspaceInputResult::Consumed;
        }
        if self.model_picker_key(&key.logical_key, &mods) {
            return WorkspaceInputResult::Consumed;
        }
        if self.code_picker_key(&key.logical_key, &mods, window_id, proxy) {
            return WorkspaceInputResult::Consumed;
        }
        // Prompt typing in Tokens / Skills / Plugins goes before shortcuts.
        if let Some(res) = self.ext_key(key, &mods) {
            return res;
        }
        // Rebindable jcode+ shortcuts (keybinds registry, user overrides from studio.toml).
        if let Some(action) = self.keybind_action(key, &mods) {
            if let Some(res) = self.run_keybind_action(action, window_size, config, window_id, proxy) {
                return res;
            }
        }
        if let Some(res) = self.shortcuts_view_key(key, &mods) {
            return res;
        }
        if let Some(res) = self.themes_view_key(key, &mods, window_id, proxy, clipboard_copy) {
            return res;
        }
        if let Some(res) = self.harness_key(key, &mods) {
            return res;
        }

        // InfoPane / Customize keyboard controls when an info pane is focused.
        let snap = self.info_snapshot();
        let active_id = self.active_pane_id();
        let mut pending_action: Option<String> = None;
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
                        pending_action = info.selected_payload().map(str::to_string);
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

        if let Some(payload) = pending_action {
            self.execute_info_payload(&payload, window_size, config, window_id, proxy, clipboard_copy);
            return WorkspaceInputResult::Consumed;
        }

        // A bare "stop" typed into a jcode pane stops it instead of being sent as a prompt.
        if self.stopq_track_typing(key, mods) {
            return WorkspaceInputResult::Consumed;
        }

        WorkspaceInputResult::Ignored
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_info_payload(
        &mut self,
        payload: &str,
        window_size: &SizeInfo,
        config: &Rc<UiConfig>,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
        clipboard_copy: &mut dyn FnMut(&str),
    ) {
        if self.apply_studio_action(payload) {
            return;
        }
        if self.ext_payload(payload, window_size, config, window_id, proxy) {
            return;
        }
        if let Some(sess_id) = payload.strip_prefix("resume:") {
            self.open_thread(sess_id, config, *window_size, window_id, proxy);
            return;
        }
        if let Some(id) = payload.strip_prefix("image:").and_then(|id| id.parse::<u32>().ok()) {
            let hint = match self.image_by_id(id) {
                Some(img) => {
                    copy_media::spawn_copy(img, window_id, proxy.clone());
                    format!("Copying image #{id} to the clipboard")
                },
                None => format!("Image #{id} is no longer available"),
            };
            if let Some(PaneKind::Info(info)) = self.active_pane_mut().map(|p| &mut p.kind) {
                info.status_hint = hint;
            }
            return;
        }
        clipboard_copy(payload);
        if let Some(pane) = self.active_pane_mut() {
            if let PaneKind::Info(info) = &mut pane.kind {
                info.status_hint = format!("Copied: {payload}");
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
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
        clipboard_copy: &mut dyn FnMut(&str),
    ) -> WorkspaceInputResult {
        if state == ElementState::Released && button == MouseButton::Left && std::mem::take(&mut self.image_click_down) {
            return WorkspaceInputResult::Consumed;
        }
        if state == ElementState::Released && button == MouseButton::Left && self.themes_release() {
            return WorkspaceInputResult::Consumed;
        }
        if state == ElementState::Released
            && button == MouseButton::Left
            && self.sidebar_release(window_size)
        {
            return WorkspaceInputResult::Consumed;
        }
        if state == ElementState::Released && button == MouseButton::Left && self.dragging_divider.is_some() {
            self.dragging_divider = None;
            return WorkspaceInputResult::Consumed;
        }
        if state == ElementState::Released && button == MouseButton::Left {
            if let Some(res) = self.tab_drag_release() {
                return res;
            }
        }
        if state == ElementState::Pressed {
            if let Some(res) = self.tab_menu_click(px, py) {
                return res;
            }
        }
        if state == ElementState::Pressed && button == MouseButton::Right && self.tab_bar_visible() {
            if let Some(TabBarHit::SelectTab(i) | TabBarHit::CloseTab(i)) = self.tab_bar.hit_test(px, py) {
                self.open_tab_menu(i);
                return WorkspaceInputResult::Consumed;
            }
        }
        if state != ElementState::Pressed || button != MouseButton::Left {
            return WorkspaceInputResult::Ignored;
        }
        if self.shortcuts_press(px, py) {
            return WorkspaceInputResult::Consumed;
        }
        if self.themes_press(px, py) {
            return WorkspaceInputResult::Consumed;
        }
        if self.model_picker_click(px, py) {
            return WorkspaceInputResult::Consumed;
        }
        if self.code_picker_click(px, py, window_id, proxy) {
            return WorkspaceInputResult::Consumed;
        }
        if self.image_ctrl_click(px, py, window_size, window_id, proxy) {
            return WorkspaceInputResult::Consumed;
        }
        if self.stopq_click(px, py) {
            return WorkspaceInputResult::Consumed;
        }
        if self.code_badge_click(px, py, window_id, proxy) {
            return WorkspaceInputResult::Consumed;
        }
        if self.sidebar_press(px, py, window_size) {
            return WorkspaceInputResult::Consumed;
        }

        // 1. Top studio header / tab bar.
        if self.tab_bar_visible() {
            if let Some(hit) = self.tab_bar.hit_test(px, py) {
                match hit {
                    TabBarHit::ToggleSidebar => {
                        self.profile.show_sidebar = !self.profile.show_sidebar;
                    },
                    TabBarHit::SelectTab(i) => {
                        self.select_tab(i);
                        self.begin_tab_drag(i, px, py);
                    },
                    TabBarHit::CloseTab(i) => {
                        if self.close_tab(i) {
                            return WorkspaceInputResult::CloseWindow;
                        }
                    },
                    TabBarHit::NewTerminalTab => {
                        if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                            self.add_tab(pane);
                        }
                    },
                    TabBarHit::SplitRight => {
                        if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                            self.split_active_pane(pane, SplitAxis::Horizontal, true);
                        }
                    },
                    TabBarHit::SplitDown => {
                        if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                            self.split_active_pane(pane, SplitAxis::Vertical, true);
                        }
                    },
                    TabBarHit::OpenCustomize => {
                        let snap = self.info_snapshot();
                        self.open_or_focus_info_tab(InfoKind::Customize, &snap);
                    },
                    TabBarHit::CycleSort => self.cycle_tab_sort(),
                    TabBarHit::DetachActive => {
                        if let Some(payload) = self.detach_active() {
                            return WorkspaceInputResult::Detach(payload);
                        }
                    },
                    TabBarHit::MergeBack => {
                        return WorkspaceInputResult::MoveTab {
                            tab_id: self.active_tab().id,
                            target: tab_drag::TabMoveTarget::OtherWindow,
                            grab: (40.0, 12.0),
                        };
                    },
                }
                return WorkspaceInputResult::Consumed;
            }
        }

        // 2. Left studio sidebar.
        if self.profile.show_sidebar && self.sidebar.bounds.contains(px, py) {
            if let Some(hit) = self.sidebar.hit_test(px, py) {
                if self.sidebar_chrome_hit(&hit, window_size) {
                    return WorkspaceInputResult::Consumed;
                }
                match hit {
                    SidebarHit::NewSession => {
                        if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                            self.add_tab(pane);
                        }
                    },
                    SidebarHit::SelectTab(i) => self.select_tab(i),
                    SidebarHit::ResumeSession(id) => {
                        self.open_thread(&id, config, *window_size, window_id, proxy);
                    },
                    SidebarHit::OpenView(kind) => {
                        if ext_views::is_ext(kind) {
                            self.open_ext_view(kind);
                        } else {
                            let snap = self.info_snapshot();
                            self.open_or_focus_info_tab(kind, &snap);
                        }
                    },
                    SidebarHit::SplitRight => {
                        if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                            self.split_active_pane(pane, SplitAxis::Horizontal, true);
                        }
                    },
                    SidebarHit::SplitDown => {
                        if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                            self.split_active_pane(pane, SplitAxis::Vertical, true);
                        }
                    },
                    SidebarHit::CycleTheme => {
                        self.apply_studio_action("custom:theme");
                    },
                    SidebarHit::Project(hit) => {
                        self.handle_project_hit(hit, config, window_size, window_id, proxy);
                    },
                    SidebarHit::RefreshUsage => usage::refresh_now(),
                    SidebarHit::History(h) => {
                        self.handle_history_hit(h, config, *window_size, window_id, proxy);
                    },
                    SidebarHit::FocusAgent(id) if self.is_peer_agent(id) => {
                        return WorkspaceInputResult::PeerAgent(id, active_agents::AgentAction::Focus);
                    },
                    SidebarHit::StopAgent(id) if self.is_peer_agent(id) => {
                        return WorkspaceInputResult::PeerAgent(id, active_agents::AgentAction::Stop);
                    },
                    SidebarHit::ResumeAgent(id) if self.is_peer_agent(id) => {
                        return WorkspaceInputResult::PeerAgent(id, active_agents::AgentAction::Resume);
                    },
                    SidebarHit::FocusAgent(id) => {
                        self.focus_pane(id);
                    },
                    SidebarHit::StopAgent(id) => {
                        self.stopq_stop(id);
                    },
                    SidebarHit::ResumeAgent(id) => {
                        self.stopq_resume(id);
                    },
                    SidebarHit::ToggleSection(_)
                    | SidebarHit::ToggleCollapse
                    | SidebarHit::ExpandTo(_) => {},
                }
            }
            return WorkspaceInputResult::Consumed;
        }

        // 3. Bottom status & customizer strip.
        if self.profile.show_status_bar {
            if let Some(hit) = self.status_bar.hit_test(px, py) {
                let action = match hit {
                    StatusBarHit::CycleTheme => "custom:theme",
                    StatusBarHit::CycleAccent => "custom:accent",
                    StatusBarHit::FontSmaller => "custom:font_down",
                    StatusBarHit::FontLarger => "custom:font_up",
                    StatusBarHit::ToggleSidebar => "custom:sidebar",
                    StatusBarHit::TogglePaneHeaders => "custom:headers",
                    StatusBarHit::ToggleAltWheel => "custom:wheel",
                    StatusBarHit::SaveStudio => "custom:save",
                    StatusBarHit::OpenSettings => {
                        let snap = self.info_snapshot();
                        self.open_or_focus_info_tab(InfoKind::Customize, &snap);
                        return WorkspaceInputResult::Consumed;
                    },
                    StatusBarHit::OpenTokens => {
                        self.open_ext_view(InfoKind::Tokens);
                        return WorkspaceInputResult::Consumed;
                    },
                    StatusBarHit::Update => {
                        crate::updater::activate();
                        return WorkspaceInputResult::Consumed;
                    },
                    StatusBarHit::ToggleView => {
                        let _ = self.toggle_harness_focused();
                        return WorkspaceInputResult::Consumed;
                    },
                    StatusBarHit::Dictate => {
                        // The floating pill reports the state, so the toast text is dropped.
                        let _ = self.toggle_dictation();
                        return WorkspaceInputResult::Consumed;
                    },
                };
                self.apply_studio_action(action);
                return WorkspaceInputResult::Consumed;
            }
        }

        // 4. Pane header action pills ([|], [-], [↗], [×], focus).
        if let Some(hit) = self.pane_header_hits.iter().find(|h| h.rect.contains(px, py)).map(|h| h.action) {
            match hit {
                PaneHeaderAction::Focus(id) => {
                    self.active_tab_mut().focused_pane = id;
                    self.clear_active_unread();
                },
                PaneHeaderAction::ToggleView(id) => {
                    let on = !self.harness_on(id);
                    self.set_harness(id, on);
                },
                PaneHeaderAction::SplitRight(id) => {
                    if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                        self.split_pane(id, pane, SplitAxis::Horizontal, true);
                    }
                },
                PaneHeaderAction::SplitDown(id) => {
                    if let Ok(pane) = self.spawn_default_pane(config, *window_size, window_id, proxy) {
                        self.split_pane(id, pane, SplitAxis::Vertical, true);
                    }
                },
                PaneHeaderAction::Detach(id) => {
                    if let Some(payload) = self.detach_pane(id) {
                        return WorkspaceInputResult::Detach(payload);
                    }
                },
                PaneHeaderAction::Close(id) => {
                    let tab_idx = self.active_tab;
                    if self.close_pane_in_tab(tab_idx, id) {
                        return WorkspaceInputResult::CloseWindow;
                    }
                },
            }
            return WorkspaceInputResult::Consumed;
        }

        // 5. Split dividers.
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

        // 6. Click inside a pane: focus it, and if InfoPane handle sort/select/customize clicks.
        if self.harness_click(px, py) {
            return WorkspaceInputResult::Consumed;
        }
        let (cw, ch) = self.ui_metrics(window_size);
        let hit_pane = self.last_pane_rects.iter().find(|(_, r)| r.contains(px, py)).copied();
        if let Some((pane_id, outer_rect)) = hit_pane {
            let changed_focus = self.active_pane_id() != pane_id;
            self.active_tab_mut().focused_pane = pane_id;
            self.clear_active_unread();
            let inner_rect = self.pane_inner_rect(outer_rect, ch);
            let mut info_action: Option<String> = None;
            let mut is_info = false;
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                if let PaneKind::Info(info) = &mut pane.kind {
                    is_info = true;
                    if info.kind == InfoKind::Shortcuts {
                        self.shortcuts_click(px, py);
                        return WorkspaceInputResult::Consumed;
                    }
                    if info.kind == InfoKind::Themes {
                        self.themes_click(px, py, window_id, proxy, clipboard_copy);
                        return WorkspaceInputResult::Consumed;
                    }
                    info_action = info.handle_click(px, py, inner_rect, cw, ch);
                }
            }
            if is_info {
                if let Some(payload) = info_action {
                    self.execute_info_payload(
                        &payload,
                        window_size,
                        config,
                        window_id,
                        proxy,
                        clipboard_copy,
                    );
                }
                return WorkspaceInputResult::Consumed;
            }
            if changed_focus {
                return WorkspaceInputResult::Consumed;
            }
        }

        WorkspaceInputResult::Ignored
    }

    pub fn handle_cursor_moved(&mut self, px: f32, py: f32, window_size: &SizeInfo) -> bool {
        let prev_hover = self.hover_pos.replace((px, py));
        if self.themes_motion(px, py) {
            return true;
        }
        if self.model_picker_hover(px, py) || self.model_picker.is_open() {
            return true;
        }
        if self.code_picker_hover(px, py) || self.code_picker.is_open() {
            return true;
        }
        if let Some(redraw) = self.sidebar_motion(px, py, window_size) {
            return redraw;
        }
        if self.tab_drag.drag.is_some() {
            return self.tab_drag_motion(px, py, window_size.width(), window_size.height()).unwrap_or(false);
        }
        if self.tab_menu_open() {
            return self.tab_menu_hover(px, py);
        }
        if let Some(anchor) = self.dragging_divider {
            let bounds = self.content_bounds(window_size);
            return self.active_tab_mut().root.set_ratio_at_mouse(anchor, bounds, px, py, DIVIDER_PX);
        }
        if !self.is_stock_single_terminal() {
            // Redraw when entering/leaving a pane header control so hover backgrounds update.
            let hdr_hit = |p: Option<(f32, f32)>| {
                p.and_then(|(x, y)| {
                    self.pane_header_hits.iter().position(|h| h.rect.contains(x, y))
                })
            };
            if hdr_hit(prev_hover) != hdr_hit(Some((px, py))) {
                self.hover_dirty = true;
            }
            if self.stopq_hover_changed(prev_hover, (px, py)) {
                self.hover_dirty = true;
            }
            if self.harness_hover_changed(prev_hover, (px, py)) {
                self.hover_dirty = true;
            }
            let badge_hit = |p: Option<(f32, f32)>| {
                p.and_then(|(x, y)| self.code_badges.iter().position(|b| b.rect.contains(x, y)))
            };
            if badge_hit(prev_hover) != badge_hit(Some((px, py))) {
                self.hover_dirty = true;
            }
            let in_chrome = |p: Option<(f32, f32)>, ws: &Self| {
                p.is_some_and(|(x, y)| ws.point_in_chrome(x, y, window_size))
            };
            let now_in = in_chrome(Some((px, py)), self);
            if !now_in && in_chrome(prev_hover, self) {
                // Left the chrome: clear its hover highlight on next frame.
                self.hover_dirty = true;
            }
            if now_in {
                return true;
            }
        }
        false
    }

    /// Whether a window pixel lies on studio chrome (top bar, status bar, sidebar).
    fn point_in_chrome(&self, px: f32, py: f32, window_size: &SizeInfo) -> bool {
        let (_, ch) = self.ui_metrics(window_size);
        (self.tab_bar_visible() && py < TabBarLayout::height_for_cell(ch))
            || (self.profile.show_status_bar
                && py >= window_size.height() - StatusBarLayout::height_for_cell(ch))
            || (self.profile.show_sidebar && self.sidebar.bounds.contains(px, py))
    }

    /// Consume the pending hover-redraw flag.
    pub fn take_hover_dirty(&mut self) -> bool {
        std::mem::take(&mut self.hover_dirty)
    }

    /// Selected project folder for new panes, falling back to the process working directory.
    pub fn project_dir(&self) -> Option<std::path::PathBuf> {
        self.spawn_defaults.cwd.clone().or_else(|| std::env::current_dir().ok())
    }

    /// Project (folder) name of tab `idx`: the launch cwd of its focused terminal pane, else
    /// the window's project. `None` for info views.
    pub fn tab_project_name(&self, idx: usize) -> Option<String> {
        let tab = self.tabs.get(idx)?;
        let pane = self.panes.get(&tab.focused_pane)?;
        if !pane.is_terminal() {
            return None;
        }
        let dir = session_store::launch_cwd(pane.id).or_else(|| self.project_dir())?;
        project_label(&dir)
    }

    /// Tab chip / OS window title: `project / thread` (thread only when no project is known or
    /// the thread title already names it).
    pub fn tab_display_title(&self, idx: usize) -> String {
        let Some(tab) = self.tabs.get(idx) else { return String::new() };
        match self.tab_project_name(idx) {
            Some(p) if !tab.title.contains(&p) => format!("{p} / {}", tab.title),
            _ => tab.title.clone(),
        }
    }

    pub fn handle_mouse_wheel(&mut self, delta: MouseScrollDelta) -> bool {
        if self.model_picker_scroll(delta) {
            return true;
        }
        if self.code_picker_scroll(delta) {
            return true;
        }
        if self.shortcuts_wheel(delta) {
            return true;
        }
        if self.themes_wheel(delta) {
            return true;
        }
        // Left sidebar: scroll its section list (consumed even when it fits, so the terminal
        // underneath never scrolls from a wheel over the sidebar).
        if let Some((x, y)) = self.hover_pos {
            if self.profile.show_sidebar
                && !self.is_stock_single_terminal()
                && self.sidebar.bounds.width > 0.0
                && self.sidebar.bounds.contains(x, y)
            {
                self.sidebar.wheel(delta);
                return true;
            }
        }
        if self.harness_wheel(delta) {
            return true;
        }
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
    use crate::workspace::theme::StudioThemeId;

    fn test_info_pane(title: &str, kind: InfoKind) -> Pane {
        let ctx = InfoContextSnapshot {
            open_tabs: 1,
            open_panes: 1,
            alt_scroll_locked: false,
            active_images: vec![],
            jcode_home: None,
            profile: StudioProfile::default(),
        };
        let mut p = Pane::new_info(kind, &ctx);
        p.title = title.to_string();
        p
    }

    #[test]
    fn chrome_layout_follows_ui_cell_not_terminal_cell() {
        let mut ws = Workspace::from_initial_pane(test_info_pane("a", InfoKind::Diagnostics));
        ws.profile = StudioProfile::default();
        // Terminal zoomed way in (20x40 cells), UI cell 8x16.
        let win = SizeInfo::new(1200.0, 800.0, 20.0, 40.0, 0.0, 0.0, false);
        ws.ui_cell = (8.0, 16.0);
        let ui_top = TabBarLayout::height_for_cell(16.0);
        let ui_bottom = StatusBarLayout::height_for_cell(16.0);
        let bounds = ws.content_bounds(&win);
        assert_eq!(bounds.y, (ui_top + CANVAS_MARGIN_PX).round());
        assert_eq!(bounds.height, (800.0 - ui_top - ui_bottom - 2.0 * CANVAS_MARGIN_PX).round());
        assert!(ws.point_in_chrome(600.0, ui_top - 1.0, &win));
        assert!(!ws.point_in_chrome(600.0, ui_top + 20.0, &win));

        // UI scale changes chrome, terminal cell stays: pane grid shrinks only via the bounds.
        ws.ui_cell = (10.0, 20.0);
        let bigger = ws.content_bounds(&win);
        assert!(bigger.y > bounds.y && bigger.height < bounds.height);

        // Before the first sync the terminal cell is the fallback.
        ws.ui_cell = (0.0, 0.0);
        assert_eq!(ws.ui_metrics(&win), (20.0, 40.0));
    }

    #[test]
    fn initial_pane_grid_uses_terminal_cell() {
        let profile = StudioProfile::default();
        let win = SizeInfo::new(1200.0, 800.0, 10.0, 20.0, 0.0, 0.0, false);
        let a = Workspace::initial_pane_size(&win, (8.0, 16.0), &profile);
        assert_eq!(a.cell_width(), 10.0);
        let zoomed = SizeInfo::new(1200.0, 800.0, 20.0, 40.0, 0.0, 0.0, false);
        let b = Workspace::initial_pane_size(&zoomed, (8.0, 16.0), &profile);
        assert!(b.columns() < a.columns() && b.screen_lines() < a.screen_lines());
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

    #[test]
    fn close_active_pane_with_stale_tab_index_does_not_panic() {
        let p1 = test_info_pane("One", InfoKind::Diagnostics);
        let p2 = test_info_pane("Two", InfoKind::Graphics);
        let mut ws = Workspace::from_initial_pane(p1);
        ws.split_active_pane(p2, SplitAxis::Horizontal, true);
        // Index left behind by a tab move/merge in another window.
        ws.active_tab = 7;
        assert!(!ws.close_active_pane());
        assert_eq!(ws.tabs[0].root.leaf_count(), 1);
        // Last pane closes the last tab; further closes stay harmless.
        assert!(ws.close_active_pane());
        assert!(ws.tabs.is_empty());
        assert!(ws.close_active_pane());
    }

    #[test]
    fn studio_chrome_defaults_on_and_cycles_themes() {
        let p1 = test_info_pane("Main", InfoKind::Customize);
        let mut ws = Workspace::from_initial_pane(p1);
        assert!(ws.tab_bar_visible());
        assert!(ws.profile.show_sidebar);
        assert!(ws.profile.show_status_bar);
        assert!(!ws.is_stock_single_terminal());

        let initial_theme = ws.profile.theme;
        assert!(ws.apply_studio_action("custom:theme"));
        assert_ne!(ws.profile.theme, initial_theme);
        assert_eq!(StudioThemeId::T3Obsidian.next(), StudioThemeId::MidnightSlate);
    }

    #[test]
    fn settings_icons_row_cycles_style() {
        use crate::workspace::icons::IconStyle;
        let mut ws = Workspace::from_initial_pane(test_info_pane("Main", InfoKind::Customize));
        let start = ws.profile.icons;
        let mut seen = vec![start];
        for _ in 0..3 {
            assert!(ws.apply_studio_action("custom:icons"));
            seen.push(ws.profile.icons);
        }
        assert_eq!(ws.profile.icons, start);
        for s in IconStyle::ALL {
            assert!(seen.contains(&s));
        }
        let mut info = InfoPane::new(InfoKind::Customize);
        info.refresh(&ws.info_snapshot());
        let row = info.rows.iter().find(|r| r.payload.as_deref() == Some("custom:icons")).unwrap();
        assert_eq!(row.cells[0], "Icons");
        assert_eq!(row.cells[1], ws.profile.icons.label());
    }
}
