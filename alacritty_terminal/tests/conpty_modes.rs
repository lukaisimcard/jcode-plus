//! Real ConPTY probe: do the private modes a TUI sets (alt screen, mouse tracking, SGR mouse,
//! synchronized updates) actually reach the terminal through ConPTY?
//!
//! This is the root cause behind wheel scrolling falling through to scrollback/history inside
//! jcode on Windows (spec CON-002). Run with:
//! `cargo test -p alacritty_terminal --test conpty_modes -- --ignored --nocapture`

#![cfg(windows)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, Msg};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty::{self, Options, Shell};

#[derive(Clone)]
struct Void;
impl EventListener for Void {}

/// PowerShell `-EncodedCommand` payload (UTF-16LE base64), so no command line quoting is involved.
fn encode_ps(script: &str) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn run_probe(script: &str, until: impl Fn(&TermMode) -> bool) -> TermMode {
    let size = WindowSize { num_lines: 24, num_cols: 80, cell_width: 8, cell_height: 16 };
    let term = Arc::new(FairMutex::new(Term::new(Config::default(), &TermSize::new(80, 24), Void)));
    let options = Options {
        shell: Some(Shell::new(
            "powershell.exe".into(),
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-EncodedCommand".into(),
                encode_ps(script),
            ],
        )),
        drain_on_exit: true,
        ..Options::default()
    };
    let pty = tty::new(&options, size, 0).expect("spawn ConPTY");
    let event_loop = EventLoop::new(term.clone(), Void, pty, true, false).expect("event loop");
    let sender = event_loop.channel();
    let handle = event_loop.spawn();

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut mode = *term.lock().mode();
    while Instant::now() < deadline {
        mode = *term.lock().mode();
        if until(&mode) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = sender.send(Msg::Shutdown);
    let _ = handle.join();
    mode
}

#[test]
#[ignore = "spawns a real ConPTY + powershell"]
fn conpty_forwards_alt_screen_mouse_modes() {
    // Same order jcode/crossterm use: alt screen, then the VT mouse tracking set.
    let script = "$e=[char]27; [Console]::Out.Write(\"$e[?1049h$e[?1000h$e[?1002h$e[?1003h$e[?1006h\"); \
                  [Console]::Out.Flush(); Start-Sleep -Seconds 3";
    let want = TermMode::ALT_SCREEN | TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
    let mode = run_probe(script, |m| m.contains(want));
    eprintln!("mode after probe: {mode:?}");
    assert!(mode.contains(TermMode::ALT_SCREEN), "alt screen not forwarded: {mode:?}");
    assert!(
        mode.intersects(TermMode::MOUSE_MODE),
        "ConPTY dropped mouse tracking inside the alt screen: {mode:?}"
    );
    assert!(mode.contains(TermMode::SGR_MOUSE), "SGR mouse not forwarded: {mode:?}");
}
