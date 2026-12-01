//! Whole-workspace save / restore (status bar "Save", autosave, restore on launch).
//!
//! `workspace.json` in the jcode+ config dir holds every window (geometry, tabs in order,
//! active tab, split trees) and every pane (a jcode terminal with its session id and launch
//! options, or an info view). jcode panes are resumed with `jcode --resume <id>` in their
//! folder, the same path `Workspace::open_thread` uses. Missing sessions or folders fall back
//! to a fresh jcode pane. File IO runs on background threads; only the final save at exit
//! (the process is about to end) writes synchronously.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use winit::dpi::PhysicalSize;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::cli::WindowOptions;
use crate::config::UiConfig;
use crate::config::jcode::studio_config_dir;
use crate::display::window::Window;
use crate::display::{OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::event::{Event, EventType};
use crate::scheduler::{Scheduler, TimerId, Topic};
use crate::window_context::WindowContext;
use crate::workspace::effort_picker as ep;
use crate::workspace::info_pane::{InfoContextSnapshot, InfoKind};
use crate::workspace::layout::{PaneId, PaneNode, PaneRect, SplitAxis};
use crate::workspace::status_bar::StatusBarLayout;
use crate::workspace::theme::{StudioPalette, StudioProfile};
use crate::workspace::{DetachPayload, Pane, PaneKind, SpawnOptions, Workspace, chrome, threads};

pub const FILE_NAME: &str = "workspace.json";
const VERSION: u32 = 1;
/// Autosave this long after the last structural change (debounced).
pub const AUTOSAVE_DELAY: Duration = Duration::from_secs(5);
/// How long the "Saved ..." / restore toast stays up.
pub const TOAST_TIME: Duration = Duration::from_secs(4);

// ---------------------------------------------------------------------------------------------
// Snapshot model (serde)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSnapshot {
    pub version: u32,
    /// Unix seconds.
    pub saved_at: u64,
    pub windows: Vec<WindowSnapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSnapshot {
    /// Outer frame top-left, physical screen pixels.
    pub position: Option<(i32, i32)>,
    /// Client area size, physical pixels.
    pub size: Option<(u32, u32)>,
    pub maximized: bool,
    /// Monitor name (informational; restore checks the position is on some monitor).
    pub monitor: Option<String>,
    pub active_tab: usize,
    pub sidebar: SidebarSnapshot,
    /// Window defaults for new panes (project folder, model, provider, effort).
    pub defaults: LaunchSnapshot,
    pub tabs: Vec<TabSnapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarSnapshot {
    pub visible: bool,
    pub collapsed: bool,
    pub width_px: f32,
}

/// jcode launch options of a pane (or a window's defaults).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSnapshot {
    pub title: String,
    /// Focused pane as an index into the tab's leaves (depth-first order).
    pub focused: usize,
    pub root: NodeSnapshot,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeSnapshot {
    Leaf(PaneSnapshot),
    Split { axis: Axis, ratio: f32, first: Box<NodeSnapshot>, second: Box<NodeSnapshot> },
}

impl Default for NodeSnapshot {
    fn default() -> Self {
        Self::Leaf(PaneSnapshot::default())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Side by side (left | right).
    Horizontal,
    /// Stacked (top / bottom).
    Vertical,
}

impl From<SplitAxis> for Axis {
    fn from(a: SplitAxis) -> Self {
        match a {
            SplitAxis::Horizontal => Self::Horizontal,
            SplitAxis::Vertical => Self::Vertical,
        }
    }
}

impl From<Axis> for SplitAxis {
    fn from(a: Axis) -> Self {
        match a {
            Axis::Horizontal => Self::Horizontal,
            Axis::Vertical => Self::Vertical,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneKindSnapshot {
    #[default]
    Jcode,
    /// Info view by name (`sessions`, `tasks`, `graphics`, `settings`, `diagnostics`).
    Info(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneSnapshot {
    pub kind: PaneKindSnapshot,
    pub title: String,
    pub launch: LaunchSnapshot,
    /// jcode session resumed with `--resume <id>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Filled by `validate` off the UI thread before restoring.
    #[serde(skip)]
    pub check: PaneCheck,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaneCheck {
    pub checked: bool,
    pub session_ok: bool,
    pub cwd_ok: bool,
}

fn info_name(kind: InfoKind) -> &'static str {
    match kind {
        InfoKind::Sessions => "sessions",
        InfoKind::Tasks => "tasks",
        InfoKind::Graphics => "graphics",
        InfoKind::Customize => "settings",
        InfoKind::Diagnostics => "diagnostics",
        InfoKind::Shortcuts => "shortcuts",
        InfoKind::Tokens => "tokens",
        InfoKind::Skills => "skills",
        InfoKind::Plugins => "plugins",
        InfoKind::Themes => "themes",
    }
}

fn info_kind(name: &str) -> Option<InfoKind> {
    Some(match name {
        "sessions" => InfoKind::Sessions,
        "tasks" => InfoKind::Tasks,
        "graphics" => InfoKind::Graphics,
        "settings" | "customize" => InfoKind::Customize,
        "diagnostics" => InfoKind::Diagnostics,
        "shortcuts" => InfoKind::Shortcuts,
        "tokens" => InfoKind::Tokens,
        "skills" => InfoKind::Skills,
        "plugins" => InfoKind::Plugins,
        "themes" => InfoKind::Themes,
        _ => return None,
    })
}

impl LaunchSnapshot {
    pub fn from_spawn(s: &SpawnOptions) -> Self {
        Self {
            cwd: s.cwd.clone(),
            model: s.model.clone(),
            provider: s.provider.clone(),
            effort: s.env.get(ep::ANTHROPIC_ENV).or_else(|| s.env.get(ep::OPENAI_ENV)).cloned(),
        }
    }

    pub fn to_spawn(&self) -> SpawnOptions {
        let env = self
            .effort
            .as_deref()
            .and_then(ep::normalize)
            .map(|l| ep::spawn_env(l).into_iter().collect())
            .unwrap_or_default();
        SpawnOptions {
            cwd: self.cwd.clone(),
            model: self.model.clone(),
            provider: self.provider.clone(),
            extra_args: Vec::new(),
            env,
        }
    }
}

impl NodeSnapshot {
    fn for_each_pane<'a>(&'a self, f: &mut dyn FnMut(&'a PaneSnapshot)) {
        match self {
            Self::Leaf(p) => f(p),
            Self::Split { first, second, .. } => {
                first.for_each_pane(f);
                second.for_each_pane(f);
            },
        }
    }

    fn for_each_pane_mut(&mut self, f: &mut dyn FnMut(&mut PaneSnapshot)) {
        match self {
            Self::Leaf(p) => f(p),
            Self::Split { first, second, .. } => {
                first.for_each_pane_mut(f);
                second.for_each_pane_mut(f);
            },
        }
    }
}

impl WorkspaceSnapshot {
    pub fn new(windows: Vec<WindowSnapshot>) -> Self {
        let saved_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Self { version: VERSION, saved_at, windows }
    }

    /// (windows, tabs, jcode threads).
    pub fn counts(&self) -> (usize, usize, usize) {
        let tabs = self.windows.iter().map(|w| w.tabs.len()).sum();
        let mut threads = 0;
        for tab in self.windows.iter().flat_map(|w| &w.tabs) {
            tab.root.for_each_pane(&mut |p| threads += usize::from(p.kind == PaneKindSnapshot::Jcode));
        }
        (self.windows.len(), tabs, threads)
    }

    /// Toast text, e.g. "Saved 2 windows, 3 tabs, 4 threads".
    pub fn summary(&self, verb: &str) -> String {
        let (w, t, j) = self.counts();
        format!("{verb} {}, {}, {}", plural(w, "window"), plural(t, "tab"), plural(j, "thread"))
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

// ---------------------------------------------------------------------------------------------
// Pane launch registry (pane -> spawn options), pane -> session mapping
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Registry {
    launches: HashMap<PaneId, SpawnOptions>,
    /// Terminal `Arc` address -> pane, so a dropped pane can be forgotten.
    by_ptr: HashMap<usize, PaneId>,
}

fn registry() -> MutexGuard<'static, Registry> {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    REG.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Remember how terminal pane `id` was launched (hook in `Pane::spawn_terminal_opts`).
pub fn note_spawn(id: PaneId, terminal_ptr: usize, spawn: &SpawnOptions) {
    let mut reg = registry();
    reg.launches.insert(id, spawn.clone());
    reg.by_ptr.insert(terminal_ptr, id);
}

/// A terminal pane was dropped (its jcode process is gone): forget it everywhere.
pub fn pane_dropped(terminal_ptr: usize) {
    let id = {
        let mut reg = registry();
        let id = reg.by_ptr.remove(&terminal_ptr);
        if let Some(id) = id {
            reg.launches.remove(&id);
        }
        id
    };
    if let Some(id) = id {
        threads::forget_pane(id);
    }
}

fn launch_of(id: PaneId) -> Option<SpawnOptions> {
    registry().launches.get(&id).cloned()
}

/// Working directory terminal pane `id` was launched in, if one was given.
pub fn launch_cwd(id: PaneId) -> Option<PathBuf> {
    registry().launches.get(&id).and_then(|s| s.cwd.clone())
}

/// jcode session id of terminal pane `id` (linked thread, else its `--resume` id).
pub fn pane_session(id: PaneId) -> Option<String> {
    session_for(threads::pane_thread(id), launch_of(id).as_ref())
}

/// Session id of a pane: the thread `threads` linked to it (resumed, or a new pane matched to
/// the session it created), else the `--resume <id>` it was launched with.
pub fn session_for(linked: Option<String>, launch: Option<&SpawnOptions>) -> Option<String> {
    linked
        .or_else(|| {
            let args = &launch?.extra_args;
            let i = args.iter().position(|a| a == "--resume")?;
            args.get(i + 1).cloned()
        })
        .filter(|s| !s.is_empty())
}

fn pane_snapshot(pane: &Pane) -> PaneSnapshot {
    match &pane.kind {
        PaneKind::Info(info) => PaneSnapshot {
            kind: PaneKindSnapshot::Info(info_name(info.kind).into()),
            title: pane.title.clone(),
            ..Default::default()
        },
        PaneKind::Terminal(_) => {
            let launch = launch_of(pane.id);
            let session_id = session_for(threads::pane_thread(pane.id), launch.as_ref());
            let mut l = launch.as_ref().map(LaunchSnapshot::from_spawn).unwrap_or_default();
            if l.cwd.is_none() {
                l.cwd = session_id.as_deref().and_then(threads::thread).and_then(|t| t.working_dir);
            }
            PaneSnapshot {
                kind: PaneKindSnapshot::Jcode,
                title: pane.title.clone(),
                launch: l,
                session_id,
                check: PaneCheck::default(),
            }
        },
    }
}

fn node_snapshot(node: &PaneNode, panes: &HashMap<PaneId, Pane>) -> NodeSnapshot {
    match node {
        PaneNode::Leaf(id) => NodeSnapshot::Leaf(panes.get(id).map(pane_snapshot).unwrap_or_default()),
        PaneNode::Split { axis, ratio, first, second } => NodeSnapshot::Split {
            axis: (*axis).into(),
            ratio: *ratio,
            first: Box::new(node_snapshot(first, panes)),
            second: Box::new(node_snapshot(second, panes)),
        },
    }
}

fn hash_node(node: &PaneNode, panes: &HashMap<PaneId, Pane>, h: &mut impl Hasher) {
    match node {
        PaneNode::Leaf(id) => {
            id.hash(h);
            if panes.get(id).is_some_and(Pane::is_terminal) {
                threads::pane_thread(*id).hash(h);
            }
        },
        PaneNode::Split { axis, ratio, first, second } => {
            matches!(axis, SplitAxis::Vertical).hash(h);
            ((ratio * 100.0).round() as i32).hash(h);
            hash_node(first, panes, h);
            hash_node(second, panes, h);
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Workspace / window hooks
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveRequest {
    Save,
    Restore,
}

/// Per-window save/restore UI state (`Workspace::save_ui`).
#[derive(Debug, Default)]
pub struct SaveUi {
    /// Request for the event `Processor`, forwarded by `after_input`.
    pub pending: Option<SaveRequest>,
    /// Toast text and expiry.
    pub toast: Option<(String, Instant)>,
    /// Structure signature at the last input batch (autosave trigger).
    last_sig: Option<u64>,
}

impl SaveUi {
    pub fn set_toast(&mut self, msg: Option<String>) {
        self.toast = msg.map(|m| (m, Instant::now() + TOAST_TIME));
    }
}

impl Workspace {
    /// Serializable tabs of this window.
    pub fn tab_snapshots(&self) -> Vec<TabSnapshot> {
        self.tabs
            .iter()
            .map(|t| {
                let mut ids = Vec::new();
                t.root.leaf_ids(&mut ids);
                TabSnapshot {
                    title: t.title.clone(),
                    focused: ids.iter().position(|id| *id == t.focused_pane).unwrap_or(0),
                    root: node_snapshot(&t.root, &self.panes),
                }
            })
            .collect()
    }

    /// Cheap hash of tabs, split trees (axis, ratio), active tab and pane -> session links.
    pub fn structure_signature(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.active_tab.hash(&mut h);
        for t in &self.tabs {
            t.id.hash(&mut h);
            hash_node(&t.root, &self.panes, &mut h);
        }
        h.finish()
    }

    /// Status bar Save / Settings "Save Workspace Now": studio.toml plus workspace.json.
    pub fn request_workspace_save(&mut self) {
        let profile = self.profile.clone();
        std::thread::spawn(move || {
            if let Err(err) = profile.save() {
                log::warn!("studio.toml save failed: {err}");
            }
        });
        self.save_ui.pending = Some(SaveRequest::Save);
    }

    /// Settings / tab menu actions owned by this module.
    pub fn session_action(&mut self, action: &str) -> bool {
        match action {
            "custom:save_workspace" => {
                self.request_workspace_save();
                true
            },
            "custom:restore_workspace" => {
                self.save_ui.pending = Some(SaveRequest::Restore);
                true
            },
            "custom:restore_toggle" => {
                self.profile.restore_workspace = !self.profile.restore_workspace;
                let on = self.profile.restore_workspace;
                std::thread::spawn(move || {
                    let mut on_disk = StudioProfile::load_or_default();
                    on_disk.restore_workspace = on;
                    let _ = on_disk.save();
                });
                true
            },
            _ => false,
        }
    }

    /// Save/restore toast above the status bar (only while one is showing).
    pub fn build_save_toast(
        &self,
        win_w: f32,
        win_h: f32,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        let Some((msg, until)) = &self.save_ui.toast else { return };
        if *until <= Instant::now() || cw <= 0.0 || ch <= 0.0 {
            return;
        }
        let max_chars = ((win_w / cw) as usize).saturating_sub(8).clamp(8, 90);
        let text = chrome::ellipsize(msg, max_chars);
        let w = ((text.chars().count() as f32 + 4.0) * cw).round();
        let h = (ch + 12.0).round();
        let bottom =
            if self.profile.show_status_bar { StatusBarLayout::height_for_cell(ch) } else { 0.0 };
        let x = (win_w - w - 16.0).max(4.0).round();
        let y = (win_h - bottom - h - 12.0).max(4.0).round();
        chrome::rounded_outline(&mut overlay.rects, PaneRect::new(x, y, w, h), pal.accent, pal.pill_bg);
        overlay.text.push(OverlayTextLine {
            x: (x + 2.0 * cw).round(),
            y: (y + (h - ch) * 0.5).round(),
            text,
            fg: pal.text_primary,
            bg: pal.pill_bg,
        });
    }
}

/// Window input hook (end of each input batch, never per frame): forward save/restore
/// requests to the `Processor` and debounce an autosave after structural changes.
pub fn after_input(
    ws: &mut Workspace,
    win: WindowId,
    proxy: &EventLoopProxy<Event>,
    scheduler: &mut Scheduler,
) {
    match ws.save_ui.pending.take() {
        Some(SaveRequest::Save) => {
            let _ = proxy.send_event(Event::new(EventType::SaveWorkspace { reply_to: Some(win) }, None));
        },
        Some(SaveRequest::Restore) => {
            let _ = proxy
                .send_event(Event::new(EventType::RestoreWorkspace { from: win, plan: None }, None));
        },
        None => {},
    }
    let sig = ws.structure_signature();
    let prev = ws.save_ui.last_sig.replace(sig);
    if prev.is_some_and(|p| p != sig) {
        schedule_autosave(scheduler);
    }
}

/// (Re)arm the debounced autosave timer.
pub fn schedule_autosave(scheduler: &mut Scheduler) {
    let id = TimerId::new(Topic::WorkspaceAutosave, WindowId::dummy());
    scheduler.unschedule(id);
    scheduler.schedule(
        Event::new(EventType::SaveWorkspace { reply_to: None }, None),
        AUTOSAVE_DELAY,
        false,
        id,
    );
}

/// Arm the timer that clears window `win`'s toast.
pub fn schedule_toast_clear(scheduler: &mut Scheduler, win: WindowId) {
    let id = TimerId::new(Topic::WorkspaceToast, win);
    scheduler.unschedule(id);
    scheduler.schedule(Event::new(EventType::WorkspaceToast(None), win), TOAST_TIME, false, id);
}

/// Processor events that change the window/tab structure (autosave trigger).
pub fn is_structural(ev: &EventType) -> bool {
    matches!(
        ev,
        EventType::DetachWorkspace(_)
            | EventType::AttachToOtherWindow { .. }
            | EventType::MoveTab { .. }
            | EventType::MergeAllWindows { .. }
            | EventType::Terminal(alacritty_terminal::event::Event::Exit)
    )
}

/// Serializable state of one window.
pub fn window_snapshot(ctx: &WindowContext) -> WindowSnapshot {
    let w = &ctx.display.window;
    let ws = &ctx.workspace;
    let size = w.inner_size();
    WindowSnapshot {
        position: w.outer_position(),
        size: Some((size.width, size.height)),
        maximized: w.is_maximized(),
        monitor: w.current_monitor().and_then(|m| m.name()),
        active_tab: ws.active_tab,
        sidebar: SidebarSnapshot {
            visible: ws.profile.show_sidebar,
            collapsed: ws.profile.sidebar_collapsed,
            width_px: ws.profile.sidebar_width_px,
        },
        defaults: LaunchSnapshot::from_spawn(&ws.spawn_defaults),
        tabs: ws.tab_snapshots(),
    }
}

/// Snapshot all windows with tabs; `first` (the window that asked) is listed first.
pub fn collect<'a>(
    windows: impl Iterator<Item = (&'a WindowId, &'a WindowContext)>,
    first: Option<WindowId>,
) -> WorkspaceSnapshot {
    let mut wins: Vec<(bool, WindowSnapshot)> = windows
        .filter(|(_, w)| !w.workspace.tabs.is_empty())
        .map(|(id, w)| (Some(*id) == first, window_snapshot(w)))
        .collect();
    wins.sort_by_key(|(is_first, _)| !*is_first);
    WorkspaceSnapshot::new(wins.into_iter().map(|(_, w)| w).collect())
}

// ---------------------------------------------------------------------------------------------
// File IO (background threads)
// ---------------------------------------------------------------------------------------------

pub fn file_path() -> Option<PathBuf> {
    studio_config_dir().map(|d| d.join(FILE_NAME))
}

fn bak_path(path: &Path) -> PathBuf {
    path.with_extension("json.bak")
}

/// Write atomically: temp file, then rename over the old file, which first becomes `.bak`
/// (only when it is a valid snapshot, so a corrupt file never replaces a good backup).
pub fn write_atomic(path: &Path, snap: &WorkspaceSnapshot) -> Result<(), String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_vec_pretty(snap).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if read_snapshot(path).is_some() {
        let _ = fs::rename(path, bak_path(path));
    }
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn read_snapshot(path: &Path) -> Option<WorkspaceSnapshot> {
    let raw = fs::read(path).ok()?;
    let snap: WorkspaceSnapshot = serde_json::from_slice(&raw).ok()?;
    (snap.version >= 1 && snap.version <= VERSION && !snap.windows.is_empty()).then_some(snap)
}

/// Saved workspace at `path`, falling back to its `.bak`, then nothing.
pub fn load_from(path: &Path) -> Option<WorkspaceSnapshot> {
    read_snapshot(path).or_else(|| read_snapshot(&bak_path(path)))
}

fn sessions_dir() -> Option<PathBuf> {
    std::env::var_os("JCODE_HOME")
        .map(PathBuf::from)
        .or_else(|| home::home_dir().map(|h| h.join(".jcode")))
        .map(|h| h.join("sessions"))
}

/// Check every jcode pane's session file and folder (IO: background threads only).
pub fn validate(snap: &mut WorkspaceSnapshot, sessions: Option<&Path>) {
    for tab in snap.windows.iter_mut().flat_map(|w| w.tabs.iter_mut()) {
        tab.root.for_each_pane_mut(&mut |p| {
            if p.kind != PaneKindSnapshot::Jcode {
                return;
            }
            let session_ok = match (p.session_id.as_deref(), sessions) {
                (Some(id), Some(dir)) => {
                    dir.join(format!("{id}.json")).is_file()
                        || dir.join(format!("{id}.journal.jsonl")).is_file()
                },
                _ => false,
            };
            let cwd_ok = p.launch.cwd.as_ref().is_none_or(|c| c.is_dir());
            p.check = PaneCheck { checked: true, session_ok, cwd_ok };
        });
    }
}

/// Saved workspace, validated, for restore (background thread).
pub fn load_validated() -> Option<WorkspaceSnapshot> {
    let mut snap = load_from(&file_path()?)?;
    validate(&mut snap, sessions_dir().as_deref());
    Some(snap)
}

/// Start loading the workspace to restore at launch (respects "Restore workspace on launch").
pub fn preload() -> JoinHandle<Option<WorkspaceSnapshot>> {
    std::thread::spawn(|| {
        if !StudioProfile::load_or_default().restore_workspace {
            return None;
        }
        load_validated()
    })
}

/// Command-line args that open something explicit (a command or folder) skip the restore.
pub fn explicit_launch(options: &WindowOptions) -> bool {
    options.terminal_options.command().is_some() || options.terminal_options.working_directory.is_some()
}

/// Write `snap` on a background thread; `reply_to` gets a "Saved ..." toast.
pub fn write_async(snap: WorkspaceSnapshot, reply_to: Option<WindowId>, proxy: EventLoopProxy<Event>) {
    std::thread::spawn(move || {
        let Some(path) = file_path() else { return };
        let msg = match write_atomic(&path, &snap) {
            Ok(()) => snap.summary("Saved"),
            Err(err) => {
                log::warn!("workspace save failed: {err}");
                format!("Save failed: {err}")
            },
        };
        if let Some(win) = reply_to {
            let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), win));
        }
    });
}

/// Load + validate off the UI thread, then hand the plan back to the `Processor`.
pub fn load_async(from: WindowId, proxy: EventLoopProxy<Event>) {
    std::thread::spawn(move || {
        let ev = match load_validated() {
            Some(plan) => EventType::RestoreWorkspace { from, plan: Some(Arc::new(plan)) },
            None => EventType::WorkspaceToast(Some("No saved workspace yet".into())),
        };
        let win = match &ev {
            EventType::WorkspaceToast(_) => Some(from),
            _ => None,
        };
        let _ = proxy.send_event(Event::new(ev, win));
    });
}

/// Final save when the last window closes. The process exits right after, so this writes
/// synchronously; an empty window keeps the previous file.
pub fn save_on_exit(ctx: &WindowContext) {
    if ctx.workspace.tabs.is_empty() {
        return;
    }
    let snap = WorkspaceSnapshot::new(vec![window_snapshot(ctx)]);
    if let Some(path) = file_path() {
        if let Err(err) = write_atomic(&path, &snap) {
            log::warn!("workspace save at exit failed: {err}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub windows: usize,
    pub resumed: usize,
    pub fresh: usize,
    pub missing_sessions: usize,
    pub missing_folders: usize,
    /// Threads skipped because they are already open.
    pub skipped: usize,
}

impl RestoreReport {
    pub fn add(&mut self, o: &RestoreReport) {
        self.windows += o.windows;
        self.resumed += o.resumed;
        self.fresh += o.fresh;
        self.missing_sessions += o.missing_sessions;
        self.missing_folders += o.missing_folders;
        self.skipped += o.skipped;
    }

    /// Fallback warning (startup), or a full summary when `always`.
    pub fn message(&self, always: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.missing_sessions > 0 {
            parts.push(format!("{} not found, started fresh", plural(self.missing_sessions, "session")));
        }
        if self.missing_folders > 0 {
            parts.push(format!("{} missing", plural(self.missing_folders, "folder")));
        }
        if always {
            let mut head = format!(
                "Restored {}, {}",
                plural(self.windows, "window"),
                plural(self.resumed + self.fresh, "thread")
            );
            if self.skipped > 0 {
                head.push_str(&format!(" ({} already open)", self.skipped));
            }
            parts.insert(0, head);
        }
        (!parts.is_empty()).then(|| parts.join(". "))
    }
}

fn info_ctx(profile: &StudioProfile) -> InfoContextSnapshot {
    InfoContextSnapshot {
        open_tabs: 0,
        open_panes: 0,
        alt_scroll_locked: false,
        active_images: Vec::new(),
        jcode_home: std::env::var_os("JCODE_HOME").map(Into::into),
        profile: profile.clone(),
    }
}

/// Live pane for a saved one: info views directly, jcode panes resumed with `--resume <id>`
/// in their folder (fresh pane in that folder when the session or folder is gone).
#[allow(clippy::too_many_arguments)]
pub fn spawn_pane(
    p: &PaneSnapshot,
    config: &Rc<UiConfig>,
    size: SizeInfo,
    window_id: WindowId,
    proxy: &EventLoopProxy<Event>,
    profile: &StudioProfile,
    skip_open: &HashSet<String>,
    report: &mut RestoreReport,
) -> Option<Pane> {
    if let PaneKindSnapshot::Info(name) = &p.kind {
        let mut pane = Pane::new_info(info_kind(name)?, &info_ctx(profile));
        if !p.title.is_empty() {
            pane.title.clone_from(&p.title);
        }
        return Some(pane);
    }
    if p.session_id.as_ref().is_some_and(|id| skip_open.contains(id)) {
        report.skipped += 1;
        return None;
    }
    let mut spawn = p.launch.to_spawn();
    if p.check.checked && !p.check.cwd_ok {
        spawn.cwd = None;
        report.missing_folders += 1;
    }
    let resume = p.session_id.clone().filter(|_| !p.check.checked || p.check.session_ok);
    let title = match &resume {
        Some(id) => {
            // Same launch as `Workspace::open_thread`: the session keeps its own model.
            spawn.model = None;
            spawn.provider = None;
            spawn.extra_args = vec!["--resume".into(), id.clone()];
            report.resumed += 1;
            threads::thread_summary(id).unwrap_or_else(|| p.title.clone())
        },
        None => {
            report.missing_sessions += usize::from(p.session_id.is_some());
            report.fresh += 1;
            spawn
                .cwd
                .as_ref()
                .and_then(|c| c.file_name())
                .map_or_else(|| "jcode".to_string(), |n| n.to_string_lossy().into_owned())
        },
    };
    match Pane::spawn_terminal_opts(config, size, window_id, proxy.clone(), None, &spawn, Some(title)) {
        Ok(pane) => {
            if let Some(id) = &resume {
                threads::link_pane(pane.id, id);
            }
            Some(pane)
        },
        Err(err) => {
            log::warn!("workspace restore: could not start jcode pane: {err}");
            None
        },
    }
}

fn build_node(
    n: &NodeSnapshot,
    panes: &mut HashMap<PaneId, Pane>,
    leaves: &mut Vec<PaneId>,
    mk: &mut dyn FnMut(&PaneSnapshot) -> Option<Pane>,
) -> Option<PaneNode> {
    match n {
        NodeSnapshot::Leaf(p) => {
            let pane = mk(p)?;
            let id = pane.id;
            panes.insert(id, pane);
            leaves.push(id);
            Some(PaneNode::Leaf(id))
        },
        NodeSnapshot::Split { axis, ratio, first, second } => {
            let a = build_node(first, panes, leaves, mk);
            let b = build_node(second, panes, leaves, mk);
            match (a, b) {
                (Some(a), Some(b)) => Some(PaneNode::Split {
                    axis: (*axis).into(),
                    ratio: if ratio.is_finite() { ratio.clamp(0.05, 0.95) } else { 0.5 },
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            }
        },
    }
}

/// Rebuild a saved window's tabs (one payload per tab). `mk` creates each leaf pane; tabs or
/// split halves whose panes could not be created are dropped. Returns tabs + active index.
pub fn build_tabs(
    win: &WindowSnapshot,
    profile: &StudioProfile,
    mk: &mut dyn FnMut(&PaneSnapshot) -> Option<Pane>,
) -> (Vec<DetachPayload>, usize) {
    let mut defaults = win.defaults.to_spawn();
    if defaults.cwd.as_ref().is_some_and(|c| !c.is_dir()) {
        defaults.cwd = None;
    }
    let mut out = Vec::new();
    let mut active = 0;
    for (i, tab) in win.tabs.iter().enumerate() {
        let mut panes = HashMap::new();
        let mut leaves = Vec::new();
        let Some(root) = build_node(&tab.root, &mut panes, &mut leaves, mk) else { continue };
        if i <= win.active_tab {
            active = out.len();
        }
        let focused_pane = leaves.get(tab.focused).copied().unwrap_or_else(|| root.first_leaf());
        let title = panes
            .get(&focused_pane)
            .map(|p| p.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| tab.title.clone());
        out.push(DetachPayload {
            title,
            root,
            focused_pane,
            panes,
            profile: profile.clone(),
            spawn_defaults: defaults.clone(),
        });
    }
    (out, active)
}

/// Workspace from rebuilt tabs (first tab seeds it, the rest keep their order).
pub fn workspace_from_tabs(mut tabs: Vec<DetachPayload>, active: usize) -> Option<Workspace> {
    if tabs.is_empty() {
        return None;
    }
    let first = tabs.remove(0);
    let mut ws = Workspace::from_detached(first);
    for payload in tabs {
        let at = ws.tabs.len();
        ws.insert_detached_tab(payload, Some(at));
    }
    ws.select_tab(active.min(ws.tabs.len() - 1));
    Some(ws)
}

thread_local! {
    /// Saved window the next `WindowContext::new` builds instead of a fresh pane (launch).
    static INITIAL: std::cell::RefCell<Option<(WindowSnapshot, HashSet<String>)>> =
        const { std::cell::RefCell::new(None) };
    static INITIAL_REPORT: std::cell::Cell<RestoreReport> = const {
        std::cell::Cell::new(RestoreReport {
            windows: 0, resumed: 0, fresh: 0, missing_sessions: 0, missing_folders: 0, skipped: 0,
        })
    };
}

/// Saved window for the next `WindowContext::new`, skipping threads in `skip` (already open).
pub fn stash_initial(win: Option<(WindowSnapshot, HashSet<String>)>) {
    INITIAL.with(|c| *c.borrow_mut() = win);
}

/// Session ids open in any of `workspaces`.
pub fn open_sessions<'a>(workspaces: impl Iterator<Item = &'a Workspace>) -> HashSet<String> {
    let mut out = HashSet::new();
    for ws in workspaces {
        for pane in ws.panes.values().filter(|p| p.is_terminal()) {
            let launch = launch_of(pane.id);
            out.extend(session_for(threads::pane_thread(pane.id), launch.as_ref()));
        }
    }
    out
}

/// (new jcode threads a restore would open, jcode threads skipped as already open).
pub fn pending_panes(win: &WindowSnapshot, skip: &HashSet<String>) -> (usize, usize) {
    let (mut new, mut skipped) = (0, 0);
    for tab in &win.tabs {
        tab.root.for_each_pane(&mut |p| {
            if p.kind != PaneKindSnapshot::Jcode {
                return;
            }
            if p.session_id.as_ref().is_some_and(|s| skip.contains(s)) {
                skipped += 1;
            } else {
                new += 1;
            }
        });
    }
    (new, skipped)
}

/// Saved threads in `win` that are resumable (have a session id) and not open yet.
pub fn resumable_panes(win: &WindowSnapshot, skip: &HashSet<String>) -> usize {
    let mut n = 0;
    for tab in &win.tabs {
        tab.root.for_each_pane(&mut |p| {
            n += usize::from(p.session_id.as_ref().is_some_and(|s| !skip.contains(s)));
        });
    }
    n
}

/// Report of the last `take_initial_workspace` (reset on read).
pub fn take_initial_report() -> RestoreReport {
    INITIAL_REPORT.with(|c| c.take())
}

/// Hook in `WindowContext::new`: the restored first window's workspace, if one is stashed.
pub fn take_initial_workspace(
    config: &Rc<UiConfig>,
    size: SizeInfo,
    window_id: WindowId,
    proxy: &EventLoopProxy<Event>,
    profile: &StudioProfile,
) -> Option<Workspace> {
    let (win, skip) = INITIAL.with(|c| c.borrow_mut().take())?;
    let mut report = RestoreReport { windows: 1, ..Default::default() };
    let (tabs, active) = build_tabs(&win, profile, &mut |p| {
        spawn_pane(p, config, size, window_id, proxy, profile, &skip, &mut report)
    });
    INITIAL_REPORT.with(|c| c.set(report));
    workspace_from_tabs(tabs, active)
}

/// Saved position (when it is on a connected monitor), size and maximized state.
pub fn apply_geometry(window: &Window, win: &WindowSnapshot, event_loop: &ActiveEventLoop) {
    if let Some((w, h)) = win.size.filter(|(w, h)| *w >= 200 && *h >= 120) {
        window.request_inner_size(PhysicalSize::new(w, h));
    }
    if let Some((x, y)) = win.position {
        let on_screen = event_loop.available_monitors().any(|m| {
            let (p, s) = (m.position(), m.size());
            x + 40 >= p.x
                && x < p.x + s.width as i32 - 40
                && y + 8 >= p.y
                && y < p.y + s.height as i32 - 40
        });
        if on_screen {
            window.set_outer_position(x, y);
        }
    }
    if win.maximized {
        window.set_maximized(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::layout::next_pane_id;

    fn jcode(id: &str, cwd: &str) -> NodeSnapshot {
        NodeSnapshot::Leaf(PaneSnapshot {
            kind: PaneKindSnapshot::Jcode,
            title: format!("t-{id}"),
            launch: LaunchSnapshot {
                cwd: Some(PathBuf::from(cwd)),
                model: Some("opus".into()),
                provider: Some("claude".into()),
                effort: Some("high".into()),
            },
            session_id: Some(id.into()),
            check: PaneCheck::default(),
        })
    }

    fn info(name: &str) -> NodeSnapshot {
        NodeSnapshot::Leaf(PaneSnapshot {
            kind: PaneKindSnapshot::Info(name.into()),
            title: name.into(),
            ..Default::default()
        })
    }

    fn sample() -> WorkspaceSnapshot {
        let nested = NodeSnapshot::Split {
            axis: Axis::Horizontal,
            ratio: 0.3,
            first: Box::new(jcode("session_a_1796000000000_aa", "C:/proj")),
            second: Box::new(NodeSnapshot::Split {
                axis: Axis::Vertical,
                ratio: 0.65,
                first: Box::new(jcode("session_b_1796000000001_bb", "C:/proj")),
                second: Box::new(info("tasks")),
            }),
        };
        WorkspaceSnapshot::new(vec![
            WindowSnapshot {
                position: Some((-8, 20)),
                size: Some((1600, 900)),
                maximized: true,
                monitor: Some("\\\\.\\DISPLAY1".into()),
                active_tab: 1,
                sidebar: SidebarSnapshot { visible: true, collapsed: false, width_px: 220.0 },
                defaults: LaunchSnapshot { cwd: Some("C:/proj".into()), ..Default::default() },
                tabs: vec![
                    TabSnapshot { title: "one".into(), focused: 0, root: jcode("session_c_1_cc", "C:/x") },
                    TabSnapshot { title: "split".into(), focused: 2, root: nested },
                ],
            },
            WindowSnapshot {
                tabs: vec![TabSnapshot { title: "s".into(), focused: 0, root: info("settings") }],
                ..Default::default()
            },
        ])
    }

    #[test]
    fn snapshot_serde_roundtrip_with_nested_splits() {
        let snap = sample();
        let json = serde_json::to_string_pretty(&snap).unwrap();
        let back: WorkspaceSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back, snap);
        assert!(json.contains("\"split\"") && json.contains("\"vertical\""));
        assert_eq!(snap.counts(), (2, 3, 3));
        assert_eq!(snap.summary("Saved"), "Saved 2 windows, 3 tabs, 3 threads");
        // Unknown / missing fields: defaults, not errors.
        let old: WorkspaceSnapshot =
            serde_json::from_str(r#"{"version":1,"windows":[{"tabs":[{"title":"x","extra":1}]}]}"#).unwrap();
        assert_eq!(old.windows[0].tabs[0].root, NodeSnapshot::default());
    }

    #[test]
    fn load_falls_back_to_bak_then_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert_eq!(load_from(&path), None, "missing file");

        let mut first = sample();
        first.windows.truncate(1);
        write_atomic(&path, &first).unwrap();
        assert_eq!(load_from(&path), Some(first.clone()));
        let second = sample();
        write_atomic(&path, &second).unwrap();
        assert_eq!(load_from(&path), Some(second.clone()));
        assert_eq!(read_snapshot(&bak_path(&path)), Some(first.clone()), "one .bak of the last file");
        assert!(!path.with_extension("json.tmp").exists());

        fs::write(&path, b"{ not json").unwrap();
        assert_eq!(load_from(&path), Some(first.clone()), "corrupt -> .bak");
        // A corrupt main file never rotates over the good .bak.
        write_atomic(&path, &second).unwrap();
        assert_eq!(read_snapshot(&bak_path(&path)), Some(first));

        fs::write(&path, b"").unwrap();
        fs::write(bak_path(&path), b"[]").unwrap();
        assert_eq!(load_from(&path), None, "both corrupt -> nothing");
        fs::write(&path, br#"{"version":99,"windows":[{}]}"#).unwrap();
        assert_eq!(load_from(&path), None, "future version ignored");
    }

    #[test]
    fn validate_marks_missing_sessions_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::write(sessions.join("session_a_1796000000000_aa.json"), b"{}").unwrap();
        fs::write(sessions.join("session_b_1796000000001_bb.journal.jsonl"), b"").unwrap();
        let mut snap = sample();
        let real = dir.path().to_path_buf();
        snap.windows[0].tabs[1].root.for_each_pane_mut(&mut |p| {
            if p.session_id.as_deref() == Some("session_a_1796000000000_aa") {
                p.launch.cwd = Some(real.clone());
            }
        });
        validate(&mut snap, Some(&sessions));
        let mut checks = Vec::new();
        for tab in &snap.windows[0].tabs {
            tab.root.for_each_pane(&mut |p| checks.push((p.session_id.clone(), p.check)));
        }
        let get = |id: &str| checks.iter().find(|(s, _)| s.as_deref() == Some(id)).unwrap().1;
        assert_eq!(get("session_a_1796000000000_aa"), PaneCheck { checked: true, session_ok: true, cwd_ok: true });
        assert!(get("session_b_1796000000001_bb").session_ok);
        assert!(!get("session_b_1796000000001_bb").cwd_ok, "C:/proj does not exist here");
        assert!(!get("session_c_1_cc").session_ok);
    }

    #[test]
    fn pane_to_session_mapping() {
        // Linked thread (open_thread / new-pane matching) wins over launch args.
        let resume = SpawnOptions { extra_args: vec!["--resume".into(), "s1".into()], ..Default::default() };
        assert_eq!(session_for(Some("s2".into()), Some(&resume)), Some("s2".into()));
        assert_eq!(session_for(None, Some(&resume)), Some("s1".into()));
        assert_eq!(session_for(None, Some(&SpawnOptions::default())), None);
        assert_eq!(session_for(None, None), None);

        // Launch registry: recorded on spawn, forgotten (with its thread link) on drop.
        let id = next_pane_id();
        let mut spawn = resume.clone();
        spawn.env.extend(ep::spawn_env("high"));
        spawn.cwd = Some("C:/p".into());
        note_spawn(id, 0xdead_0000 + id.0 as usize, &spawn);
        threads::link_pane(id, "s1");
        assert_eq!(threads::pane_thread(id).as_deref(), Some("s1"));
        let l = LaunchSnapshot::from_spawn(&launch_of(id).unwrap());
        assert_eq!(l.effort.as_deref(), Some("high"));
        assert_eq!(l.to_spawn().env, spawn.env);
        pane_dropped(0xdead_0000 + id.0 as usize);
        assert!(launch_of(id).is_none());
        assert_eq!(threads::pane_thread(id), None);
    }

    fn stub(p: &PaneSnapshot) -> Option<Pane> {
        let kind = match &p.kind {
            PaneKindSnapshot::Info(n) => info_kind(n)?,
            PaneKindSnapshot::Jcode => InfoKind::Diagnostics,
        };
        let mut pane = Pane::new_info(kind, &info_ctx(&StudioProfile::default()));
        pane.title.clone_from(&p.title);
        Some(pane)
    }

    #[test]
    fn rebuilds_tabs_splits_focus_and_snapshots_back() {
        let snap = sample();
        let (tabs, active) = build_tabs(&snap.windows[0], &StudioProfile::default(), &mut stub);
        assert_eq!((tabs.len(), active), (2, 1));
        let ws = workspace_from_tabs(tabs, active).unwrap();
        assert_eq!(ws.active_tab, 1);
        let back = ws.tab_snapshots();
        assert_eq!(back.len(), 2);
        assert_eq!(back[1].focused, 2);
        match &back[1].root {
            NodeSnapshot::Split { axis: Axis::Horizontal, ratio, second, .. } => {
                assert!((ratio - 0.3).abs() < 1e-6);
                assert!(matches!(**second, NodeSnapshot::Split { axis: Axis::Vertical, .. }));
            },
            other => panic!("expected nested split, got {other:?}"),
        }
        assert_eq!(ws.active_tab().focused_pane, {
            let mut ids = Vec::new();
            ws.active_tab().root.leaf_ids(&mut ids);
            ids[2]
        });

        // A pane that can not be created collapses its split; an empty tab is dropped.
        let (tabs, active) = build_tabs(&snap.windows[0], &StudioProfile::default(), &mut |p| {
            matches!(p.kind, PaneKindSnapshot::Info(_)).then(|| stub(p)).flatten()
        });
        assert_eq!((tabs.len(), active), (1, 0));
        assert!(matches!(tabs[0].root, PaneNode::Leaf(_)));
    }

    #[test]
    fn signature_tracks_structure_and_report_messages() {
        let (tabs, _) = build_tabs(&sample().windows[0], &StudioProfile::default(), &mut stub);
        let mut ws = workspace_from_tabs(tabs, 0).unwrap();
        let a = ws.structure_signature();
        assert_eq!(a, ws.structure_signature());
        ws.select_tab(1);
        assert_ne!(a, ws.structure_signature());
        let b = ws.structure_signature();
        ws.close_tab(0);
        assert_ne!(b, ws.structure_signature());

        let r = RestoreReport { windows: 2, resumed: 3, fresh: 1, missing_sessions: 1, ..Default::default() };
        assert_eq!(r.message(false).unwrap(), "1 session not found, started fresh");
        assert!(r.message(true).unwrap().starts_with("Restored 2 windows, 4 threads"));
        assert_eq!(RestoreReport::default().message(false), None);
    }
}
