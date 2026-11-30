//! jcode+ branding and default program selection.

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::config::ui_config::Program;

/// Product name.
pub const PRODUCT_NAME: &str = "jcode+";

/// Program launched by default.
pub const JCODE_PROGRAM: &str = "jcode";

/// Environment variable disabling the jcode auto-launch.
pub const SHELL_ONLY_ENV: &str = "JCODE_PLUS_SHELL_ONLY";

/// Config directory and file stems checked for jcode+.
pub const CONFIG_NAMES: [&str; 2] = ["jcode+", "jcode-plus"];

/// Marker file next to `jcode-plus.exe` that makes a build portable (settings in
/// `.jcode-plus\` beside the executable). The portable zip ships it; the installer does not.
pub const PORTABLE_MARKER: &str = "portable.txt";

/// Resolve the portable `jcode+` root directory: the project root when running from a source
/// checkout's `target/`, or the executable's folder when it is a portable install (marker file
/// or an existing `.jcode-plus\` there). `None` for installed copies, which keep settings in
/// the per-user config directory.
pub fn studio_root_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    for ancestor in exe_dir.ancestors().take(4) {
        if ancestor.join("Cargo.toml").is_file() && ancestor.join("alacritty").is_dir() {
            return Some(ancestor.to_path_buf());
        }
    }
    is_portable_dir(exe_dir).then(|| exe_dir.to_path_buf())
}

fn is_portable_dir(dir: &Path) -> bool {
    dir.join(PORTABLE_MARKER).is_file() || dir.join(".jcode-plus").is_dir()
}

/// Primary config directory for jcode+ studio & settings files.
pub fn studio_config_dir() -> Option<PathBuf> {
    if let Some(root) = studio_root_dir() {
        return Some(root.join(".jcode-plus"));
    }
    #[cfg(windows)]
    {
        dirs::config_dir().map(|p| p.join("jcode+"))
    }
    #[cfg(not(windows))]
    {
        env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home::home_dir().map(|h| h.join(".config")))
            .map(|p| p.join("jcode+"))
    }
}

/// Per-user folder for caches and logs (`jcode-plus` inside `%LOCALAPPDATA%` on Windows,
/// `~/Library/Application Support` on macOS, `$XDG_DATA_HOME` or `~/.local/share` elsewhere).
pub fn local_data_dir() -> PathBuf {
    #[cfg(windows)]
    let base = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = home::home_dir().map(|h| h.join("Library").join("Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home::home_dir().map(|h| h.join(".local").join("share")));
    base.unwrap_or_else(env::temp_dir).join("jcode-plus")
}

static NEXT_WINDOW_ID: AtomicU32 = AtomicU32::new(1);

/// Allocate a unique id for a new terminal, exported as `KITTY_WINDOW_ID`.
pub fn next_window_id() -> u32 {
    NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed)
}

/// Environment variables exported to every child process.
pub fn child_env(window_id: u32) -> Vec<(String, String)> {
    vec![
        ("TERM_PROGRAM".into(), PRODUCT_NAME.into()),
        ("TERM_PROGRAM_VERSION".into(), env!("CARGO_PKG_VERSION").into()),
        ("JCODE_PLUS".into(), "1".into()),
        ("KITTY_WINDOW_ID".into(), window_id.to_string()),
    ]
}

/// Whether `program` is jcode itself (any path, with or without `.exe`).
pub fn is_jcode_program(program: &str) -> bool {
    Path::new(program).file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case(JCODE_PROGRAM))
}

/// Background `jcode server start` kicked off at launch, joined by the first jcode pane.
#[cfg(windows)]
static SERVER_PREWARM: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(None);

/// When jcode's server was last confirmed running (skips the check for panes opened in a burst).
#[cfg(windows)]
static SERVER_CHECKED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// Start jcode's shared server in the background at launch, so the first pane rarely waits.
pub fn prewarm_jcode_server(program: &str) {
    #[cfg(windows)]
    if is_jcode_program(program) {
        let program = program.to_owned();
        let handle = std::thread::Builder::new()
            .name("jcode server start".into())
            .spawn(move || start_jcode_server(&program))
            .ok();
        *SERVER_PREWARM.lock().unwrap_or_else(|e| e.into_inner()) = handle;
    }
    #[cfg(not(windows))]
    let _ = program;
}

/// Windows: make sure jcode's shared server runs on a hidden console of its own before a pane
/// starts jcode.
///
/// The first jcode TUI that finds no server starts one, and jcode builds before the fix let the
/// server inherit that pane's console. Every tool command the agent runs (cmd, PowerShell, git,
/// ...) then shares the pane's ConPTY: their terminal queries are answered into the jcode prompt
/// (text like `[40;5R` or `]11;rgb:...` appears in it, or a stray Esc stops a turn) and their
/// console reads swallow the TUI's own input. Starting the server here with `jcode server start`
/// on a hidden console keeps all of that off the panes, whatever jcode version is installed.
pub fn ensure_jcode_server(program: &str) {
    #[cfg(windows)]
    if is_jcode_program(program) {
        use std::time::{Duration, Instant};
        let prewarm = SERVER_PREWARM.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = prewarm {
            let _ = handle.join();
            *SERVER_CHECKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            return;
        }
        let recent = SERVER_CHECKED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|at| at.elapsed() < Duration::from_secs(10));
        if !recent {
            start_jcode_server(program);
            *SERVER_CHECKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
    }
    #[cfg(not(windows))]
    let _ = program;
}

/// Run `jcode server start` (a no-op when the server is up) on a hidden console and wait for it.
#[cfg(windows)]
fn start_jcode_server(program: &str) {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(["server", "start", "--no-update", "--quiet"])
        .envs(child_env(0).into_iter().filter(|(key, _)| key != "KITTY_WINDOW_ID"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            log::warn!("jcode server start: {err}");
            return;
        },
    };
    let deadline = started + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                log::info!("jcode server start: {status} after {:?}", started.elapsed());
                return;
            },
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                log::warn!("jcode server start still running after 15s, not waiting");
                return;
            },
            Err(err) => {
                log::warn!("jcode server start: {err}");
                return;
            },
        }
    }
}

/// Default program when no shell is configured: local `jcode` inside `jcode+` first,
/// then `PATH`, otherwise the OS shell.
pub fn default_program() -> Option<Program> {
    if env::var(SHELL_ONLY_ENV).is_ok_and(|v| v == "1") {
        return None;
    }

    let bin_name = if cfg!(windows) { "jcode.exe" } else { JCODE_PROGRAM };
    if let Ok(exe) = env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join(bin_name);
        if is_executable(&sibling) {
            return Some(Program::Just(sibling.to_string_lossy().into_owned()));
        }
    }
    if let Some(root) = studio_root_dir() {
        for candidate in [
            root.join("bin").join(bin_name),
            root.join("target").join("release").join(bin_name),
            root.join(bin_name),
        ] {
            if is_executable(&candidate) {
                return Some(Program::Just(candidate.to_string_lossy().into_owned()));
            }
        }
    }

    let pathext = env::var_os("PATHEXT");
    if let Some(path) = env::var_os("PATH")
        && let Some(found) = find_in_path(JCODE_PROGRAM, &path, pathext.as_deref())
    {
        return Some(Program::Just(found.to_string_lossy().into_owned()));
    }

    // Apps launched from Finder, the Dock or a desktop launcher do not inherit the login
    // shell's PATH, so also try the usual install locations.
    #[cfg(unix)]
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(home) = home::home_dir() {
            dirs.extend([
                home.join(".local").join("bin"),
                home.join(".cargo").join("bin"),
                home.join(".jcode").join("bin"),
                home.join("bin"),
            ]);
        }
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
        let extra = env::join_paths(dirs).ok()?;
        find_in_path(JCODE_PROGRAM, &extra, None)
            .map(|path| Program::Just(path.to_string_lossy().into_owned()))
    }
    #[cfg(not(unix))]
    None
}

/// Search `program` in a `PATH`-style list, honoring `PATHEXT` on Windows.
pub fn find_in_path(program: &str, path: &OsStr, pathext: Option<&OsStr>) -> Option<PathBuf> {
    let extensions: Vec<String> = if cfg!(windows) {
        let pathext = pathext.map(|ext| ext.to_string_lossy().into_owned());
        let pathext = pathext.unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
        pathext.split(';').filter(|ext| !ext.is_empty()).map(str::to_owned).collect()
    } else {
        Vec::new()
    };

    env::split_paths(path).filter(|dir| !dir.as_os_str().is_empty()).find_map(|dir| {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        extensions.iter().find_map(|ext| {
            let candidate = dir.join(format!("{program}{}", ext.to_ascii_lowercase()));
            is_executable(&candidate).then_some(candidate)
        })
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_program_in_path() {
        let dir = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "jcode.exe" } else { "jcode" };
        let file = dir.path().join(name);
        std::fs::write(&file, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let path = env::join_paths([Path::new("/nonexistent-dir"), dir.path()]).unwrap();
        let found = find_in_path("jcode", &path, Some(OsStr::new(".COM;.EXE"))).unwrap();
        assert_eq!(found.file_name().unwrap().to_ascii_lowercase(), OsStr::new(name));
        assert!(find_in_path("missing-program", &path, None).is_none());
    }

    #[test]
    fn recognizes_jcode_program() {
        assert!(is_jcode_program("jcode"));
        #[cfg(windows)]
        assert!(is_jcode_program(r"C:\Users\me\AppData\Local\jcode\bin\jcode.exe"));
        assert!(is_jcode_program("/usr/local/bin/jcode"));
        assert!(!is_jcode_program("pwsh.exe"));
        assert!(!is_jcode_program("jcode-plus.exe"));
    }

    #[test]
    fn child_env_contents() {
        let env = child_env(7);
        assert!(env.contains(&("TERM_PROGRAM".into(), "jcode+".into())));
        assert!(env.contains(&("JCODE_PLUS".into(), "1".into())));
        assert!(env.contains(&("KITTY_WINDOW_ID".into(), "7".into())));
    }

    #[test]
    fn portable_only_with_marker_or_existing_settings() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_portable_dir(dir.path()), "an installed copy keeps settings per user");
        std::fs::write(dir.path().join(PORTABLE_MARKER), b"").unwrap();
        assert!(is_portable_dir(dir.path()));
        let old = tempfile::tempdir().unwrap();
        std::fs::create_dir(old.path().join(".jcode-plus")).unwrap();
        assert!(is_portable_dir(old.path()), "existing portable folders keep working");
    }

    #[test]
    fn window_ids_increase() {
        let a = next_window_id();
        let b = next_window_id();
        assert!(b > a);
    }
}
