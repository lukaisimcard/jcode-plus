//! Terminal window context backed by `Workspace` (tabs, splits, detachable panes, info views).

use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::mem;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use glutin::config::Config as GlutinConfig;
use glutin::display::GetGlDisplay;
#[cfg(all(feature = "x11", not(any(target_os = "macos", windows))))]
use glutin::platform::x11::X11GlConfigExt;
use log::info;
use serde_json as json;
use winit::event::{Event as WinitEvent, Modifiers, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::raw_window_handle::HasDisplayHandle;
use winit::window::{Theme as WinitTheme, WindowId};

use alacritty_terminal::event::Event as TerminalEvent;
use alacritty_terminal::event_loop::Notifier;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::Direction;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{ClipboardType, Term, TermMode};

use crate::cli::{ParsedOptions, WindowOptions};
use crate::clipboard::Clipboard;
use crate::config::UiConfig;
use crate::display::window::Window;
use crate::display::{Display, PaneDraw, SizeInfo};
use crate::event::{
    ActionContext, Event, EventProxy, EventType, InlineSearchState, Mouse, SearchState,
    SharedDetachPayload, TouchPurpose,
};
#[cfg(unix)]
use crate::logging::LOG_TARGET_IPC_CONFIG;
use crate::message_bar::MessageBuffer;
use crate::scheduler::Scheduler;
use crate::workspace::{DetachPayload, Pane, PaneKind, Workspace, WorkspaceInputResult};
use crate::{input, renderer};

/// Event context for one individual Alacritty / jcode+ window.
pub struct WindowContext {
    pub message_buffer: MessageBuffer,
    pub display: Display,
    pub dirty: bool,
    pub workspace: Workspace,
    event_queue: Vec<WinitEvent<Event>>,
    /// Perf tracing: when the oldest unprocessed key press arrived / was written to the PTY,
    /// and whether PTY output has come back since (`JCODE_PLUS_PERF`).
    key_queued_at: Option<std::time::Instant>,
    pub key_written_at: Option<std::time::Instant>,
    pub key_echoed: bool,
    cursor_blink_timed_out: bool,
    prev_bell_cmd: Option<Instant>,
    modifiers: Modifiers,
    mouse: Mouse,
    touch: TouchPurpose,
    occluded: bool,
    preserve_title: bool,
    last_cursor_pos: (f32, f32),
    /// Studio profile last shared with the other windows; a difference after input handling
    /// is broadcast as `EventType::ProfileChanged` so every window stays on one live profile.
    shared_profile: crate::workspace::theme::StudioProfile,
    /// Last window position applied by a single-tab window drag (skip no-op moves).
    last_drag_pos: Option<(i32, i32)>,
    fallback_terminal: Arc<FairMutex<Term<EventProxy>>>,
    fallback_notifier: Notifier,
    fallback_search_state: SearchState,
    fallback_inline_search_state: InlineSearchState,
    window_config: ParsedOptions,
    config: Rc<UiConfig>,
}

impl WindowContext {
    /// Last cursor position in this window's client area (physical pixels).
    pub fn last_cursor_pos(&self) -> (f32, f32) {
        self.last_cursor_pos
    }
    /// Create initial window context that does bootstrapping the graphics API we're going to use.
    pub fn initial(
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<Event>,
        config: Rc<UiConfig>,
        mut options: WindowOptions,
    ) -> Result<Self, Box<dyn Error>> {
        let profile = crate::workspace::theme::StudioProfile::load_or_default();
        let mut profiled_cfg = (*config).clone();
        profile.apply_to_ui_config(&mut profiled_cfg);
        let config = Rc::new(profiled_cfg);

        let raw_display_handle = event_loop.display_handle().unwrap().as_raw();

        let mut identity = config.window.identity.clone();
        options.window_identity.override_identity_config(&mut identity);

        #[cfg(windows)]
        let window = Window::new(event_loop, &config, &identity, &mut options)?;
        #[cfg(windows)]
        let raw_window_handle = Some(window.raw_window_handle());

        #[cfg(not(windows))]
        let raw_window_handle = None;

        let gl_display = renderer::platform::create_gl_display(
            raw_display_handle,
            raw_window_handle,
            config.debug.prefer_egl,
        )?;
        let gl_config = renderer::platform::pick_gl_config(&gl_display, raw_window_handle)?;

        #[cfg(not(windows))]
        let window = Window::new(
            event_loop,
            &config,
            &identity,
            &mut options,
            #[cfg(all(feature = "x11", not(any(target_os = "macos", windows))))]
            gl_config.x11_visual(),
        )?;

        let gl_context =
            renderer::platform::create_gl_context(&gl_display, &gl_config, raw_window_handle)?;

        let display = Display::new(window, gl_context, &config, profile.ui_font_pt(), false)?;

        Self::new(display, config, options, proxy)
    }

    /// Create additional context with the graphics platform other windows are using.
    pub fn additional(
        gl_config: &GlutinConfig,
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<Event>,
        config: Rc<UiConfig>,
        mut options: WindowOptions,
        config_overrides: ParsedOptions,
        live_profile: Option<crate::workspace::theme::StudioProfile>,
    ) -> Result<Self, Box<dyn Error>> {
        // Share the running windows' live (possibly unsaved) profile; disk only for the first.
        let profile =
            live_profile.unwrap_or_else(crate::workspace::theme::StudioProfile::load_or_default);
        let mut profiled_cfg = (*config).clone();
        profile.apply_to_ui_config(&mut profiled_cfg);
        let config = Rc::new(profiled_cfg);

        let gl_display = gl_config.display();

        let mut identity = config.window.identity.clone();
        options.window_identity.override_identity_config(&mut identity);

        #[cfg(target_os = "macos")]
        let tabbed = options.window_tabbing_id.is_some();
        #[cfg(not(target_os = "macos"))]
        let tabbed = false;

        let window = Window::new(
            event_loop,
            &config,
            &identity,
            &mut options,
            #[cfg(all(feature = "x11", not(any(target_os = "macos", windows))))]
            gl_config.x11_visual(),
        )?;

        let raw_window_handle = window.raw_window_handle();
        let gl_context =
            renderer::platform::create_gl_context(&gl_display, gl_config, Some(raw_window_handle))?;

        let display = Display::new(window, gl_context, &config, profile.ui_font_pt(), tabbed)?;

        let mut window_context = Self::new(display, config, options, proxy)?;
        window_context.window_config = config_overrides;
        if window_context.workspace.profile != profile {
            window_context.workspace.profile = profile;
            window_context.workspace.profile_dirty = true;
            window_context.sync_studio_profile();
        }
        window_context.shared_profile = window_context.workspace.profile.clone();

        Ok(window_context)
    }

    /// Create a brand-new standalone OS window hosting a detached live tab/pane.
    ///
    /// `client_origin` places the top-left of the client area at that physical screen point
    /// (tear-off under the cursor); `None` lets the OS choose.
    pub fn from_detached(
        gl_config: &GlutinConfig,
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<Event>,
        config: Rc<UiConfig>,
        payload: DetachPayload,
        client_origin: Option<(i32, i32)>,
    ) -> Result<Self, Box<dyn Error>> {
        // Build the window with the source window's live theme/font/opacity, not the disk copy.
        let mut profiled_cfg = (*config).clone();
        payload.profile.apply_to_ui_config(&mut profiled_cfg);
        let config = Rc::new(profiled_cfg);
        let gl_display = gl_config.display();
        let mut identity = config.window.identity.clone();
        identity.title = payload.title.clone();
        let mut options = WindowOptions::default();

        let window = Window::new(
            event_loop,
            &config,
            &identity,
            &mut options,
            #[cfg(all(feature = "x11", not(any(target_os = "macos", windows))))]
            gl_config.x11_visual(),
        )?;

        // Place the client area at the requested screen point (still hidden at this point).
        if let Some((cx, cy)) = client_origin {
            let (dx, dy) = match (window.outer_position(), window.inner_position()) {
                (Some((ox, oy)), Some((ix, iy))) => (ix - ox, iy - oy),
                _ => (0, 0),
            };
            window.set_outer_position(cx - dx, cy - dy);
        }

        let raw_window_handle = window.raw_window_handle();
        let gl_context =
            renderer::platform::create_gl_context(&gl_display, gl_config, Some(raw_window_handle))?;

        let ui_pt = payload.profile.ui_font_pt();
        let display = Display::new(window, gl_context, &config, ui_pt, false)?;
        let win_id = display.window.id();

        let mut workspace = Workspace::from_detached(payload);
        workspace.ui_cell = display.ui_cell();
        workspace.retarget_window(win_id);
        let shared_profile = workspace.profile.clone();

        let fallback_proxy = EventProxy::new(proxy, win_id);
        let fallback_term =
            Arc::new(FairMutex::new(Term::new(config.term_options(), &display.size_info, fallback_proxy)));
        let fallback_notifier = Notifier::disconnected()?;

        let mut ctx = WindowContext {
            message_buffer: Default::default(),
            display,
            dirty: true,
            workspace,
            event_queue: Default::default(),
            key_queued_at: None,
            key_written_at: None,
            key_echoed: false,
            cursor_blink_timed_out: Default::default(),
            prev_bell_cmd: Default::default(),
            modifiers: Default::default(),
            mouse: Default::default(),
            touch: Default::default(),
            occluded: Default::default(),
            preserve_title: false,
            last_cursor_pos: (0.0, 0.0),
            shared_profile,
            last_drag_pos: None,
            fallback_terminal: fallback_term,
            fallback_notifier,
            fallback_search_state: Default::default(),
            fallback_inline_search_state: Default::default(),
            window_config: Default::default(),
            config,
        };
        ctx.sync_studio_profile();
        ctx.workspace.compute_layout_and_resize_ptys(&ctx.display.size_info);
        Ok(ctx)
    }

    /// Create a new terminal window context.
    fn new(
        display: Display,
        config: Rc<UiConfig>,
        options: WindowOptions,
        proxy: EventLoopProxy<Event>,
    ) -> Result<Self, Box<dyn Error>> {
        let preserve_title = options.window_identity.title.is_some();

        let profile = crate::workspace::theme::StudioProfile::load_or_default();
        let initial_pane_size =
            Workspace::initial_pane_size(&display.size_info, display.ui_cell(), &profile);

        info!(
            "PTY dimensions: {:?} x {:?}",
            initial_pane_size.screen_lines(),
            initial_pane_size.columns()
        );

        let win_id = display.window.id();
        // Launch the first jcode pane with the persisted model choice unless `-e` overrides it.
        let spawn = if options.terminal_options.command().is_none() {
            crate::workspace::model_picker::spawn_defaults_from_profile()
        } else {
            Default::default()
        };
        // Workspace restore (session_store) replaces the fresh first pane when stashed.
        let restored = crate::workspace::session_store::take_initial_workspace(
            &config,
            initial_pane_size,
            win_id,
            &proxy,
            &profile,
        );
        let mut workspace = match restored {
            Some(ws) => ws,
            None => Workspace::from_initial_pane(Pane::spawn_terminal_opts(
                &config,
                initial_pane_size,
                win_id,
                proxy.clone(),
                Some(&options),
                &spawn,
                None,
            )?),
        };
        workspace.ui_cell = display.ui_cell();
        let shared_profile = workspace.profile.clone();

        let fallback_proxy = EventProxy::new(proxy, win_id);
        let fallback_term =
            Arc::new(FairMutex::new(Term::new(config.term_options(), &display.size_info, fallback_proxy)));
        let fallback_notifier = Notifier::disconnected()?;

        let mut ctx = WindowContext {
            preserve_title,
            display,
            workspace,
            config,
            cursor_blink_timed_out: Default::default(),
            prev_bell_cmd: Default::default(),
            message_buffer: Default::default(),
            window_config: Default::default(),
            event_queue: Default::default(),
            key_queued_at: None,
            key_written_at: None,
            key_echoed: false,
            modifiers: Default::default(),
            occluded: Default::default(),
            mouse: Default::default(),
            touch: Default::default(),
            dirty: Default::default(),
            last_cursor_pos: (0.0, 0.0),
            shared_profile,
            last_drag_pos: None,
            fallback_terminal: fallback_term,
            fallback_notifier,
            fallback_search_state: Default::default(),
            fallback_inline_search_state: Default::default(),
        };
        let pal = ctx.workspace.profile.palette();
        ctx.display.window.set_theme(Some(if pal.is_light {
            WinitTheme::Light
        } else {
            WinitTheme::Dark
        }));
        ctx.workspace.profile_dirty = false;
        ctx.workspace.compute_layout_and_resize_ptys(&ctx.display.size_info);
        Ok(ctx)
    }

    /// Update the terminal window to the latest config.
    pub fn update_config(&mut self, new_config: Rc<UiConfig>) {
        let old_config = mem::replace(&mut self.config, new_config);

        self.config = self.window_config.override_config_rc(self.config.clone());

        self.display.update_config(&self.config);
        self.workspace.set_options_all(&self.config);

        if (old_config.cursor.thickness() - self.config.cursor.thickness()).abs() > f32::EPSILON {
            self.display.pending_update.set_cursor_dirty();
        }

        if old_config.font != self.config.font {
            let scale_factor = self.display.window.scale_factor as f32;
            if self.display.font_size == old_config.font.size().scale(scale_factor) {
                self.display.font_size = self.config.font.size().scale(scale_factor);
            }

            let font = self.config.font.clone().with_size(self.display.font_size);
            self.display.pending_update.set_font(font);
        }

        self.display.window.set_theme(self.config.window.theme());

        let window_config = &old_config.window;
        if window_config.padding(1.) != self.config.window.padding(1.)
            || window_config.dynamic_padding != self.config.window.dynamic_padding
            || window_config.resize_increments != self.config.window.resize_increments
        {
            self.display.pending_update.dirty = true;
        }

        if !self.preserve_title
            && (!self.config.window.dynamic_title
                || self.display.window.title() == old_config.window.identity.title)
        {
            self.display.window.set_title(self.config.window.identity.title.clone());
        }

        let opaque = self.config.window_opacity() >= 1.;

        #[cfg(target_os = "macos")]
        self.display.window.set_has_shadow(opaque);

        #[cfg(target_os = "macos")]
        self.display.window.set_option_as_alt(self.config.window.option_as_alt());

        self.display.window.set_transparent(!opaque);
        self.display.window.set_blur(self.config.window.blur);
        self.display.hint_state.update_alphabet(self.config.hints.alphabet());

        let event = Event::new(TerminalEvent::CursorBlinkingChange.into(), None);
        self.event_queue.push(event.into());

        self.dirty = true;
    }

    #[cfg(unix)]
    pub fn config(&self) -> &UiConfig {
        &self.config
    }

    #[cfg(unix)]
    pub fn reset_window_config(&mut self, config: Rc<UiConfig>) {
        self.message_buffer.remove_target(LOG_TARGET_IPC_CONFIG);
        self.window_config.clear();
        self.update_config(config);
    }

    #[cfg(unix)]
    pub fn add_window_config(&mut self, config: Rc<UiConfig>, options: &ParsedOptions) {
        self.message_buffer.remove_target(LOG_TARGET_IPC_CONFIG);
        self.window_config.extend_from_slice(options);
        self.update_config(config);
    }

    /// Draw the window (stock single-pane fast path or multi-pane/tabbed/overlay path).
    pub fn draw(&mut self, scheduler: &mut Scheduler) {
        let _frame = alacritty_terminal::perf::span("frame");
        self.display.window.requested_redraw = false;

        if self.occluded {
            return;
        }

        self.dirty = false;
        self.display.process_renderer_update();

        if !self.display.visual_bell.completed() {
            if self.display.window.has_frame {
                self.display.window.request_redraw();
            } else {
                self.dirty = true;
            }
        }

        // Deliver finished folder-picker results (woken via Wakeup from the picker thread).
        self.workspace.poll_projects(&self.config, &self.display.size_info);
        // Theme store changes (focus re-scan) and theme file dialogs.
        if self.workspace.poll_themes() {
            self.sync_studio_profile();
            self.dirty = true;
        }
        // Sidebar collapse/expand animation: keep frames coming (vsync-paced via the Frame
        // timer) only while it runs.
        if self.workspace.sidebar_tick() {
            self.dirty = true;
        }
        self.workspace.compute_layout_and_resize_ptys(&self.display.size_info);
        let overlay_span = alacritty_terminal::perf::span("overlay");
        // Chrome is rebuilt from workspace state every frame; a bug there should cost one frame
        // of chrome, not the whole app (and every running jcode session with it).
        let (workspace, size_info, config) = (&mut self.workspace, &self.display.size_info, &self.config);
        #[cfg(windows)]
        let overlay = crate::panic::recoverable("workspace overlay", || {
            workspace.build_overlay(size_info, config)
        });
        #[cfg(not(windows))]
        let overlay = Some(workspace.build_overlay(size_info, config));
        self.display.set_workspace_overlay(overlay.unwrap_or_default());
        drop(overlay_span);

        if self.workspace.is_stock_single_terminal() {
            let active_id = self.workspace.active_pane_id();
            if let Some(pane) = self.workspace.panes.get_mut(&active_id) {
                if let PaneKind::Terminal(tp) = &mut pane.kind {
                    let terminal = tp.terminal.lock();
                    self.display.draw(
                        terminal,
                        scheduler,
                        &self.message_buffer,
                        &self.config,
                        &mut tp.search_state,
                    );
                    self.after_draw_gpu_check();
                    return;
                }
            }
        }

        let viewports = self.workspace.build_pane_viewports(&self.display.size_info);
        let mut search_tmp = self
            .workspace
            .active_terminal_pane_mut()
            .map(|tp| mem::take(&mut tp.search_state));

        {
            let lock_span = alacritty_terminal::perf::span("pane_locks");
            let mut draws: Vec<PaneDraw<'_, EventProxy>> = Vec::with_capacity(viewports.len());
            for (pane_id, viewport) in viewports {
                if let Some(pane) = self.workspace.panes.get(&pane_id) {
                    if let PaneKind::Terminal(tp) = &pane.kind {
                        draws.push(PaneDraw { terminal: tp.terminal.lock(), viewport });
                    }
                }
            }

            drop(lock_span);
            let _panes_span = alacritty_terminal::perf::span("draw_panes");
            let search_ref = search_tmp.as_mut().unwrap_or(&mut self.fallback_search_state);
            self.display.draw_panes(
                draws,
                scheduler,
                &self.message_buffer,
                &self.config,
                search_ref,
            );
        }

        if let (Some(taken), Some(tp)) = (search_tmp, self.workspace.active_terminal_pane_mut()) {
            tp.search_state = taken;
        }
        if self.key_echoed {
            if let Some(t) = self.key_written_at.take() {
                alacritty_terminal::perf::record("key_to_frame", t.elapsed());
            }
            self.key_echoed = false;
        }

        self.after_draw_gpu_check();
    }

    /// After a frame: keep frames coming while GL is being rebuilt and tell the user when
    /// recovery keeps failing (the PTYs are unaffected either way).
    fn after_draw_gpu_check(&mut self) {
        use crate::display::gpu_recovery::{GpuNotice, MESSAGE_TARGET};
        use crate::message_bar::{Message, MessageType};

        if self.display.gl_pending() {
            // The deferred Frame timer redraws only dirty windows.
            self.dirty = true;
        }

        let Some(notice) = self.display.take_gpu_notice() else { return };
        #[cfg(windows)]
        let log = format!(" Details: {}", crate::panic::crash_log_path().display());
        #[cfg(not(windows))]
        let log = String::new();
        let (text, ty) = match notice {
            GpuNotice::GaveUp { failures, error } => (
                format!(
                    "GPU rendering failed {failures} times in a row ({error}); retrying every few \
                     seconds. Terminals keep running.{log}"
                ),
                MessageType::Error,
            ),
            GpuNotice::Recovered { failures } => {
                (format!("Rendering recovered after {failures} GPU resets.{log}"), MessageType::Warning)
            },
        };
        let mut message = Message::new(text, ty);
        message.set_target(MESSAGE_TARGET.to_owned());
        self.message_buffer.remove_target(MESSAGE_TARGET);
        // Route through the event loop so the message bar is laid out like any other message.
        match self.workspace.active_terminal_pane() {
            Some(tp) => tp.event_proxy.send_event(EventType::Message(message)),
            None => {
                self.message_buffer.push(message);
                self.display.pending_update.dirty = true;
            },
        }
        self.dirty = true;
    }

    fn sync_studio_profile(&mut self) {
        if !self.workspace.profile_dirty {
            return;
        }
        self.workspace.profile_dirty = false;
        let mut next_cfg = (*self.config).clone();
        self.workspace.profile.apply_to_ui_config(&mut next_cfg);
        let pal = self.workspace.profile.palette();
        self.update_config(Rc::new(next_cfg));
        self.sync_ui_font();
        self.display.window.set_theme(Some(if pal.is_light {
            WinitTheme::Light
        } else {
            WinitTheme::Dark
        }));
    }

    /// Apply the profile's UI scale to the chrome glyph cache and workspace layout metrics.
    fn sync_ui_font(&mut self) {
        self.display.set_ui_font_pt(self.workspace.profile.ui_font_pt(), &self.config);
        if self.workspace.ui_cell != self.display.ui_cell() {
            self.workspace.ui_cell = self.display.ui_cell();
            self.dirty = true;
        }
    }

    /// Profile to broadcast when input handling changed this window's live profile.
    pub fn take_profile_change(&mut self) -> Option<crate::workspace::theme::StudioProfile> {
        if self.workspace.profile == self.shared_profile {
            return None;
        }
        self.shared_profile = self.workspace.profile.clone();
        Some(self.shared_profile.clone())
    }

    /// Adopt a profile changed in another window (theme, font, opacity, sidebar, model picks).
    pub fn apply_shared_profile(&mut self, profile: &crate::workspace::theme::StudioProfile) {
        // Sidebar open/collapsed state is per window: opening or closing it in one window must
        // not open or close it in the others.
        let mut profile = profile.clone();
        profile.show_sidebar = self.workspace.profile.show_sidebar;
        profile.sidebar_collapsed = self.workspace.profile.sidebar_collapsed;
        let profile = &profile;
        if self.workspace.profile == *profile {
            self.shared_profile = profile.clone();
            return;
        }
        let old = mem::replace(&mut self.workspace.profile, profile.clone());
        self.shared_profile = profile.clone();
        let ws = &mut self.workspace;
        if old.last_model != profile.last_model || old.last_provider != profile.last_provider {
            ws.spawn_defaults.provider = profile.last_provider.clone();
            ws.spawn_defaults.model = profile.last_model.clone();
        }
        if old.last_effort != profile.last_effort {
            use crate::workspace::effort_picker as ep;
            let level = profile.last_effort.as_deref().and_then(ep::normalize);
            ws.model_picker.effort.picked = level;
            ws.spawn_defaults.env.retain(|k, _| k != ep::ANTHROPIC_ENV && k != ep::OPENAI_ENV);
            if let Some(level) = level {
                ws.spawn_defaults.env.extend(ep::spawn_env(level));
            }
        }
        ws.profile_dirty = true;
        self.sync_studio_profile();
        self.dirty = true;
        if self.display.window.has_frame {
            self.display.window.request_redraw();
        }
    }

    fn dispatch_workspace_result(
        &mut self,
        res: WorkspaceInputResult,
        event_proxy: &EventLoopProxy<Event>,
    ) -> bool {
        match res {
            WorkspaceInputResult::Ignored => false,
            WorkspaceInputResult::Consumed => {
                self.dirty = true;
                true
            },
            WorkspaceInputResult::Detach(payload) => {
                let shared = SharedDetachPayload(Arc::new(parking_lot::Mutex::new(Some(payload))));
                let _ = event_proxy.send_event(Event::new(EventType::DetachWorkspace(shared), None));
                self.dirty = true;
                true
            },
            WorkspaceInputResult::AttachWindow => {
                if let Some(payload) = self.workspace.detach_active() {
                    let shared =
                        SharedDetachPayload(Arc::new(parking_lot::Mutex::new(Some(payload))));
                    let _ = event_proxy.send_event(Event::new(
                        EventType::AttachToOtherWindow { from: self.id(), payload: shared },
                        None,
                    ));
                }
                self.dirty = true;
                true
            },
            WorkspaceInputResult::CloseWindow => {
                self.display.window.hold = false;
                let _ = event_proxy.send_event(Event::new(
                    TerminalEvent::Exit.into(),
                    self.id(),
                ));
                true
            },
            WorkspaceInputResult::MoveTab { tab_id, target, grab } => {
                let _ = event_proxy.send_event(Event::new(
                    EventType::MoveTab { from: self.id(), tab_id, target, grab },
                    None,
                ));
                self.dirty = true;
                true
            },
            WorkspaceInputResult::MergeAllWindows => {
                let _ = event_proxy
                    .send_event(Event::new(EventType::MergeAllWindows { into: self.id() }, None));
                self.dirty = true;
                true
            },
            WorkspaceInputResult::PeerAgent(pane, action) => {
                let _ = event_proxy.send_event(Event::new(EventType::PeerAgent { pane, action }, None));
                self.dirty = true;
                true
            },
        }
    }

    /// While the single tab of this window is dragged, move the OS window with the cursor.
    ///
    /// Called at most once per event batch (not per `CursorMoved`), and only issues a move when
    /// the target position changed, so the synthetic motion produced by moving the window under
    /// a still cursor can not feed back into an endless move loop.
    fn follow_window_drag(&mut self) {
        let Some((gx, gy)) = self.workspace.window_drag_grab() else {
            self.last_drag_pos = None;
            return;
        };
        let inner = self.display.window.inner_position();
        let outer = self.display.window.outer_position();
        let (sx, sy) = crate::workspace::tab_drag::screen_cursor(inner, self.last_cursor_pos);
        let (dx, dy) = match (outer, inner) {
            (Some((ox, oy)), Some((ix, iy))) => (ix - ox, iy - oy),
            _ => (0, 0),
        };
        let chip = self
            .workspace
            .tab_drag
            .drag
            .as_ref()
            .and_then(|d| self.workspace.tab_index(d.tab_id))
            .and_then(|i| self.workspace.tab_bar.chip_rect(i))
            .map_or((0.0, 0.0), |r| (r.x, r.y));
        let cx = sx - (chip.0 + gx).round() as i32;
        let cy = sy - (chip.1 + gy).round() as i32;
        let target = (cx - dx, cy - dy);
        if outer == Some(target) || self.last_drag_pos == Some(target) {
            return;
        }
        self.last_drag_pos = Some(target);
        self.display.window.set_outer_position(target.0, target.1);
    }

    fn active_pane_viewport(&self) -> (SizeInfo, (f64, f64)) {
        let active_id = self.workspace.active_pane_id();
        if !self.workspace.is_stock_single_terminal() {
            if let Some(&(_, outer)) =
                self.workspace.last_pane_rects.iter().find(|&&(id, _)| id == active_id)
            {
                let cw = self.display.size_info.cell_width();
                let ch = self.display.size_info.cell_height();
                let inner = self.workspace.pane_inner_rect(outer, ch);
                return (inner.to_size_info(cw, ch), (inner.x as f64, inner.y as f64));
            }
        }
        (self.display.size_info, (0.0, 0.0))
    }

    /// Process events for this terminal window.
    pub fn handle_event(
        &mut self,
        #[cfg(target_os = "macos")] event_loop: &ActiveEventLoop,
        event_proxy: &EventLoopProxy<Event>,
        clipboard: &mut Clipboard,
        scheduler: &mut Scheduler,
        event: WinitEvent<Event>,
    ) {
        match event {
            WinitEvent::AboutToWait
            | WinitEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. } => {
                if self.event_queue.is_empty() {
                    return;
                }
            },
            event => {
                if self.key_queued_at.is_none()
                    && alacritty_terminal::perf::enabled()
                    && matches!(
                        &event,
                        WinitEvent::WindowEvent { event: WindowEvent::KeyboardInput { event: k, .. }, .. }
                            if k.state == winit::event::ElementState::Pressed
                    )
                {
                    self.key_queued_at = Some(std::time::Instant::now());
                }
                self.event_queue.push(event);
                return;
            },
        }

        let win_id = self.id();
        let queued = mem::take(&mut self.event_queue);
        let mut passthrough = Vec::with_capacity(queued.len());
        let mut drag_moved = false;

        for ev in queued {
            match &ev {
                WinitEvent::WindowEvent { event: WindowEvent::ModifiersChanged(mods), .. } => {
                    self.modifiers = *mods;
                    self.workspace.modifiers = mods.state();
                    passthrough.push(ev);
                },
                // Never keep a tab/window drag alive without focus: the release may go elsewhere.
                WinitEvent::WindowEvent { event: WindowEvent::Focused(false), .. } => {
                    self.workspace.agent_notify.window_focused = false;
                    if self.workspace.cancel_tab_drag("focus lost") {
                        self.dirty = true;
                    }
                    passthrough.push(ev);
                },
                // Hot-reload edited theme files (background scan, wakes this window).
                WinitEvent::WindowEvent { event: WindowEvent::Focused(true), .. } => {
                    self.workspace.agent_notify.window_focused = true;
                    self.workspace.clear_active_unread();
                    self.workspace.themes_on_focus(win_id, event_proxy);
                    passthrough.push(ev);
                },
                WinitEvent::WindowEvent { event: WindowEvent::DroppedFile(path), .. }
                    if crate::workspace::theme_editor::is_theme_path(path) =>
                {
                    if self.workspace.themes_drop_file(path) {
                        self.sync_studio_profile();
                        self.dirty = true;
                    }
                },
                WinitEvent::WindowEvent { event: WindowEvent::CursorMoved { position, .. }, .. } => {
                    self.last_cursor_pos = (position.x as f32, position.y as f32);
                    // A lost button release must not leave a drag (or a window chasing the
                    // cursor) alive: verify the physical button state on every drag motion.
                    if self.workspace.tab_drag_in_progress()
                        && !crate::workspace::tab_drag::left_button_down()
                        && self.workspace.cancel_tab_drag("button up without release event")
                    {
                        self.dirty = true;
                        continue;
                    }
                    if self.workspace.handle_cursor_moved(
                        self.last_cursor_pos.0,
                        self.last_cursor_pos.1,
                        &self.display.size_info,
                    ) {
                        self.dirty = true;
                        drag_moved = true;
                        // Picker / slider drags in Theme Studio preview live.
                        self.sync_studio_profile();
                    } else {
                        if self.workspace.take_hover_dirty() {
                            self.dirty = true;
                        }
                        // Harness view: the mouse belongs to the native chat, not the hidden jcode.
                        if !self.workspace.harness_at(self.last_cursor_pos.0, self.last_cursor_pos.1) {
                            passthrough.push(ev);
                        }
                    }
                },
                WinitEvent::WindowEvent {
                    event: WindowEvent::MouseInput { state, button, .. },
                    ..
                } => {
                    let res = self.workspace.handle_mouse_input(
                        *state,
                        *button,
                        self.last_cursor_pos.0,
                        self.last_cursor_pos.1,
                        &self.display.size_info,
                        &self.config,
                        win_id,
                        event_proxy,
                        &mut |text| clipboard.store(ClipboardType::Clipboard, text.to_string()),
                    );
                    self.sync_studio_profile();
                    if !self.dispatch_workspace_result(res, event_proxy) {
                        passthrough.push(ev);
                    }
                },
                WinitEvent::WindowEvent { event: WindowEvent::Ime(winit::event::Ime::Commit(text)), .. }
                    if self.workspace.harness_focused().is_some() =>
                {
                    self.workspace.harness_text(text);
                    self.dirty = true;
                },
                WinitEvent::WindowEvent {
                    event: WindowEvent::MouseWheel { delta, .. }, ..
                } => {
                    let ctrl = self.modifiers.state().control_key();
                    if ctrl && self.workspace.zoom_wheel(*delta) {
                        self.sync_studio_profile();
                        self.dirty = true;
                    } else if ctrl {
                        // At a zoom bound: still swallow so the terminal does not scroll.
                    } else if self.workspace.handle_mouse_wheel(*delta) {
                        self.dirty = true;
                    } else {
                        passthrough.push(ev);
                    }
                },
                WinitEvent::WindowEvent {
                    event: WindowEvent::KeyboardInput { event: key_ev, is_synthetic: false, .. },
                    ..
                } => {
                    let res = self.workspace.handle_key_input(
                        key_ev,
                        &self.modifiers,
                        &self.display.size_info,
                        &self.config,
                        win_id,
                        event_proxy,
                        &mut |text| clipboard.store(ClipboardType::Clipboard, text.to_string()),
                    );
                    self.sync_studio_profile();
                    if !self.dispatch_workspace_result(res, event_proxy) {
                        passthrough.push(ev);
                    }
                },
                WinitEvent::UserEvent(user_ev) => {
                    if let EventType::Terminal(TerminalEvent::Title(title)) = user_ev.payload() {
                        self.workspace.set_active_title(title);
                    }
                    passthrough.push(ev);
                },
                _ => passthrough.push(ev),
            }
        }

        if drag_moved {
            self.follow_window_drag();
        }

        // jcode turns that finished while unwatched: unread dot, urgency, toast / OS notification.
        let finished = self.workspace.agent_notify_poll();
        for f in &finished {
            use crate::workspace::agent_notify::Visibility;
            self.dirty = true;
            match f.visibility {
                Visibility::Away => {
                    self.display.window.set_urgent(true);
                    crate::notify::dispatch_notification(&f.os_title(), &f.os_body(), 1, false);
                },
                Visibility::Background => {
                    let ev = EventType::WorkspaceToast(Some(f.toast()));
                    let _ = event_proxy.send_event(Event::new(ev, win_id));
                },
                Visibility::Watching => (),
            }
        }

        if let Some(profile) = self.take_profile_change() {
            let _ = event_proxy.send_event(Event::new(
                EventType::ProfileChanged { from: win_id, profile: Box::new(profile) },
                None,
            ));
        }
        crate::workspace::session_store::after_input(&mut self.workspace, win_id, event_proxy, scheduler);

        let (pane_size_info, pane_origin) = self.active_pane_viewport();
        if let Some(resize) = self.workspace.sidebar_ui.take_cursor_change() {
            self.display.window.set_mouse_cursor(if resize {
                winit::window::CursorIcon::EwResize
            } else {
                winit::window::CursorIcon::Default
            });
        }
        let alt_scroll_locked = self.workspace.alt_scroll_locked;
        let seen_jcode = self.workspace.focused_or_any_terminal_pane_mut().is_some_and(|tp| tp.stopq.seen_jcode);

        let tp = self.workspace.focused_or_any_terminal_pane_mut();
        let (term_arc, notifier, search_state, inline_search_state, cursor_blink_timed_out, master_fd, shell_pid) =
            if let Some(tp) = tp {
                (
                    Arc::clone(&tp.terminal),
                    &mut tp.notifier,
                    &mut tp.search_state,
                    &mut tp.inline_search_state,
                    &mut tp.cursor_blink_timed_out,
                    {
                        #[cfg(not(windows))]
                        { tp.master_fd }
                        #[cfg(windows)]
                        { 0usize }
                    },
                    {
                        #[cfg(not(windows))]
                        { tp.shell_pid }
                        #[cfg(windows)]
                        { 0u32 }
                    },
                )
            } else {
                (
                    Arc::clone(&self.fallback_terminal),
                    &mut self.fallback_notifier,
                    &mut self.fallback_search_state,
                    &mut self.fallback_inline_search_state,
                    &mut self.cursor_blink_timed_out,
                    {
                        #[cfg(not(windows))]
                        { 0 }
                        #[cfg(windows)]
                        { 0usize }
                    },
                    0u32,
                )
            };

        let _ = (master_fd, shell_pid);
        let mut terminal = term_arc.lock();
        let old_is_searching = search_state.history_index.is_some();

        let context = ActionContext {
            cursor_blink_timed_out,
            prev_bell_cmd: &mut self.prev_bell_cmd,
            message_buffer: &mut self.message_buffer,
            inline_search_state,
            search_state,
            modifiers: &mut self.modifiers,
            notifier,
            display: &mut self.display,
            pane_size_info,
            pane_origin,
            alt_scroll_locked,
            seen_jcode,
            mouse: &mut self.mouse,
            touch: &mut self.touch,
            dirty: &mut self.dirty,
            occluded: &mut self.occluded,
            terminal: &mut terminal,
            #[cfg(not(windows))]
            master_fd,
            #[cfg(not(windows))]
            shell_pid,
            preserve_title: self.preserve_title,
            config: &self.config,
            event_proxy,
            #[cfg(target_os = "macos")]
            event_loop,
            clipboard,
            scheduler,
        };
        let mut processor = input::Processor::new(context);

        for ev in passthrough {
            processor.handle_event(ev);
        }
        if let Some(t) = self.key_queued_at.take() {
            alacritty_terminal::perf::record("key_to_pty", t.elapsed());
            self.key_written_at = Some(t);
            self.key_echoed = false;
        }

        if self.display.pending_update.dirty {
            Self::submit_display_update(
                &mut terminal,
                &mut self.display,
                notifier,
                &self.message_buffer,
                search_state,
                old_is_searching,
                &self.config,
            );
            let cw = self.display.size_info.cell_width() as u16;
            let ch = self.display.size_info.cell_height() as u16;
            terminal.set_cell_pixel_size(cw, ch);
            drop(terminal);
            // DPI changes re-scale the chrome font too (no-op when the pixel size is unchanged).
            self.display.rescale_ui_font(&self.config);
            self.workspace.ui_cell = self.display.ui_cell();
            self.workspace.set_cell_pixel_size_all(cw, ch);
            self.workspace.compute_layout_and_resize_ptys(&self.display.size_info);
            self.dirty = true;
            terminal = term_arc.lock();
        }

        if self.dirty || self.mouse.hint_highlight_dirty {
            self.dirty |= self.display.update_highlighted_hints(
                &terminal,
                &self.config,
                &self.mouse,
                self.modifiers.state(),
            );
            self.mouse.hint_highlight_dirty = false;
        }
        drop(terminal);

        // OS window / taskbar title: `project / thread` of the active tab.
        if !self.preserve_title && self.config.window.dynamic_title && !self.workspace.tabs.is_empty() {
            let title = self.workspace.tab_display_title(self.workspace.active_tab);
            if !title.is_empty() && self.display.window.title() != title {
                self.display.window.set_title(title);
            }
        }

        if self.dirty
            && self.display.window.has_frame
            && !self.occluded
            && !matches!(event, WinitEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. })
        {
            self.display.window.request_redraw();
        }
    }

    pub fn id(&self) -> WindowId {
        self.display.window.id()
    }

    pub fn write_ref_test_results(&self) {
        let term_arc = self
            .workspace
            .active_terminal_pane()
            .map(|tp| Arc::clone(&tp.terminal))
            .unwrap_or_else(|| Arc::clone(&self.fallback_terminal));
        let mut grid = term_arc.lock().grid().clone();
        grid.initialize_all();
        grid.truncate();

        let serialized_grid = json::to_string(&grid).expect("serialize grid");

        let size_info = &self.display.size_info;
        let size = TermSize::new(size_info.columns(), size_info.screen_lines());
        let serialized_size = json::to_string(&size).expect("serialize size");

        let serialized_config = format!("{{\"history_size\":{}}}", grid.history_size());

        File::create("./grid.json")
            .and_then(|mut f| f.write_all(serialized_grid.as_bytes()))
            .expect("write grid.json");

        File::create("./size.json")
            .and_then(|mut f| f.write_all(serialized_size.as_bytes()))
            .expect("write size.json");

        File::create("./config.json")
            .and_then(|mut f| f.write_all(serialized_config.as_bytes()))
            .expect("write config.json");
    }

    fn submit_display_update(
        terminal: &mut Term<EventProxy>,
        display: &mut Display,
        notifier: &mut Notifier,
        message_buffer: &MessageBuffer,
        search_state: &mut SearchState,
        old_is_searching: bool,
        config: &UiConfig,
    ) {
        let num_lines = terminal.screen_lines();
        let cursor_at_bottom = terminal.grid().cursor.point.line + 1 == num_lines;
        let origin_at_bottom = if terminal.mode().contains(TermMode::VI) {
            terminal.vi_mode_cursor.point.line == num_lines - 1
        } else {
            search_state.direction == Direction::Left
        };

        display.handle_update(terminal, notifier, message_buffer, search_state, config);

        let new_is_searching = search_state.history_index.is_some();
        if !old_is_searching && new_is_searching {
            let display_offset = terminal.grid().display_offset();
            if display_offset == 0 && cursor_at_bottom && !origin_at_bottom {
                terminal.scroll_display(Scroll::Delta(1));
            } else if display_offset != 0 && origin_at_bottom {
                terminal.scroll_display(Scroll::Delta(-1));
            }
        }
    }
}
