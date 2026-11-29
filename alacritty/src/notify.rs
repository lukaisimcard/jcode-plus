//! Native desktop notifications for terminal notification escapes (OSC 9 / OSC 99 / OSC 777).
//!
//! Notifications are dispatched on a background thread so the render loop never blocks.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use log::{debug, warn};

/// Maximum number of notifications being delivered concurrently.
const MAX_IN_FLIGHT: usize = 4;

/// Maximum length of the title and body, in characters.
const MAX_TITLE_LEN: usize = 128;
const MAX_BODY_LEN: usize = 1024;

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Notification urgency, matching OSC 99 `u=` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Low,
    Normal,
    Critical,
}

impl From<u8> for Urgency {
    fn from(value: u8) -> Self {
        match value {
            0 => Self::Low,
            2.. => Self::Critical,
            _ => Self::Normal,
        }
    }
}

/// Whether a notification should produce an OS toast.
///
/// Toasts are only shown when the window is unfocused, unless they are critical.
pub fn should_toast(urgency: Urgency, focused: bool) -> bool {
    !focused || urgency == Urgency::Critical
}

/// Whether the window urgency hint should be raised.
pub fn should_set_urgent(focused: bool) -> bool {
    !focused
}

/// Strip control characters and limit the length of notification text.
pub fn sanitize(text: &str, max_len: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    cleaned.trim().chars().take(max_len).collect()
}

/// Handle a terminal notification for a window: OS toast plus urgency hint when unfocused.
pub fn notify_window(
    window: &crate::display::window::Window,
    title: &str,
    body: &str,
    urgency: u8,
    focused: bool,
) -> bool {
    if should_set_urgent(focused) {
        window.set_urgent(true);
    }
    dispatch_notification(title, body, urgency, focused)
}

/// Show a native OS notification without blocking the caller.
///
/// Returns `true` if a notification was dispatched. The caller is responsible for setting the
/// window urgency hint (see [`should_set_urgent`]).
pub fn dispatch_notification(title: &str, body: &str, urgency: u8, focused: bool) -> bool {
    let urgency = Urgency::from(urgency);
    if !should_toast(urgency, focused) {
        return false;
    }

    let mut title = sanitize(title, MAX_TITLE_LEN);
    let body = sanitize(body, MAX_BODY_LEN);
    if title.is_empty() && body.is_empty() {
        return false;
    }
    if title.is_empty() {
        title = String::from("jcode+");
    }

    if IN_FLIGHT.fetch_add(1, Ordering::AcqRel) >= MAX_IN_FLIGHT {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        debug!("Dropping notification, too many in flight");
        return false;
    }

    let spawned = thread::Builder::new().name("notification".into()).spawn(move || {
        if let Err(err) = show(&title, &body, urgency) {
            warn!("Unable to show notification: {err}");
        }
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    });

    if spawned.is_err() {
        IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
        return false;
    }

    true
}

fn run(command: &mut Command) -> std::io::Result<()> {
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("notifier exited with {status}")))
    }
}

#[cfg(windows)]
fn show(title: &str, body: &str, _urgency: Urgency) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    // Values are passed through the environment to avoid any script injection.
    let script = r#"
$ErrorActionPreference = 'Stop'
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null
$xml = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$texts = $xml.GetElementsByTagName('text')
$texts.Item(0).AppendChild($xml.CreateTextNode($env:JCODE_PLUS_NOTIFY_TITLE)) | Out-Null
$texts.Item(1).AppendChild($xml.CreateTextNode($env:JCODE_PLUS_NOTIFY_BODY)) | Out-Null
$toast = [Windows.UI.Notifications.ToastNotification]::new($xml)
$appId = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($appId).Show($toast)
"#;

    run(Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
        .env("JCODE_PLUS_NOTIFY_TITLE", title)
        .env("JCODE_PLUS_NOTIFY_BODY", body)
        .creation_flags(CREATE_NO_WINDOW))
}

#[cfg(target_os = "macos")]
fn show(title: &str, body: &str, _urgency: Urgency) -> std::io::Result<()> {
    let script = "on run argv\ndisplay notification (item 2 of argv) with title (item 1 of argv)\n\
                  end run";
    run(Command::new("osascript").args(["-e", script, title, body]))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn show(title: &str, body: &str, urgency: Urgency) -> std::io::Result<()> {
    let urgency = match urgency {
        Urgency::Low => "low",
        Urgency::Normal => "normal",
        Urgency::Critical => "critical",
    };
    run(Command::new("notify-send").args(["-a", "jcode+", "-u", urgency, "--", title, body]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urgency_mapping() {
        assert_eq!(Urgency::from(0), Urgency::Low);
        assert_eq!(Urgency::from(1), Urgency::Normal);
        assert_eq!(Urgency::from(2), Urgency::Critical);
        assert_eq!(Urgency::from(9), Urgency::Critical);
    }

    #[test]
    fn toast_only_when_unfocused_or_critical() {
        assert!(should_toast(Urgency::Normal, false));
        assert!(!should_toast(Urgency::Normal, true));
        assert!(should_toast(Urgency::Critical, true));
        assert!(should_set_urgent(false));
        assert!(!should_set_urgent(true));
    }

    #[test]
    fn sanitize_strips_controls() {
        assert_eq!(sanitize("a\x1b[31mb\nc\x07", 100), "a[31mb c");
        assert_eq!(sanitize("  hello  ", 3), "hel");
    }

    #[test]
    fn focused_normal_is_not_dispatched() {
        assert!(!dispatch_notification("t", "b", 1, true));
        assert!(!dispatch_notification("", "", 2, false));
    }
}
