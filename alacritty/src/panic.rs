use std::cell::Cell;
use std::io::Write;
use std::{io, panic, ptr};

use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TASKMODAL, MessageBoxW,
};

use alacritty_terminal::tty::windows::win32_string;

thread_local! {
    /// Depth of [`recoverable`] sections on this thread: panics there are logged, not fatal.
    static RECOVERABLE: Cell<u32> = const { Cell::new(0) };
}

/// Persistent crash log: `%LOCALAPPDATA%\jcode-plus\crash.log` (falls back to `%TEMP%`).
pub fn crash_log_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("jcode-plus").join("crash.log")
}

fn open_crash_log() -> Option<std::fs::File> {
    let path = crash_log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Keep the log bounded: start over once it grows past 1 MiB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Append a one-line event (no backtrace) to the crash log, e.g. a GPU reset being recovered.
pub fn note(msg: &str) {
    if let Some(mut file) = open_crash_log() {
        let _ = writeln!(file, "--- unix={} pid={} {msg}", unix_secs(), std::process::id());
    }
}

fn append_crash_log(msg: &str, recovered: bool) {
    if let Some(mut file) = open_crash_log() {
        let secs = unix_secs();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let kind = if recovered { "recovered" } else { "fatal" };
        let _ = writeln!(
            file,
            "=== unix={secs} pid={} v{} {kind}\n{msg}\n{backtrace}\n",
            std::process::id(),
            env!("CARGO_PKG_VERSION"),
        );
    }
}

/// Run `f`, turning a panic into `None` (logged to the crash log, no error dialog).
///
/// Only for code that does not leave shared state half-updated on unwind, like building a
/// frame's UI overlay from workspace state.
pub fn recoverable<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    RECOVERABLE.with(|d| d.set(d.get() + 1));
    let result = panic::catch_unwind(panic::AssertUnwindSafe(f));
    RECOVERABLE.with(|d| d.set(d.get().saturating_sub(1)));
    match result {
        Ok(value) => Some(value),
        Err(_) => {
            log::error!("Recovered from a panic in {what}; see {}", crash_log_path().display());
            None
        },
    }
}

// Install a panic handler that renders the panic in a classical Windows error
// dialog box as well as writes the panic to STDERR and the crash log.
pub fn attach_handler() {
    panic::set_hook(Box::new(|panic_info| {
        let _ = writeln!(io::stderr(), "{}", panic_info);
        let recovered = RECOVERABLE.with(|d| d.get() > 0);
        append_crash_log(&panic_info.to_string(), recovered);
        if recovered {
            return;
        }
        let msg = format!(
            "{}\n\nDetails: {}\n\nPress Ctrl-C to Copy",
            panic_info,
            crash_log_path().display()
        );
        unsafe {
            MessageBoxW(
                ptr::null_mut(),
                win32_string(&msg).as_ptr(),
                win32_string("jcode+: Runtime Error").as_ptr(),
                MB_ICONERROR | MB_OK | MB_SETFOREGROUND | MB_TASKMODAL,
            );
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recoverable_turns_panic_into_none_and_resets_depth() {
        assert_eq!(recoverable("ok", || 3), Some(3));
        let out: Option<()> = recoverable("boom", || panic!("overlay bug"));
        assert!(out.is_none());
        assert_eq!(RECOVERABLE.with(|d| d.get()), 0);
    }
}
