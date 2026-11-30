//! Project folders: a persisted list of folders jcode sessions run in, a native folder
//! picker (open existing / choose parent for a new project), and the sidebar PROJECTS
//! section with an inline "new project name" input.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use winit::event::KeyEvent;
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, NamedKey};
use winit::window::WindowId;

use alacritty_terminal::event::Event as TerminalEvent;

use crate::config::UiConfig;
use crate::config::jcode::studio_config_dir;
use crate::display::{OverlayRect, OverlayTextLine, SizeInfo};
use crate::event::{Event, EventProxy, EventType};
use crate::workspace::{PaneKind, Workspace};
use crate::workspace::chrome::{self, ellipsize, is_hover, text_px};
use crate::workspace::layout::PaneRect;
use crate::workspace::sidebar::SidebarHit;
use crate::workspace::theme::StudioPalette;

/// Max projects remembered in `projects.json`.
const MAX_PROJECTS: usize = 40;
/// Max project rows drawn in the sidebar.
const MAX_VISIBLE: usize = 6;

// ---------------------------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub path: PathBuf,
    pub name: String,
    /// Unix seconds of the last time this project was opened (or used by a session).
    pub last_opened: u64,
}

impl ProjectEntry {
    pub fn new(path: PathBuf, last_opened: u64) -> Self {
        let name = folder_name(&path);
        Self { path, name, last_opened }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProjectStore {
    pub projects: Vec<ProjectEntry>,
}

impl ProjectStore {
    pub fn file_path() -> Option<PathBuf> {
        studio_config_dir().map(|d| d.join("projects.json"))
    }

    /// Load `projects.json`, seeding it from jcode session history on first run.
    pub fn load_or_seed(jcode_home: Option<&Path>) -> Self {
        if let Some(path) = Self::file_path() {
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Ok(mut store) = serde_json::from_str::<ProjectStore>(&raw) {
                    store.normalize();
                    return store;
                }
            }
        }
        let mut store = Self::seed_from_sessions(jcode_home);
        store.normalize();
        let _ = store.save();
        store
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::file_path().ok_or("no config dir")?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let raw = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, raw).map_err(|e| e.to_string())
    }

    /// Distinct `working_dir`s of `~/.jcode/sessions/*.json`, newest first.
    pub fn seed_from_sessions(jcode_home: Option<&Path>) -> Self {
        let mut store = Self::default();
        for (mtime, path) in session_files(jcode_home) {
            let Some(meta) = read_session_meta(&path) else { continue };
            let Some(dir) = meta.working_dir else { continue };
            let dir = PathBuf::from(dir);
            if !dir.is_dir() {
                continue;
            }
            let key = path_key(&dir);
            match store.projects.iter_mut().find(|p| path_key(&p.path) == key) {
                Some(p) => p.last_opened = p.last_opened.max(mtime),
                None => store.projects.push(ProjectEntry::new(dir, mtime)),
            }
        }
        store
    }

    /// Sort newest first, drop duplicates, cap the list.
    pub fn normalize(&mut self) {
        self.projects.sort_by(|a, b| b.last_opened.cmp(&a.last_opened));
        let mut seen = Vec::new();
        self.projects.retain(|p| {
            let k = path_key(&p.path);
            if seen.contains(&k) {
                false
            } else {
                seen.push(k);
                true
            }
        });
        for p in &mut self.projects {
            if p.name.is_empty() {
                p.name = folder_name(&p.path);
            }
        }
        self.projects.truncate(MAX_PROJECTS);
    }

    /// Insert or bump `path` to the top of the list.
    pub fn touch(&mut self, path: &Path) {
        let key = path_key(path);
        let now = now_secs();
        match self.projects.iter_mut().find(|p| path_key(&p.path) == key) {
            Some(p) => p.last_opened = now,
            None => self.projects.push(ProjectEntry::new(path.to_path_buf(), now)),
        }
        self.normalize();
    }

    pub fn remove(&mut self, path: &Path) {
        let key = path_key(path);
        self.projects.retain(|p| path_key(&p.path) != key);
    }
}

// ---------------------------------------------------------------------------------------------
// Session file metadata (cheap head/tail reads; session JSONs can be tens of MB)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMeta {
    pub id: Option<String>,
    pub title: Option<String>,
    pub working_dir: Option<String>,
}

/// `(mtime_secs, path)` of every session JSON, newest first.
pub fn session_files(jcode_home: Option<&Path>) -> Vec<(u64, PathBuf)> {
    let base = jcode_home
        .map(Path::to_path_buf)
        .or_else(|| home::home_dir().map(|h| h.join(".jcode")))
        .unwrap_or_else(|| PathBuf::from(".jcode"));
    let Ok(entries) = fs::read_dir(base.join("sessions")) else {
        return Vec::new();
    };
    let mut files: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let secs = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            Some((secs, path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
}

/// Read `id`/`title` from the head and `working_dir` from the tail of a session file.
pub fn read_session_meta(path: &Path) -> Option<SessionMeta> {
    const HEAD: u64 = 4096;
    const TAIL: u64 = 8192;
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = vec![0u8; HEAD.min(len) as usize];
    file.read_exact(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let tail = if len > HEAD {
        let start = len.saturating_sub(TAIL).max(HEAD.min(len));
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        file.read_to_end(&mut buf).ok()?;
        String::from_utf8_lossy(&buf).into_owned()
    } else {
        String::new()
    };
    Some(SessionMeta {
        id: extract_json_string(&head, "id", false),
        title: extract_json_string(&head, "title", false)
            .or_else(|| extract_json_string(&tail, "short_name", true)),
        working_dir: extract_json_string(&tail, "working_dir", true)
            .or_else(|| extract_json_string(&head, "working_dir", true)),
    })
}

/// Find `"key":"value"` (first or last occurrence) and decode the JSON string value.
pub fn extract_json_string(hay: &str, key: &str, last: bool) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let start = if last { hay.rfind(&pat)? } else { hay.find(&pat)? } + pat.len() - 1;
    let bytes = hay.as_bytes();
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if !escaped => escaped = true,
            b'"' if !escaped => {
                return serde_json::from_str::<String>(&hay[start..=i]).ok();
            },
            _ => escaped = false,
        }
        i += 1;
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------------------------

/// Comparison key for paths (case-insensitive, separator-normalized on Windows).
pub fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) {
        s.replace('/', "\\").trim_end_matches('\\').to_lowercase()
    } else {
        s.trim_end_matches('/').to_string()
    }
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

/// Project folder of terminal pane `pid`: the folder it was launched in, else the working
/// dir of the jcode thread it resumed.
fn pane_project_dir(pid: crate::workspace::layout::PaneId) -> Option<PathBuf> {
    crate::workspace::session_store::launch_cwd(pid).or_else(|| {
        let id = crate::workspace::threads::pane_thread(pid)?;
        crate::workspace::threads::thread(&id)?.working_dir
    })
}

/// Most recently updated jcode thread whose working dir is `path`.
fn latest_thread_in(path: &Path) -> Option<String> {
    latest_thread(&crate::workspace::threads::threads_for_project(path))
}

fn latest_thread(threads: &[crate::workspace::threads::ThreadInfo]) -> Option<String> {
    threads.iter().filter(|t| !t.id.is_empty()).max_by_key(|t| t.updated).map(|t| t.id.clone())
}

pub fn folder_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// Parent path for display, with the home directory abbreviated to `~`.
pub fn display_parent(p: &Path) -> String {
    let Some(parent) = p.parent() else { return String::new() };
    let s = parent.to_string_lossy().into_owned();
    if let Some(home) = home::home_dir() {
        let h = home.to_string_lossy();
        if !h.is_empty() && path_key(parent).starts_with(&path_key(&home)) {
            if let Some(rest) = s.get(h.len()..) {
                return format!("~{rest}");
            }
        }
    }
    s
}

/// Validate a new project folder name.
pub fn validate_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter a folder name".into());
    }
    if name == "." || name == ".." {
        return Err("Invalid folder name".into());
    }
    if let Some(c) = name.chars().find(|c| "<>:\"/\\|?*".contains(*c) || c.is_control()) {
        return Err(format!("Name can't contain '{c}'"));
    }
    Ok(name)
}

/// Create `parent/name` (and optionally `git init` it). Returns the new folder.
pub fn create_project_dir(parent: &Path, name: &str, git_init: bool) -> Result<PathBuf, String> {
    let name = validate_name(name)?;
    if !parent.is_dir() {
        return Err("Parent folder no longer exists".into());
    }
    let dir = parent.join(name);
    if dir.exists() && !dir.is_dir() {
        return Err("A file with that name exists".into());
    }
    fs::create_dir_all(&dir).map_err(|e| format!("Create failed: {e}"))?;
    if git_init && !dir.join(".git").exists() {
        let mut cmd = Command::new("git");
        cmd.arg("init").arg("-q").current_dir(&dir);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        // Run off the UI thread; a missing git is not fatal (the folder is still usable).
        let _ = std::thread::Builder::new().name("jcode-git-init".into()).spawn(move || {
            let _ = cmd.output();
        });
    }
    Ok(dir)
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------------------------
// Native folder picker
// ---------------------------------------------------------------------------------------------

/// Result slot filled by the picker thread: `None` while pending, `Some(None)` when cancelled.
pub type PickSlot = Arc<Mutex<Option<Option<PathBuf>>>>;

/// Open a folder picker on a background thread. `on_done` runs on that thread after the slot
/// is filled (used to wake the window).
pub fn pick_folder_async(
    title: String,
    start_dir: Option<PathBuf>,
    on_done: impl FnOnce() + Send + 'static,
) -> PickSlot {
    let slot: PickSlot = Arc::new(Mutex::new(None));
    let out = slot.clone();
    #[cfg(windows)]
    let owner = foreground_own_window();
    #[cfg(not(windows))]
    let owner = 0isize;
    let spawned = std::thread::Builder::new().name("jcode-folder-picker".into()).spawn(move || {
        let picked = pick_folder_blocking(&title, start_dir.as_deref(), owner);
        if let Ok(mut s) = out.lock() {
            *s = Some(picked);
        }
        on_done();
    });
    if spawned.is_err() {
        if let Ok(mut s) = slot.lock() {
            *s = Some(None);
        }
    }
    slot
}

/// Foreground HWND if it belongs to this process (the window the user just clicked). The
/// dialog is owned by it, so Windows centers it on that window's monitor (multi-monitor safe)
/// and keeps it above jcode+. Falls back to no owner rather than parenting a foreign window.
#[cfg(windows)]
fn foreground_own_window() -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return 0;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == std::process::id() { hwnd as isize } else { 0 }
    }
}

#[cfg(windows)]
fn pick_folder_blocking(title: &str, start_dir: Option<&Path>, owner: isize) -> Option<PathBuf> {
    win_picker::pick(title, start_dir, owner)
}

#[cfg(not(windows))]
fn pick_folder_blocking(title: &str, start_dir: Option<&Path>, _owner: isize) -> Option<PathBuf> {
    let start = start_dir.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let attempts: Vec<(&str, Vec<String>)> = if cfg!(target_os = "macos") {
        vec![(
            "osascript",
            vec![
                "-e".into(),
                format!("POSIX path of (choose folder with prompt \"{}\")", title.replace('"', "'")),
            ],
        )]
    } else {
        vec![
            (
                "zenity",
                vec![
                    "--file-selection".into(),
                    "--directory".into(),
                    format!("--title={title}"),
                    format!("--filename={start}/"),
                ],
            ),
            ("kdialog", vec!["--getexistingdirectory".into(), start.clone(), "--title".into(), title.into()]),
        ]
    };
    for (bin, args) in attempts {
        let Ok(out) = Command::new(bin).args(&args).output() else { continue };
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return (!s.is_empty()).then(|| PathBuf::from(s)).filter(|p| p.is_dir());
    }
    None
}

#[cfg(windows)]
mod win_picker {
    //! Minimal raw-COM `IFileOpenDialog` (FOS_PICKFOLDERS) wrapper over windows-sys.

    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

    const IID_IFILEOPENDIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
    const IID_ISHELLITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

    type Fp = usize;

    #[repr(C)]
    struct IUnknownVtbl {
        _query_interface: Fp,
        _add_ref: Fp,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    /// `IFileDialog` vtable prefix (IUnknown + IModalWindow + IFileDialog up to GetResult).
    #[repr(C)]
    struct FileDialogVtbl {
        base: IUnknownVtbl,
        show: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
        _set_file_types: Fp,
        _set_file_type_index: Fp,
        _get_file_type_index: Fp,
        _advise: Fp,
        _unadvise: Fp,
        set_options: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        _set_default_folder: Fp,
        set_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        _get_folder: Fp,
        _get_current_selection: Fp,
        _set_file_name: Fp,
        _get_file_name: Fp,
        set_title: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        _set_ok_button_label: Fp,
        _set_file_name_label: Fp,
        get_result: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct ShellItemVtbl {
        base: IUnknownVtbl,
        _bind_to_handler: Fp,
        _get_parent: Fp,
        get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut PWSTR) -> HRESULT,
    }

    unsafe fn vtbl<T>(obj: *mut c_void) -> &'static T {
        unsafe { &**(obj as *const *const T) }
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            unsafe { (vtbl::<IUnknownVtbl>(obj).release)(obj) };
        }
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn pick(title: &str, start_dir: Option<&Path>, owner: isize) -> Option<PathBuf> {
        unsafe {
            let hr = CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            let com_ok = hr >= 0;
            let result = pick_inner(title, start_dir, owner);
            if com_ok {
                CoUninitialize();
            }
            result
        }
    }

    unsafe fn pick_inner(title: &str, start_dir: Option<&Path>, owner: isize) -> Option<PathBuf> {
        unsafe {
            let mut dialog: *mut c_void = null_mut();
            let hr = CoCreateInstance(
                &FileOpenDialog,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IFILEOPENDIALOG,
                &mut dialog,
            );
            if hr < 0 || dialog.is_null() {
                return None;
            }
            let fd = vtbl::<FileDialogVtbl>(dialog);

            let mut opts = 0u32;
            (fd.get_options)(dialog, &mut opts);
            (fd.set_options)(
                dialog,
                opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
            );
            let title_w = wide(std::ffi::OsStr::new(title));
            (fd.set_title)(dialog, title_w.as_ptr());

            if let Some(dir) = start_dir.filter(|d| d.is_dir()) {
                let dir_w = wide(dir.as_os_str());
                let mut item: *mut c_void = null_mut();
                if SHCreateItemFromParsingName(dir_w.as_ptr(), null_mut(), &IID_ISHELLITEM, &mut item)
                    >= 0
                    && !item.is_null()
                {
                    (fd.set_folder)(dialog, item);
                    release(item);
                }
            }

            let mut picked = None;
            if (fd.show)(dialog, owner as HWND) >= 0 {
                let mut item: *mut c_void = null_mut();
                if (fd.get_result)(dialog, &mut item) >= 0 && !item.is_null() {
                    let si = vtbl::<ShellItemVtbl>(item);
                    let mut name: PWSTR = null_mut();
                    if (si.get_display_name)(item, SIGDN_FILESYSPATH, &mut name) >= 0
                        && !name.is_null()
                    {
                        let mut len = 0usize;
                        while *name.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(name, len);
                        picked = Some(PathBuf::from(std::ffi::OsString::from_wide(slice)));
                        CoTaskMemFree(name as *const c_void);
                    }
                    release(item);
                }
            }
            release(dialog);
            picked
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Workspace state + sidebar view
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickPurpose {
    Open,
    NewProjectParent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewProjectInput {
    pub parent: PathBuf,
    pub name: String,
    pub git_init: bool,
    pub error: Option<String>,
}

/// In-flight folder pick plus what is needed to spawn the tab when it completes.
struct PendingPick {
    purpose: PickPurpose,
    slot: PickSlot,
    window_id: WindowId,
    proxy: EventLoopProxy<Event>,
}

#[derive(Default)]
pub struct ProjectsState {
    pub store: ProjectStore,
    loaded: bool,
    /// Background `projects.json` load / session-history seed in flight.
    loading: Option<Arc<Mutex<Option<ProjectStore>>>>,
    /// Sidebar rows need rebuilding (store or active project changed).
    view_dirty: bool,
    last_active: Option<PathBuf>,
    pending: Option<PendingPick>,
    pub input: Option<NewProjectInput>,
    status: Option<(String, Instant)>,
    /// `threads::generation()` the project summaries were read at.
    threads_gen: u64,
    /// `threads::set_wake` was called with this window's proxy.
    threads_wake_set: bool,
}

impl ProjectsState {
    /// Kick off (once) a background load; adopt the result when ready. Never blocks.
    pub fn ensure_loaded(&mut self, jcode_home: Option<PathBuf>, wake: Option<EventProxy>) {
        if self.loaded {
            return;
        }
        if let Some(slot) = &self.loading {
            if let Some(store) = slot.lock().ok().and_then(|mut s| s.take()) {
                // Keep anything touched while loading (e.g. a project opened immediately).
                let touched = !self.store.projects.is_empty();
                let mut store = store;
                for p in self.store.projects.drain(..) {
                    store.projects.push(p);
                }
                store.normalize();
                self.store = store;
                self.loaded = true;
                self.loading = None;
                self.view_dirty = true;
                if touched {
                    self.save_async();
                }
            }
            return;
        }
        let slot = Arc::new(Mutex::new(None));
        let out = slot.clone();
        let spawned = std::thread::Builder::new().name("jcode-projects-load".into()).spawn(move || {
            let store = ProjectStore::load_or_seed(jcode_home.as_deref());
            if let Ok(mut s) = out.lock() {
                *s = Some(store);
            }
            if let Some(w) = wake {
                w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
            }
        });
        if spawned.is_ok() {
            self.loading = Some(slot);
        } else {
            self.loaded = true;
        }
    }

    pub fn is_picking(&self) -> bool {
        self.pending.is_some()
    }

    fn flash(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    /// Persist the store off the UI thread.
    fn save_async(&mut self) {
        self.view_dirty = true;
        if !self.loaded {
            // Saving now would clobber the not-yet-loaded file; the merge on load keeps it.
            return;
        }
        let store = self.store.clone();
        let _ = std::thread::Builder::new().name("jcode-projects-save".into()).spawn(move || {
            let _ = store.save();
        });
    }
}

/// Clickable targets inside the sidebar PROJECTS section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectHit {
    Select(usize),
    OpenFolder,
    NewProject,
    ToggleGitInit,
    Create,
    Cancel,
    FocusInput,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectRowView {
    pub name: String,
    pub parent: String,
    pub active: bool,
    /// One-line project description (from `threads::project_summary`), muted under the name.
    pub summary: String,
}

/// Snapshot of project state handed to the sidebar each frame.
#[derive(Clone, Debug, Default)]
pub struct ProjectsView {
    pub rows: Vec<ProjectRowView>,
    pub input: Option<NewProjectInput>,
    pub picking: bool,
    pub status: Option<String>,
    pub hover: Option<(f32, f32)>,
}

/// Sidebar layout metrics shared with `sidebar.rs`.
pub struct SectionMetrics {
    pub pad_x: f32,
    pub inner_w: f32,
    pub row_h: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub limit_y: f32,
    /// Draw the `PROJECTS` caption (false when the sidebar draws a foldable header itself).
    pub draw_header: bool,
}

fn push_text(text: &mut Vec<OverlayTextLine>, x: f32, y: f32, s: String, fg: crate::display::color::Rgb, bg: crate::display::color::Rgb) {
    if !s.is_empty() {
        text.push(OverlayTextLine { x: x.round(), y: y.round(), text: s, fg, bg });
    }
}

/// Draw the PROJECTS section starting at `cur_y`; returns the next free y.
pub fn build_section(
    view: &ProjectsView,
    m: &SectionMetrics,
    mut cur_y: f32,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
    zones: &mut Vec<(PaneRect, SidebarHit)>,
) -> f32 {
    let (cw, ch, row_h) = (m.cell_w, m.cell_h, m.row_h);
    let max_chars = ((m.inner_w - 14.0) / cw).floor().max(4.0) as usize;
    let text_y = |y: f32, h: f32| (y + (h - ch) * 0.5).round().max(y + 1.0);
    let hover_bg = chrome::mix(pal.sidebar_bg, pal.pill_bg, 0.7);

    if m.draw_header {
        if cur_y + ch + 4.0 >= m.limit_y {
            return cur_y;
        }
        push_text(text, m.pad_x, cur_y, "PROJECTS".into(), pal.text_muted, pal.sidebar_bg);
        cur_y += (ch + 6.0).round();
    }

    for (i, row) in view.rows.iter().enumerate().take(MAX_VISIBLE) {
        if cur_y + row_h >= m.limit_y {
            break;
        }
        let two_line = !row.summary.is_empty() && cur_y + row_h + ch < m.limit_y;
        let h = if two_line { (row_h + ch - 2.0).round() } else { row_h };
        let r = PaneRect::new(m.pad_x, cur_y, m.inner_w, h);
        let hovered = is_hover(view.hover, r);
        let bg = if row.active {
            pal.pill_active_bg
        } else if hovered {
            hover_bg
        } else {
            pal.sidebar_bg
        };
        if row.active || hovered {
            chrome::rounded_rect(rects, r, bg);
        }
        if row.active {
            chrome::fill(rects, PaneRect::new(r.x, r.y + 3.0, 2.0, (r.height - 6.0).max(1.0)), pal.accent);
        }
        let name = ellipsize(&row.name, max_chars);
        let name_len = name.chars().count();
        let ty = text_y(cur_y, row_h);
        let fg = if row.active { pal.text_primary } else { chrome::mix(pal.text_muted, pal.text_primary, 0.6) };
        push_text(text, r.x + 8.0, ty, name, fg, bg);
        let remaining = max_chars.saturating_sub(name_len + 2);
        if remaining >= 5 && !row.parent.is_empty() {
            push_text(
                text,
                r.x + 8.0 + text_px(name_len + 2, cw),
                ty,
                ellipsize_left(&row.parent, remaining),
                pal.text_muted,
                bg,
            );
        }
        if two_line {
            let sy = (ty + ch - 1.0).round();
            push_text(text, r.x + 8.0, sy, ellipsize(&row.summary, max_chars), pal.text_muted, bg);
        }
        zones.push((r, SidebarHit::Project(ProjectHit::Select(i))));
        cur_y += h + 2.0;
    }
    if view.rows.is_empty() && cur_y + row_h < m.limit_y {
        push_text(text, m.pad_x + 8.0, text_y(cur_y, row_h), ellipsize("No projects yet", max_chars), pal.text_muted, pal.sidebar_bg);
        cur_y += row_h + 2.0;
    }

    match &view.input {
        Some(input) => cur_y = build_input(input, view, m, cur_y + 2.0, pal, rects, text, zones),
        None => {
            // Two half-width outlined buttons: Open... | New...
            let btn_h = row_h;
            if cur_y + btn_h + 2.0 < m.limit_y {
                let gap = 6.0;
                let half = ((m.inner_w - gap) / 2.0).floor();
                let buttons = [
                    (
                        if view.picking { "Picking..." } else { "Open..." },
                        ProjectHit::OpenFolder,
                        PaneRect::new(m.pad_x, cur_y + 2.0, half, btn_h),
                    ),
                    (
                        "New...",
                        ProjectHit::NewProject,
                        PaneRect::new(m.pad_x + half + gap, cur_y + 2.0, m.inner_w - half - gap, btn_h),
                    ),
                ];
                for (label, hit, r) in buttons {
                    let inner = if is_hover(view.hover, r) { hover_bg } else { pal.sidebar_bg };
                    chrome::rounded_outline(rects, r, pal.border, inner);
                    let chars = ((r.width - 8.0) / cw).floor().max(1.0) as usize;
                    let label = ellipsize(label, chars);
                    let lx = r.x + ((r.width - text_px(label.chars().count(), cw)) / 2.0).max(4.0);
                    push_text(text, lx, text_y(r.y, r.height), label, pal.text_primary, inner);
                    zones.push((r, SidebarHit::Project(hit)));
                }
                cur_y += btn_h + 4.0;
            }
        },
    }

    if let Some(status) = &view.status {
        if cur_y + row_h < m.limit_y {
            push_text(text, m.pad_x + 2.0, text_y(cur_y, row_h), ellipsize(status, max_chars + 1), pal.warning, pal.sidebar_bg);
            cur_y += row_h;
        }
    }
    cur_y + 10.0
}

#[allow(clippy::too_many_arguments)]
fn build_input(
    input: &NewProjectInput,
    view: &ProjectsView,
    m: &SectionMetrics,
    mut cur_y: f32,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
    zones: &mut Vec<(PaneRect, SidebarHit)>,
) -> f32 {
    let (cw, ch, row_h) = (m.cell_w, m.cell_h, m.row_h);
    let max_chars = ((m.inner_w - 14.0) / cw).floor().max(4.0) as usize;
    let text_y = |y: f32, h: f32| (y + (h - ch) * 0.5).round().max(y + 1.0);
    let hover_bg = chrome::mix(pal.sidebar_bg, pal.pill_bg, 0.7);
    let field_bg = pal.pane_bg;

    // "in <parent>" caption.
    if cur_y + row_h >= m.limit_y {
        return cur_y;
    }
    let parent = format!("in {}", input.parent.to_string_lossy());
    push_text(text, m.pad_x + 2.0, text_y(cur_y, row_h), ellipsize_left(&parent, max_chars + 1), pal.text_muted, pal.sidebar_bg);
    cur_y += row_h;

    // Name field with caret.
    if cur_y + row_h + 4.0 >= m.limit_y {
        return cur_y;
    }
    let field = PaneRect::new(m.pad_x, cur_y, m.inner_w, row_h + 4.0);
    chrome::rounded_outline(rects, field, pal.border_focus, field_bg);
    let visible = max_chars.saturating_sub(1);
    let shown: String = {
        let n = input.name.chars().count();
        input.name.chars().skip(n.saturating_sub(visible)).collect()
    };
    let shown_len = shown.chars().count();
    let ty = text_y(field.y, field.height);
    if shown.is_empty() {
        push_text(text, field.x + 8.0, ty, ellipsize("project-name", visible), pal.text_muted, field_bg);
    } else {
        push_text(text, field.x + 8.0, ty, shown, pal.text_primary, field_bg);
    }
    let caret_x = if input.name.is_empty() { field.x + 7.0 } else { field.x + 8.0 + text_px(shown_len, cw) };
    chrome::fill(rects, PaneRect::new(caret_x.round(), ty, 1.0, ch.round()), pal.accent);
    zones.push((field, SidebarHit::Project(ProjectHit::FocusInput)));
    cur_y += field.height + 4.0;

    // git init toggle.
    if cur_y + row_h < m.limit_y {
        let r = PaneRect::new(m.pad_x, cur_y, m.inner_w, row_h);
        let bg = if is_hover(view.hover, r) { hover_bg } else { pal.sidebar_bg };
        if bg != pal.sidebar_bg {
            chrome::rounded_rect(rects, r, bg);
        }
        let mark = if input.git_init { "[x]" } else { "[ ]" };
        push_text(text, r.x + 4.0, text_y(r.y, r.height), ellipsize(&format!("{mark} git init"), max_chars), pal.text_muted, bg);
        zones.push((r, SidebarHit::Project(ProjectHit::ToggleGitInit)));
        cur_y += row_h + 2.0;
    }

    // Create | Cancel buttons.
    if cur_y + row_h < m.limit_y {
        let gap = 6.0;
        let half = ((m.inner_w - gap) / 2.0).floor();
        let create = PaneRect::new(m.pad_x, cur_y, half, row_h);
        let cancel = PaneRect::new(m.pad_x + half + gap, cur_y, m.inner_w - half - gap, row_h);
        for (label, hit, r, primary) in
            [("Create", ProjectHit::Create, create, true), ("Cancel", ProjectHit::Cancel, cancel, false)]
        {
            let hovered = is_hover(view.hover, r);
            let inner = match (primary, hovered) {
                (true, _) => pal.pill_active_bg,
                (false, true) => hover_bg,
                (false, false) => pal.sidebar_bg,
            };
            let border = if primary { pal.border_focus } else { pal.border };
            chrome::rounded_outline(rects, r, border, inner);
            let chars = ((r.width - 8.0) / cw).floor().max(1.0) as usize;
            let label = ellipsize(label, chars);
            let lx = r.x + ((r.width - text_px(label.chars().count(), cw)) / 2.0).max(4.0);
            push_text(text, lx, text_y(r.y, r.height), label, pal.text_primary, inner);
            zones.push((r, SidebarHit::Project(hit)));
        }
        cur_y += row_h + 2.0;
    }

    if let Some(err) = &input.error {
        if cur_y + row_h < m.limit_y {
            push_text(text, m.pad_x + 2.0, text_y(cur_y, row_h), ellipsize(err, max_chars + 1), pal.danger, pal.sidebar_bg);
            cur_y += row_h;
        }
    }
    cur_y
}

/// Keep the tail of a long path visible: `..\parent\dir`.
fn ellipsize_left(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    if max <= 2 {
        return s.chars().skip(n - max).collect();
    }
    let tail: String = s.chars().skip(n - (max - 2)).collect();
    format!("..{tail}")
}

// ---------------------------------------------------------------------------------------------
// Workspace glue (keeps hooks in workspace/mod.rs to one-liners)
// ---------------------------------------------------------------------------------------------

impl Workspace {
    fn jcode_home_path() -> Option<PathBuf> {
        std::env::var_os("JCODE_HOME").map(Into::into)
    }

    /// Wake handle for background work (any terminal pane's proxy targets this window).
    fn projects_wake_proxy(&self) -> Option<EventProxy> {
        self.panes.values().find_map(|p| match &p.kind {
            PaneKind::Terminal(tp) => Some(tp.event_proxy.clone()),
            PaneKind::Info(_) => None,
        })
    }

    /// Update the sidebar's projects snapshot in place. Call before `sidebar.build`.
    /// Cheap per frame: rows are rebuilt only when the store or active project changes.
    pub fn sync_projects_view(&mut self) {
        let wake = self.projects_wake_proxy();
        if !self.projects.loaded {
            self.projects.ensure_loaded(Self::jcode_home_path(), wake.clone());
        }
        if !self.projects.threads_wake_set {
            if let Some(w) = &wake {
                crate::workspace::threads::set_wake(w.clone());
                self.projects.threads_wake_set = true;
            }
        }
        let generation = crate::workspace::threads::generation();
        if generation != self.projects.threads_gen {
            self.projects.threads_gen = generation;
            self.projects.view_dirty = true;
        }
        self.sidebar.wake = wake;
        if self.projects.status.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(6)) {
            self.projects.status = None;
        }
        let active = self.spawn_defaults.cwd.as_deref();
        let active_changed = match (active, self.projects.last_active.as_deref()) {
            (Some(a), Some(b)) => !same_path(a, b),
            (None, None) => false,
            _ => true,
        };
        if active_changed {
            self.projects.last_active = active.map(Path::to_path_buf);
            self.projects.view_dirty = true;
            self.sidebar.set_project_filter(self.projects.last_active.clone());
        }

        let view = self.sidebar.projects.get_or_insert_with(Default::default);
        if std::mem::take(&mut self.projects.view_dirty) {
            let active = self.projects.last_active.as_deref();
            view.rows.clear();
            view.rows.extend(self.projects.store.projects.iter().take(MAX_VISIBLE).map(|p| {
                ProjectRowView {
                    name: p.name.clone(),
                    parent: display_parent(&p.path),
                    active: active.is_some_and(|a| same_path(a, &p.path)),
                    summary: crate::workspace::threads::project_summary(&p.path).unwrap_or_default(),
                }
            }));
        }
        view.hover = self.hover_pos;
        view.picking = self.projects.pending.is_some();
        if view.input != self.projects.input {
            view.input = self.projects.input.clone();
        }
        let status = self.projects.status.as_ref().map(|(s, _)| s.as_str());
        if view.status.as_deref() != status {
            view.status = status.map(str::to_owned);
        }
    }

    /// Make `path` the active project and pick up where it was left off: focus a tab already
    /// open in it, else resume its most recent jcode thread, else open a new jcode tab.
    pub fn open_project(
        &mut self,
        path: PathBuf,
        config: &Rc<UiConfig>,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        if !path.is_dir() {
            self.projects.store.remove(&path);
            self.projects.save_async();
            self.projects.flash("Folder no longer exists");
            return;
        }
        self.projects.store.touch(&path);
        self.projects.save_async();
        self.spawn_defaults.cwd = Some(path.clone());

        // A terminal already running in this project (launched there or resumed there).
        let open = self.tabs.iter().enumerate().find_map(|(idx, tab)| {
            let pid = self.panes.keys().copied().filter(|pid| tab.root.contains(*pid)).find(|pid| {
                matches!(self.panes.get(pid).map(|p| &p.kind), Some(PaneKind::Terminal(_)))
                    && pane_project_dir(*pid).is_some_and(|d| same_path(&d, &path))
            })?;
            Some((idx, pid))
        });
        if let Some((idx, pid)) = open {
            self.select_tab(idx);
            self.tabs[idx].focused_pane = pid;
            return;
        }

        if let Some(last) = latest_thread_in(&path) {
            if self.open_thread(&last, config, *window_size, window_id, proxy) {
                return;
            }
        }
        match self.spawn_default_pane(config, *window_size, window_id, proxy) {
            Ok(pane) => self.add_tab(pane),
            Err(err) => self.projects.flash(format!("Spawn failed: {err}")),
        }
    }

    fn start_folder_pick(&mut self, purpose: PickPurpose, window_id: WindowId, proxy: &EventLoopProxy<Event>) {
        if self.projects.is_picking() {
            return;
        }
        let title = match purpose {
            PickPurpose::Open => "Open project folder",
            PickPurpose::NewProjectParent => "Choose where to create the new project",
        };
        let start = self.project_dir().and_then(|p| p.parent().map(Path::to_path_buf));
        let wake = proxy.clone();
        let slot = pick_folder_async(title.into(), start, move || {
            let _ = wake.send_event(Event::new(EventType::Terminal(TerminalEvent::Wakeup), window_id));
        });
        self.projects.pending = Some(PendingPick { purpose, slot, window_id, proxy: proxy.clone() });
    }

    /// Handle a click inside the PROJECTS section.
    pub fn handle_project_hit(
        &mut self,
        hit: ProjectHit,
        config: &Rc<UiConfig>,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        match hit {
            ProjectHit::Select(i) => {
                if let Some(p) = self.projects.store.projects.get(i).map(|p| p.path.clone()) {
                    self.projects.input = None;
                    self.open_project(p, config, window_size, window_id, proxy);
                }
            },
            ProjectHit::OpenFolder => self.start_folder_pick(PickPurpose::Open, window_id, proxy),
            ProjectHit::NewProject => {
                self.start_folder_pick(PickPurpose::NewProjectParent, window_id, proxy)
            },
            ProjectHit::ToggleGitInit => {
                if let Some(input) = &mut self.projects.input {
                    input.git_init = !input.git_init;
                }
            },
            ProjectHit::Create => self.submit_new_project(config, window_size, window_id, proxy),
            ProjectHit::Cancel => self.projects.input = None,
            ProjectHit::FocusInput => {},
        }
    }

    fn submit_new_project(
        &mut self,
        config: &Rc<UiConfig>,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        let Some(input) = self.projects.input.as_mut() else { return };
        match create_project_dir(&input.parent, &input.name, input.git_init) {
            Ok(dir) => {
                self.projects.input = None;
                self.open_project(dir, config, window_size, window_id, proxy);
            },
            Err(err) => input.error = Some(err),
        }
    }

    /// Whether any top-bar popup (model or effort dropdown) is open. Only one may be open, and
    /// while one is, other keyboard consumers (the new-project name field) must yield.
    pub fn any_popup_open(&self) -> bool {
        self.model_picker.is_open()
    }

    /// Keyboard for the inline new-project name field. Returns true when consumed.
    pub fn projects_handle_key(
        &mut self,
        key: &KeyEvent,
        config: &Rc<UiConfig>,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        // Open top-bar dropdowns (model/effort) own the keyboard; never let Enter create here.
        if self.projects.input.is_none() || self.any_popup_open() {
            return false;
        }
        let Some(input) = self.projects.input.as_mut() else { return false };
        match &key.logical_key {
            Key::Named(NamedKey::Enter) => {
                self.submit_new_project(config, window_size, window_id, proxy);
            },
            Key::Named(NamedKey::Escape) => self.projects.input = None,
            Key::Named(NamedKey::Backspace) => {
                input.name.pop();
                input.error = None;
            },
            Key::Named(NamedKey::Tab) => input.git_init = !input.git_init,
            _ => {
                if let Some(t) = key.text.as_ref() {
                    let clean: String = t.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() && input.name.chars().count() < 120 {
                        input.name.push_str(&clean);
                        input.error = None;
                    }
                }
            },
        }
        true
    }

    /// Deliver a finished folder-picker result (call once per frame before `build_overlay`).
    /// Returns true when the UI changed.
    pub fn poll_projects(&mut self, config: &Rc<UiConfig>, window_size: &SizeInfo) -> bool {
        let Some(pending) = &self.projects.pending else { return false };
        let Some(result) = pending.slot.lock().ok().and_then(|mut s| s.take()) else {
            return false;
        };
        let Some(PendingPick { purpose, window_id, proxy, .. }) = self.projects.pending.take() else {
            return false;
        };
        let Some(dir) = result else { return true };
        match purpose {
            PickPurpose::Open => self.open_project(dir, config, window_size, window_id, &proxy),
            PickPurpose::NewProjectParent => {
                self.profile.show_sidebar = true;
                self.projects.input =
                    Some(NewProjectInput { parent: dir, name: String::new(), git_init: true, error: None });
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_a_project_resumes_its_latest_thread() {
        use crate::workspace::threads::ThreadInfo;
        let t = |id: &str, updated| ThreadInfo { id: id.into(), updated, ..Default::default() };
        assert_eq!(latest_thread(&[]), None);
        assert_eq!(latest_thread(&[t("old", 10), t("new", 30), t("mid", 20)]).as_deref(), Some("new"));
        assert_eq!(latest_thread(&[t("", 99), t("a", 1)]).as_deref(), Some("a"));
    }
    #[test]
    fn extracts_json_strings_with_escapes() {
        let s = r#"{"id":"abc","title":"Repo F:\\jcode+ \"x\"","messages":[{"content":"{\"working_dir\":\"nope\"}"}],"working_dir":"F:\\jcode+","short_name":"fox"}"#;
        assert_eq!(extract_json_string(s, "id", false).as_deref(), Some("abc"));
        assert_eq!(extract_json_string(s, "title", false).as_deref(), Some("Repo F:\\jcode+ \"x\""));
        assert_eq!(extract_json_string(s, "working_dir", true).as_deref(), Some("F:\\jcode+"));
        assert_eq!(extract_json_string(s, "missing", true), None);
    }

    #[test]
    fn reads_meta_from_head_and_tail_of_large_file() {
        let dir = std::env::temp_dir().join(format!("jcode_proj_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.json");
        let filler = "x".repeat(50_000);
        let body = format!(
            r#"{{"id":"sess1","title":"Hello","messages":["{filler}"],"working_dir":"C:\\work\\proj","short_name":"cat"}}"#
        );
        fs::write(&path, body).unwrap();
        let meta = read_session_meta(&path).unwrap();
        assert_eq!(meta.id.as_deref(), Some("sess1"));
        assert_eq!(meta.title.as_deref(), Some("Hello"));
        assert_eq!(meta.working_dir.as_deref(), Some("C:\\work\\proj"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_touch_dedupes_and_orders() {
        let mut store = ProjectStore::default();
        store.projects.push(ProjectEntry::new(PathBuf::from("/a/one"), 10));
        store.projects.push(ProjectEntry::new(PathBuf::from("/a/two"), 20));
        store.normalize();
        assert_eq!(store.projects[0].name, "two");
        store.touch(Path::new("/a/one/"));
        assert_eq!(store.projects.len(), 2);
        assert_eq!(store.projects[0].name, "one");
    }

    #[test]
    fn validates_and_creates_project_dir() {
        assert!(validate_name("  ").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("..").is_err());
        assert_eq!(validate_name(" demo ").unwrap(), "demo");
        let parent = std::env::temp_dir().join(format!("jcode_proj_new_{}", std::process::id()));
        fs::create_dir_all(&parent).unwrap();
        let dir = create_project_dir(&parent, "demo", false).unwrap();
        assert!(dir.is_dir());
        assert_eq!(folder_name(&dir), "demo");
        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn left_ellipsis_keeps_tail() {
        assert_eq!(ellipsize_left("C:\\Users\\me\\code", 8), "..e\\code");
        assert_eq!(ellipsize_left("short", 8), "short");
    }

    #[test]
    fn section_build_is_cheap_and_hit_testable() {
        let pal = crate::workspace::theme::StudioProfile::default().palette();
        let rows = (0..10)
            .map(|i| ProjectRowView { name: format!("proj{i}"), parent: "~\\code".into(), active: i == 1, summary: if i % 2 == 0 { "A tiny demo app".into() } else { String::new() } })
            .collect();
        let mut view = ProjectsView { rows, ..Default::default() };
        let m = SectionMetrics { pad_x: 10.0, inner_w: 180.0, row_h: 22.0, cell_w: 8.0, cell_h: 16.0, limit_y: 2000.0, draw_header: true };
        let (mut rects, mut text, mut zones) = (Vec::new(), Vec::new(), Vec::new());
        let t = Instant::now();
        for _ in 0..1000 {
            rects.clear();
            text.clear();
            zones.clear();
            build_section(&view, &m, 0.0, &pal, &mut rects, &mut text, &mut zones);
        }
        let per_frame = t.elapsed() / 1000;
        eprintln!("projects section: {} rects, {} text, {per_frame:?}/frame", rects.len(), text.len());
        // +3 muted project-summary lines (rows 0, 2, 4).
        assert!(rects.len() <= 24 && text.len() <= 19);
        assert!(per_frame < Duration::from_millis(1));
        // 6 visible rows + Open/New buttons.
        assert_eq!(zones.len(), MAX_VISIBLE + 2);
        assert!(zones.iter().any(|(_, h)| *h == SidebarHit::Project(ProjectHit::Select(1))));

        view.input = Some(NewProjectInput {
            parent: PathBuf::from("C:\\code"),
            name: "demo".into(),
            git_init: true,
            error: Some("oops".into()),
        });
        zones.clear();
        build_section(&view, &m, 0.0, &pal, &mut rects, &mut text, &mut zones);
        for hit in [ProjectHit::FocusInput, ProjectHit::ToggleGitInit, ProjectHit::Create, ProjectHit::Cancel] {
            assert!(zones.iter().any(|(_, h)| *h == SidebarHit::Project(hit.clone())));
        }
    }
}
