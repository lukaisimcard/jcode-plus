//! Auto-updater.
//!
//! A background thread asks GitHub for the latest jcode+ release (shortly after launch, then
//! every few hours), and when it is newer than this build downloads the asset that matches how
//! this copy was installed into `<local data>/updates`. The update is applied when jcode+
//! quits, or right away from the "Restart to update" pill: a detached helper script waits for
//! the process to exit, installs (silent Inno Setup run, portable zip/tarball extract, or a
//! macOS `.app` swap) and optionally starts jcode+ again, which restores the saved workspace.
//!
//! Only release builds know their version (`JCODE_PLUS_VERSION`, set by the packaging scripts);
//! development builds never update themselves.

use std::cmp::Ordering as CmpOrdering;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use std::{env, thread};

use log::{info, warn};
use sha2::{Digest, Sha256};
use winit::event_loop::EventLoopProxy;

use crate::event::{Event, EventType};

/// GitHub repository the releases come from.
pub const REPO: &str = "lukaisimcard/jcode-plus";
const FIRST_CHECK: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const PORTABLE_MARKER: &str = "portable.txt";

/// This build's release version, `None` for development builds.
pub fn current_version() -> Option<&'static str> {
    option_env!("JCODE_PLUS_VERSION")
        .map(|v| v.trim().trim_start_matches('v'))
        .filter(|v| parse_version(v).is_some_and(|(nums, _)| nums.iter().any(|n| *n > 0)))
}

/// Version shown in Settings.
pub fn version_label() -> String {
    current_version().map_or_else(|| "dev build".to_string(), str::to_string)
}

// ---------------------------------------------------------------------------------------------
// Versions and releases
// ---------------------------------------------------------------------------------------------

/// `1.2.3` / `v1.2.3-beta` -> numbers and whether it is a pre-release.
fn parse_version(v: &str) -> Option<(Vec<u64>, bool)> {
    let v = v.trim().trim_start_matches('v');
    let (core, pre) = match v.split_once(['-', '+']) {
        Some((core, _)) => (core, true),
        None => (v, false),
    };
    let nums = core.split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
    (!nums.is_empty()).then_some((nums, pre))
}

fn compare_versions(a: &str, b: &str) -> Option<CmpOrdering> {
    let (mut a, a_pre) = parse_version(a)?;
    let (mut b, b_pre) = parse_version(b)?;
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    // A pre-release sorts before its release (1.0.0-rc < 1.0.0).
    Some(a.cmp(&b).then(b_pre.cmp(&a_pre)))
}

/// Whether `latest` is newer than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    compare_versions(latest, current) == Some(CmpOrdering::Greater)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lowercase hex SHA-256 when GitHub reports a digest.
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub page: String,
    pub assets: Vec<Asset>,
}

/// Parse a GitHub `releases/latest` response.
fn parse_release(json: &str) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_string();
    parse_version(&version)?;
    let page = v["html_url"]
        .as_str()
        .map_or_else(|| format!("https://github.com/{REPO}/releases/latest"), str::to_string);
    let assets = v["assets"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    Some(Asset {
                        name: a["name"].as_str()?.to_string(),
                        url: a["browser_download_url"].as_str()?.to_string(),
                        size: a["size"].as_u64().unwrap_or(0),
                        sha256: a["digest"]
                            .as_str()
                            .and_then(|d| d.strip_prefix("sha256:"))
                            .map(str::to_ascii_lowercase),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Release { version, page, assets })
}

// ---------------------------------------------------------------------------------------------
// How this copy was installed
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Each platform builds only its own variants.
pub enum Install {
    /// Inno Setup install (Windows): rerun the new installer silently.
    WinInstaller { dir: PathBuf, all_users: bool },
    /// Portable zip (Windows): extract the new zip over the folder.
    WinPortable { dir: PathBuf },
    /// `.app` bundle (macOS): swap in the bundle from the new app zip.
    MacApp { bundle: PathBuf },
    /// Portable tarball (Linux): extract the new tarball over the folder.
    LinuxPortable { dir: PathBuf },
    /// Newer releases are announced, but the user installs them (reason shown in Settings).
    Manual(&'static str),
    /// Running from a source checkout.
    Dev,
}

impl Install {
    /// Release asset name suffix for this install.
    fn asset_suffix(&self) -> Option<String> {
        match self {
            Install::WinInstaller { .. } => Some("-setup-x64.exe".into()),
            Install::WinPortable { .. } => Some("-windows-x64-portable.zip".into()),
            Install::MacApp { .. } => Some("-macos-universal.zip".into()),
            Install::LinuxPortable { .. } => {
                let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
                Some(format!("-linux-{arch}.tar.gz"))
            },
            Install::Manual(_) | Install::Dev => None,
        }
    }

    fn manual_reason(&self) -> Option<&'static str> {
        match self {
            Install::Manual(reason) => Some(reason),
            _ => None,
        }
    }
}

fn is_source_checkout(exe_dir: &Path) -> bool {
    exe_dir
        .ancestors()
        .take(4)
        .any(|a| a.join("Cargo.toml").is_file() && a.join("alacritty").is_dir())
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn is_portable(dir: &Path) -> bool {
    dir.join(PORTABLE_MARKER).is_file() || dir.join(".jcode-plus").is_dir()
}

/// Whether files can be created in `dir`.
fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".jcode-plus-write-test-{}", std::process::id()));
    match fs::File::create(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        },
        Err(_) => false,
    }
}

/// Classify the install that `exe` belongs to.
pub fn detect_at(exe: &Path) -> Install {
    let Some(dir) = exe.parent() else { return Install::Manual("unknown install location") };
    if is_source_checkout(dir) {
        return Install::Dev;
    }
    detect_platform(exe, dir)
}

#[cfg(windows)]
fn detect_platform(_exe: &Path, dir: &Path) -> Install {
    if dir.join("unins000.exe").is_file() {
        let lower = dir.to_string_lossy().to_ascii_lowercase();
        let all_users = ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
            .iter()
            .filter_map(env::var_os)
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .any(|p| !p.is_empty() && lower.starts_with(&p));
        return Install::WinInstaller { dir: dir.to_path_buf(), all_users };
    }
    if is_portable(dir) {
        return if writable(dir) {
            Install::WinPortable { dir: dir.to_path_buf() }
        } else {
            Install::Manual("no write access to the jcode+ folder")
        };
    }
    Install::Manual("not installed by the jcode+ installer")
}

#[cfg(target_os = "macos")]
fn detect_platform(_exe: &Path, dir: &Path) -> Install {
    // jcode+.app/Contents/MacOS/jcode-plus
    let bundle = dir
        .parent()
        .filter(|c| c.file_name().is_some_and(|n| n == "Contents"))
        .and_then(Path::parent)
        .filter(|b| b.extension().is_some_and(|e| e == "app"));
    match bundle {
        Some(bundle) if bundle.parent().is_some_and(writable) => {
            Install::MacApp { bundle: bundle.to_path_buf() }
        },
        Some(_) => Install::Manual("no write access to the Applications folder"),
        None => Install::Manual("not running from jcode+.app"),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn detect_platform(exe: &Path, dir: &Path) -> Install {
    if is_portable(dir) {
        return if writable(dir) {
            Install::LinuxPortable { dir: dir.to_path_buf() }
        } else {
            Install::Manual("no write access to the jcode+ folder")
        };
    }
    if exe.starts_with("/usr") {
        Install::Manual("installed from the .deb: install the new .deb")
    } else {
        Install::Manual("not a portable jcode+ folder")
    }
}

fn detect() -> Install {
    match env::current_exe().and_then(|p| p.canonicalize().or(Ok(p))) {
        Ok(exe) => detect_at(&dunce(exe)),
        Err(_) => Install::Manual("unknown install location"),
    }
}

/// Strip the Windows `\\?\` prefix `canonicalize` adds (installers and scripts choke on it).
fn dunce(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p,
    }
}

// ---------------------------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Updates are not possible (reason).
    Off(&'static str),
    Idle,
    Checking,
    UpToDate,
    /// Newer release that the user has to install (reason).
    Available { version: String, reason: &'static str },
    Downloading { version: String },
    /// Downloaded, installs on quit / restart.
    Ready { version: String },
    Failed(String),
}

#[derive(Clone, Debug)]
struct Staged {
    version: String,
    path: PathBuf,
}

struct State {
    phase: Phase,
    install: Install,
    page: String,
    staged: Option<Staged>,
    /// "Restart to update" was clicked: relaunch after installing.
    restart: bool,
}

fn state() -> MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            Mutex::new(State {
                phase: Phase::Idle,
                install: Install::Dev,
                page: format!("https://github.com/{REPO}/releases/latest"),
                staged: None,
                restart: false,
            })
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

static AUTO: AtomicBool = AtomicBool::new(true);
static PROXY: OnceLock<EventLoopProxy<Event>> = OnceLock::new();
static WAKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn notify_ui() {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.send_event(Event::new(EventType::UpdateStatus, None));
    }
}

fn set_phase(phase: Phase) {
    {
        let mut st = state();
        if st.phase == phase {
            return;
        }
        st.phase = phase;
    }
    notify_ui();
}

pub fn phase() -> Phase {
    state().phase.clone()
}

/// Settings "Automatic Updates" toggle.
pub fn set_auto(on: bool) {
    AUTO.store(on, Ordering::Relaxed);
    if on {
        check_now();
    }
}

pub fn auto() -> bool {
    AUTO.load(Ordering::Relaxed)
}

/// Ask the background thread to check (and download) right away.
pub fn check_now() {
    let (lock, cvar) = &WAKE;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    cvar.notify_all();
}

/// Wait for `timeout` or a [`check_now`]; true when asked explicitly.
fn wait(timeout: Duration) -> bool {
    let (lock, cvar) = &WAKE;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let (mut guard, _) =
        cvar.wait_timeout_while(guard, timeout, |asked| !*asked).unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *guard)
}

/// Start the update thread (once, from the event processor).
pub fn start(proxy: EventLoopProxy<Event>, auto: bool) {
    AUTO.store(auto, Ordering::Relaxed);
    if PROXY.set(proxy).is_err() {
        return;
    }
    let install = detect();
    state().install = install.clone();
    let Some(current) = current_version() else {
        set_phase(Phase::Off("development build"));
        return;
    };
    if install == Install::Dev {
        set_phase(Phase::Off("running from a source checkout"));
        return;
    }
    info!("updater: jcode+ {current}, install {install:?}");
    let spawned = thread::Builder::new().name("jcode-plus-updater".into()).spawn(move || {
        let mut timeout = FIRST_CHECK;
        loop {
            let asked = wait(timeout);
            if asked || AUTO.load(Ordering::Relaxed) {
                check(current, &install, asked);
            }
            timeout = CHECK_EVERY;
        }
    });
    if let Err(err) = spawned {
        warn!("updater: could not start: {err}");
    }
}

fn updates_dir() -> PathBuf {
    crate::config::jcode::local_data_dir().join("updates")
}

fn failed_version(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("failed.txt")).ok().map(|s| s.trim().to_string())
}

/// One check: find the newest release, download its asset for this install.
fn check(current: &str, install: &Install, asked: bool) {
    if asked {
        set_phase(Phase::Checking);
    }
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let release = match http_get(&url, None).map(|body| parse_release(&body)) {
        Ok(Some(release)) => release,
        Ok(None) => {
            if asked {
                set_phase(Phase::Failed("no release found".into()));
            }
            return;
        },
        Err(err) => {
            warn!("updater: check failed: {err}");
            if asked {
                set_phase(Phase::Failed(format!("check failed: {err}")));
            }
            return;
        },
    };
    state().page = release.page.clone();
    let dir = updates_dir();
    if !is_newer(&release.version, current) {
        info!("updater: up to date ({current}, latest {})", release.version);
        clean_dir(&dir, None);
        state().staged = None;
        set_phase(Phase::UpToDate);
        return;
    }
    let version = release.version.clone();
    let asset = install.asset_suffix().and_then(|suffix| {
        release.assets.iter().find(|a| a.name.ends_with(&suffix) && a.name.contains(&version))
    });
    let Some(asset) = asset else {
        let reason = install.manual_reason().unwrap_or("no download for this platform");
        set_phase(Phase::Available { version, reason });
        return;
    };
    if !asked && failed_version(&dir).as_deref() == Some(version.as_str()) {
        set_phase(Phase::Failed(format!("installing {version} failed: see update.log")));
        return;
    }
    if asked {
        let _ = fs::remove_file(dir.join("failed.txt"));
    }

    let dest = dir.join(&asset.name);
    if verify(&dest, asset).is_err() {
        set_phase(Phase::Downloading { version: version.clone() });
        if let Err(err) = download(asset, &dest) {
            warn!("updater: download of {} failed: {err}", asset.name);
            set_phase(Phase::Failed(format!("download failed: {err}")));
            return;
        }
    }
    clean_dir(&dir, Some(&asset.name));
    info!("updater: {version} ready at {}", dest.display());
    state().staged = Some(Staged { version: version.clone(), path: dest });
    set_phase(Phase::Ready { version });
}

/// Remove old downloads from `dir`, keeping `keep`, logs and the failure marker.
fn clean_dir(dir: &Path, keep: Option<&str>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let kept = Some(name.as_str()) == keep
            || matches!(name.as_str(), "update.log" | "failed.txt")
            || name.starts_with("apply_update");
        if !kept && entry.path().is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn download(asset: &Asset, dest: &Path) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = dest.with_extension("part");
    let _ = fs::remove_file(&part);
    http_get(&asset.url, Some(&part)).map_err(io::Error::other)?;
    if let Err(err) = verify(&part, asset) {
        let _ = fs::remove_file(&part);
        return Err(err);
    }
    let _ = fs::remove_file(dest);
    fs::rename(&part, dest)
}

/// Check size and SHA-256 (when GitHub published a digest).
fn verify(path: &Path, asset: &Asset) -> io::Result<()> {
    let len = fs::metadata(path)?.len();
    if asset.size > 0 && len != asset.size {
        return Err(io::Error::other(format!("size {len}, expected {}", asset.size)));
    }
    if let Some(expected) = &asset.sha256 {
        let actual = sha256_file(path)?;
        if &actual != expected {
            return Err(io::Error::other("checksum mismatch"));
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

// ---------------------------------------------------------------------------------------------
// HTTP through the system curl (Windows 10 1803+, macOS and most Linux ship it), wget fallback.
// ---------------------------------------------------------------------------------------------

fn hidden(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(Stdio::null());
    cmd
}

/// GET `url`; the body is returned, or written to `out`.
fn http_get(url: &str, out: Option<&Path>) -> Result<String, String> {
    let agent = format!("jcode-plus-updater/{}", version_label());
    let mut curl = hidden(if cfg!(windows) { "curl.exe" } else { "curl" });
    curl.args(["-fsSL", "--retry", "2", "--connect-timeout", "20", "-A", &agent]);
    match out {
        Some(out) => {
            curl.arg("-o").arg(out);
        },
        None => {
            curl.args(["-H", "Accept: application/vnd.github+json"]);
        },
    }
    curl.arg(url);
    let output = match curl.output() {
        Ok(output) => output,
        Err(err) if err.kind() == io::ErrorKind::NotFound && cfg!(unix) => {
            let mut wget = hidden("wget");
            wget.args(["-q", "-U", &agent, "-O"]);
            match out {
                Some(out) => wget.arg(out),
                None => wget.arg("-"),
            };
            wget.arg(url).output().map_err(|_| "curl or wget is needed".to_string())?
        },
        Err(err) => return Err(err.to_string()),
    };
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if err.is_empty() { format!("exit {}", output.status) } else { err });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// ---------------------------------------------------------------------------------------------
// UI hooks
// ---------------------------------------------------------------------------------------------

/// Status bar pill: label and whether clicking it restarts into the update.
pub fn pill() -> Option<String> {
    match phase() {
        Phase::Ready { version } => Some(format!("\u{2191} Restart to update {version}")),
        Phase::Available { version, .. } => Some(format!("\u{2191} jcode+ {version} available")),
        _ => None,
    }
}

/// Settings "Check for Updates" value.
pub fn status_label() -> String {
    let current = version_label();
    match phase() {
        Phase::Off(reason) => format!("{current} ({reason})"),
        Phase::Idle => format!("{current}: click to check"),
        Phase::Checking => "Checking...".to_string(),
        Phase::UpToDate => format!("{current}: up to date"),
        Phase::Available { version, reason } => format!("{version} available ({reason})"),
        Phase::Downloading { version } => format!("Downloading {version}..."),
        Phase::Ready { version } => format!("{version} ready: click to restart"),
        Phase::Failed(err) => err,
    }
}

/// Status bar pill / Settings row click.
pub fn activate() {
    match phase() {
        Phase::Ready { .. } => {
            if let Some(proxy) = PROXY.get() {
                let _ = proxy.send_event(Event::new(EventType::ApplyUpdate, None));
            }
        },
        Phase::Available { .. } => open_url(&state().page.clone()),
        Phase::Off(_) | Phase::Checking | Phase::Downloading { .. } => {},
        Phase::Idle | Phase::UpToDate | Phase::Failed(_) => check_now(),
    }
}

/// "Restart to update": mark the relaunch; true when an update is ready to install.
pub fn request_restart() -> bool {
    let mut st = state();
    let ready = matches!(st.phase, Phase::Ready { .. }) && st.staged.is_some();
    st.restart = ready;
    ready
}

fn open_url(url: &str) {
    #[cfg(windows)]
    let result = hidden("explorer.exe").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(url).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = Command::new("xdg-open").arg(url).spawn();
    if let Err(err) = result {
        warn!("updater: could not open {url}: {err}");
    }
}

// ---------------------------------------------------------------------------------------------
// Applying
// ---------------------------------------------------------------------------------------------

/// Called after the event loop ends: hand a downloaded update to the helper script, which
/// installs it once this process has exited (and relaunches after "Restart to update").
pub fn finish() {
    let (staged, install, relaunch) = {
        let st = state();
        let Some(staged) = st.staged.clone() else { return };
        if !matches!(st.phase, Phase::Ready { .. }) || !(st.restart || auto()) {
            return;
        }
        (staged, st.install.clone(), st.restart)
    };
    match launch_helper(&staged, &install, relaunch) {
        Ok(()) => info!("updater: installing {} after exit", staged.version),
        Err(err) => warn!("updater: could not start the update helper: {err}"),
    }
}

#[cfg(windows)]
fn launch_helper(staged: &Staged, install: &Install, relaunch: bool) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    };

    let (kind, dir, scope) = match install {
        Install::WinInstaller { dir, all_users } => {
            ("installer", dir, if *all_users { "ALLUSERS" } else { "CURRENTUSER" })
        },
        Install::WinPortable { dir } => ("zip", dir, "CURRENTUSER"),
        _ => return Err(io::Error::other("nothing to install for this copy")),
    };
    let script = updates_dir().join("apply_update.ps1");
    fs::write(&script, include_str!("apply_update.ps1"))?;
    let exe = dunce(env::current_exe()?);
    let spawn = |flags: u32| {
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"])
            .args(["-WindowStyle", "Hidden", "-File"])
            .arg(&script)
            .arg("-ProcId")
            .arg(std::process::id().to_string())
            .args(["-Kind", kind, "-Asset"])
            .arg(&staged.path)
            .arg("-AppDir")
            .arg(dir)
            .arg("-Exe")
            .arg(&exe)
            .args(["-Version", &staged.version, "-Relaunch", if relaunch { "1" } else { "0" }])
            .args(["-Scope", scope])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    // Leave a kill-on-close job (some launchers use one) so the helper outlives jcode+.
    spawn(flags | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(flags)).map(|_| ())
}

#[cfg(not(windows))]
fn launch_helper(staged: &Staged, install: &Install, relaunch: bool) -> io::Result<()> {
    use std::os::unix::process::CommandExt;

    let (kind, target) = match install {
        Install::MacApp { bundle } => ("macos", bundle),
        Install::LinuxPortable { dir } => ("tarball", dir),
        _ => return Err(io::Error::other("nothing to install for this copy")),
    };
    let script = updates_dir().join("apply_update.sh");
    fs::write(&script, include_str!("apply_update.sh"))?;
    let exe = env::current_exe()?;
    let mut cmd = Command::new("/bin/sh");
    cmd.arg(&script)
        .arg(std::process::id().to_string())
        .arg(kind)
        .arg(&staged.path)
        .arg(target)
        .arg(&exe)
        .arg(&staged.version)
        .arg(if relaunch { "1" } else { "0" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Own session, so closing the terminal or app group does not take the helper along.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert!(is_newer("0.1.2", "0.1.1"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("0.1.10", "0.1.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(is_newer("0.1.1", "0.1.1-rc1"));
        assert!(!is_newer("0.1.1", "0.1.1"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("0.1.1-rc1", "0.1.1"));
        assert!(!is_newer("garbage", "0.1.1"));
        assert_eq!(compare_versions("1.0.0", "1"), Some(CmpOrdering::Equal));
    }

    #[test]
    fn parses_latest_release() {
        let json = r#"{
            "tag_name": "v0.1.2", "draft": false, "prerelease": false,
            "html_url": "https://github.com/lukaisimcard/jcode-plus/releases/tag/v0.1.2",
            "assets": [
                {"name": "jcode-plus-0.1.2-setup-x64.exe", "size": 10,
                 "browser_download_url": "https://example.com/setup.exe",
                 "digest": "sha256:ABCDEF"},
                {"name": "jcode-plus-0.1.2-linux-x64.tar.gz", "size": 20,
                 "browser_download_url": "https://example.com/linux.tar.gz"}
            ]
        }"#;
        let rel = parse_release(json).unwrap();
        assert_eq!(rel.version, "0.1.2");
        assert!(rel.page.ends_with("/v0.1.2"));
        assert_eq!(rel.assets.len(), 2);
        assert_eq!(rel.assets[0].sha256.as_deref(), Some("abcdef"));
        assert_eq!(rel.assets[1].sha256, None);
        assert!(parse_release(r#"{"tag_name": "v0.2.0", "prerelease": true}"#).is_none());
        assert!(parse_release("not json").is_none());
    }

    #[test]
    fn asset_suffixes_match_release_names() {
        let dir = PathBuf::from("x");
        let names = [
            (Install::WinInstaller { dir: dir.clone(), all_users: false }, "jcode-plus-0.1.1-setup-x64.exe"),
            (Install::WinPortable { dir: dir.clone() }, "jcode-plus-0.1.1-windows-x64-portable.zip"),
            (Install::MacApp { bundle: dir.clone() }, "jcode-plus-0.1.1-macos-universal.zip"),
        ];
        for (install, name) in names {
            assert!(name.ends_with(&install.asset_suffix().unwrap()), "{install:?}");
        }
        assert_eq!(Install::Manual("x").asset_suffix(), None);
        assert_eq!(Install::Dev.asset_suffix(), None);
    }

    #[test]
    fn detects_source_checkout_and_portable_folder() {
        let checkout = tempfile::tempdir().unwrap();
        fs::write(checkout.path().join("Cargo.toml"), "").unwrap();
        fs::create_dir_all(checkout.path().join("alacritty")).unwrap();
        let exe = checkout.path().join("target").join("release").join("jcode-plus.exe");
        assert_eq!(detect_at(&exe), Install::Dev);

        let portable = tempfile::tempdir().unwrap();
        fs::write(portable.path().join(PORTABLE_MARKER), "").unwrap();
        let exe = portable.path().join("jcode-plus.exe");
        let found = detect_at(&exe);
        #[cfg(windows)]
        assert_eq!(found, Install::WinPortable { dir: portable.path().to_path_buf() });
        #[cfg(target_os = "macos")]
        assert!(matches!(found, Install::Manual(_)));
        #[cfg(not(any(windows, target_os = "macos")))]
        assert_eq!(found, Install::LinuxPortable { dir: portable.path().to_path_buf() });

        #[cfg(windows)]
        {
            let installed = tempfile::tempdir().unwrap();
            fs::write(installed.path().join("unins000.exe"), "").unwrap();
            let exe = installed.path().join("jcode-plus.exe");
            assert!(matches!(detect_at(&exe), Install::WinInstaller { all_users: false, .. }));
        }
    }

    #[test]
    fn verifies_size_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        fs::write(&path, b"abc").unwrap();
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string();
        let asset = |size, sha256| Asset { name: "a".into(), url: String::new(), size, sha256 };
        assert!(verify(&path, &asset(3, Some(sha.clone()))).is_ok());
        assert!(verify(&path, &asset(3, None)).is_ok());
        assert!(verify(&path, &asset(4, Some(sha))).is_err());
        assert!(verify(&path, &asset(3, Some("00".into()))).is_err());
        assert!(verify(&dir.path().join("missing"), &asset(3, None)).is_err());
    }

    #[test]
    fn clean_keeps_staged_asset_and_logs() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["old.zip", "new.zip", "update.log", "failed.txt", "apply_update.ps1", "x.part"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        clean_dir(dir.path(), Some("new.zip"));
        let mut left: Vec<_> =
            fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["apply_update.ps1", "failed.txt", "new.zip", "update.log"]);
    }
}
