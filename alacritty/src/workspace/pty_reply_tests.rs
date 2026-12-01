//! Real ConPTY regression for "stray `[43;17R` in jcode's prompt": a terminal reply (cursor
//! position report) must go back to the pane that asked, straight from its PTY thread. It used
//! to be routed through the UI thread to whichever pane was *active*, which then received
//! another pane's `ESC[43;17R` as typed text.
//!
//! Run with: `cargo test -p alacritty --bin jcode-plus pty_reply -- --ignored`

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use winit::event_loop::EventLoop;
use winit::platform::windows::EventLoopBuilderExtWindows;
use winit::window::WindowId;

use crate::config::UiConfig;
use crate::config::ui_config::Program;
use crate::display::SizeInfo;
use crate::event::Event;
use crate::workspace::Pane;

/// PowerShell that optionally asks for the cursor position, then logs every key it reads for
/// `secs` seconds as `char-code` list into `log`.
fn script(dir: &Path, name: &str, ask_cpr: bool, secs: u32) -> (PathBuf, PathBuf) {
    let log = dir.join(format!("{name}.log"));
    let ps1 = dir.join(format!("{name}.ps1"));
    let ask = if ask_cpr {
        "Start-Sleep -Milliseconds 1500; [Console]::Out.Write([char]27 + '[6n'); [Console]::Out.Flush();"
    } else {
        ""
    };
    let body = format!(
        "{ask} $t=[DateTime]::Now.AddSeconds({secs}); $s=''; \
         while([DateTime]::Now -lt $t){{ while([Console]::KeyAvailable){{ \
         $k=[Console]::ReadKey($true); $s+=('{{0}}/{{1}} ' -f [int]$k.Key,[int]$k.KeyChar) }}; Start-Sleep -Milliseconds 20 }}; \
         [IO.File]::WriteAllText('{}', $s)",
        log.display()
    );
    std::fs::write(&ps1, body).unwrap();
    (ps1, log)
}

fn spawn(ps1: &Path, proxy: &winit::event_loop::EventLoopProxy<Event>) -> Pane {
    let mut config = UiConfig::default();
    config.terminal.shell = Some(Program::WithArgs {
        program: "powershell.exe".into(),
        args: vec![
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            ps1.display().to_string(),
        ],
    });
    let size = SizeInfo::new(800., 400., 8., 16., 0., 0., false);
    Pane::spawn_terminal(&Rc::new(config), size, WindowId::dummy(), proxy.clone(), None)
        .expect("spawn pane")
}

fn chars(log: &Path) -> String {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|k| k.split('/').nth(1)?.parse::<u32>().ok().and_then(char::from_u32))
        .collect()
}

#[test]
#[ignore = "spawns real ConPTY + powershell panes"]
fn pty_reply_goes_to_the_asking_pane_without_the_ui_thread() {
    let event_loop = EventLoop::<Event>::with_user_event().with_any_thread(true).build().unwrap();
    let proxy = event_loop.create_proxy();
    let dir = std::env::temp_dir().join(format!("jcp_pty_reply_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    // `active` is created first, as the window's focused pane would be; `asker` queries.
    let (active_ps1, active_log) = script(&dir, "active", false, 5);
    let (asker_ps1, asker_log) = script(&dir, "asker", true, 3);
    let active = spawn(&active_ps1, &proxy);
    let asker = spawn(&asker_ps1, &proxy);

    // The winit loop is never pumped: replies must not depend on the UI thread.
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline && !(active_log.exists() && asker_log.exists()) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let (got, leaked) = (chars(&asker_log), chars(&active_log));
    drop((active, asker));
    eprintln!("asker read {got:?} ({:?}), active read {leaked:?}", std::fs::read_to_string(&asker_log));
    // Without VT input, conhost decodes a CPR (`CSI r;c R`) as an F3 key (Key 114).
    let raw = std::fs::read_to_string(&asker_log).unwrap_or_default();
    assert!(raw.contains("114/") || got.contains('R'), "asking pane got no CPR: {raw:?}");
    assert!(leaked.is_empty(), "reply leaked into another pane: {leaked:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
