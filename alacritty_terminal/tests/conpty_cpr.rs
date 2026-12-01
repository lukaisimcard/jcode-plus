//! Real ConPTY probe for the "stray `[40;5R` in jcode's prompt" bug: who asks the terminal for
//! a cursor position report (`ESC[6n`), and does the reply reach the child as typed text?
//! Run with: `cargo test -p alacritty_terminal --test conpty_cpr -- --ignored --nocapture`

#![cfg(windows)]

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty::{self, Options, Shell};

#[derive(Clone, Default)]
struct Recorder {
    replies: Arc<Mutex<Vec<String>>>,
    sender: Arc<Mutex<Option<EventLoopSender>>>,
    delay: Duration,
    started: Arc<Mutex<Option<Instant>>>,
}

impl EventListener for Recorder {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event {
            let at = self.started.lock().unwrap().map_or(0, |s| s.elapsed().as_millis());
            self.replies.lock().unwrap().push(format!("{at}ms {text:?}"));
            if let Some(sender) = self.sender.lock().unwrap().clone() {
                let delay = self.delay;
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    let _ = sender.send(Msg::Input(Cow::Owned(text.into_bytes())));
                });
            }
        }
    }
}

fn encode_ps(script: &str) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Runs `script` in powershell under ConPTY, answering terminal queries like jcode+ does, and
/// returns (replies jcode+ sent, chars the child read as keyboard input).
fn run(script: &str, resizes: &[u64], delay_ms: u64) -> (Vec<String>, String) {
    run_with(script, resizes, delay_ms, Vec::new())
}

/// Like [`run`], also writing raw `inject` bytes to the PTY at the given millisecond offsets.
fn run_with(
    script: &str,
    resizes: &[u64],
    delay_ms: u64,
    mut inject: Vec<(u64, Vec<u8>)>,
) -> (Vec<String>, String) {
    let log = std::env::temp_dir().join(format!("conpty_cpr_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let reader = format!(
        "{script}; $t=[DateTime]::Now.AddSeconds(4); $s=''; \
         while([DateTime]::Now -lt $t){{ while([Console]::KeyAvailable){{ \
         $k=[Console]::ReadKey($true); $s+=('{{0}}/{{1}}/{{2}} ' -f [int]$k.Key,[int]$k.KeyChar,[int]$k.Modifiers) }}; Start-Sleep -Milliseconds 20 }}; \
         [IO.File]::WriteAllText('{}', $s)",
        log.display()
    );
    let size = WindowSize { num_lines: 24, num_cols: 80, cell_width: 8, cell_height: 16 };
    let recorder = Recorder { delay: Duration::from_millis(delay_ms), ..Recorder::default() };
    *recorder.started.lock().unwrap() = Some(Instant::now());
    let term = Arc::new(FairMutex::new(Term::new(
        Config { win32_input: std::env::var("CPR_WIN32").is_ok(), ..Config::default() },
        &TermSize::new(80, 24),
        recorder.clone(),
    )));
    let options = Options {
        shell: Some(Shell::new(
            "powershell.exe".into(),
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-EncodedCommand".into(),
                encode_ps(&reader),
            ],
        )),
        drain_on_exit: true,
        ..Options::default()
    };
    let pty = tty::new(&options, size, 0).expect("spawn ConPTY");
    let event_loop = EventLoop::new(term, recorder.clone(), pty, true, false).expect("event loop");
    let sender = event_loop.channel();
    *recorder.sender.lock().unwrap() = Some(sender.clone());
    let handle = event_loop.spawn();

    let deadline = Instant::now() + Duration::from_secs(12);
    let mut pending = resizes.to_vec();
    let started = Instant::now();
    while Instant::now() < deadline && !log.exists() {
        if pending.first().is_some_and(|&ms| started.elapsed() > Duration::from_millis(ms)) {
            let n = pending.remove(0);
            let ws = if n == 2000 {
                WindowSize { num_lines: 40, num_cols: 100, ..size }
            } else {
                WindowSize { num_lines: 30 + (n % 7) as u16, num_cols: 90 + (n % 7) as u16, ..size }
            };
            let _ = sender.send(Msg::Resize(ws));
        }
        while inject.first().is_some_and(|(ms, _)| started.elapsed() > Duration::from_millis(*ms)) {
            let (_, bytes) = inject.remove(0);
            let _ = sender.send(Msg::Input(Cow::Owned(bytes)));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    let _ = sender.send(Msg::Shutdown);
    let _ = handle.join();
    let typed = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    let replies = recorder.replies.lock().unwrap().clone();
    (replies, typed)
}

#[test]
#[ignore = "spawns a real ConPTY + powershell"]
fn conpty_cpr_probe() {
    let alt = "$e=[char]27; [Console]::Out.Write(\"$e[?1049h$e[?1000h$e[?1002h$e[?1003h$e[?1006h\"); \
               [Console]::Out.Flush()";
    let filter = std::env::var("CPR_PROBE").unwrap_or_default();
    let none: &[u64] = &[];
    for (name, script, resizes, delay) in [
        ("alt", alt, none, 0),
        ("resize", "$null=1", &[1500u64][..], 0),
        ("alt+resize", alt, &[1500][..], 0),
        ("alt+2resize", alt, &[1500, 1520][..], 0),
        ("alt+resize late200", alt, &[1500][..], 200),
        ("alt+resize late1500", alt, &[1500][..], 1500),
        ("alt+5resize", alt, &[1000, 1500, 2000, 2500, 3000][..], 0),
        ("alt+5resize late1500", alt, &[1000, 1500, 2000, 2500, 3000][..], 1500),
        ("orig alt+resize2000", alt, &[2000u64][..], 0),
        ("orig resize2000", "$null=1", &[2000u64][..], 0),
        ("child DSR", "[Console]::Out.Write([char]27+'[6n'); [Console]::Out.Flush()", none, 0),
        (
            "child DSR moved",
            "[Console]::Out.Write([char]27+'[20;5H'+[char]27+'[6n'); [Console]::Out.Flush()",
            none,
            0,
        ),
    ] {
        if !name.contains(filter.as_str()) {
            continue;
        }
        let (replies, typed) = run(script, resizes, delay);
        eprintln!("{name}: replies={replies:?} typed={typed:?}");
    }
}

/// Does a CPR reply survive ConPTY's input parser when it is split or buried in a mouse flood?
#[test]
#[ignore = "spawns a real ConPTY + powershell"]
fn conpty_cpr_split_probe() {
    let alt = "$e=[char]27; [Console]::Out.Write(\"$e[?1049h$e[?1000h$e[?1002h$e[?1003h$e[?1006h\"); \
               [Console]::Out.Flush()";
    let cpr = b"\x1b[40;5R".to_vec();
    let hover: Vec<u8> =
        (0..3000).flat_map(|i| format!("\x1b[<35;{};10M", i % 80 + 1).into_bytes()).collect();
    let mut flood = hover.clone();
    flood.extend_from_slice(&cpr);
    let filter = std::env::var("CPR_PROBE").unwrap_or_default();
    for (name, inject) in [
        ("whole", vec![(1000, cpr.clone())]),
        ("split", vec![(1000, b"\x1b".to_vec()), (1100, b"[40;5R".to_vec())]),
        ("flood+cpr", vec![(1000, flood.clone())]),
        ("flood,cpr", vec![(1000, hover.clone()), (1000, cpr.clone()), (1000, hover.clone())]),
        ("small", {
            // What mouse_moved really does: one PTY write per report.
            let mut v: Vec<(u64, Vec<u8>)> = (0..3000)
                .map(|i| (1000, format!("\x1b[<35;{};10M", i % 80 + 1).into_bytes()))
                .collect();
            v.insert(1500, (1000, cpr.clone()));
            v
        }),
        ("size", vec![]),
    ] {
        if name == "size" && filter == "size" {
            for k in [20usize, 40, 80, 170, 340, 680] {
                let mut one: Vec<u8> = (0..k)
                    .flat_map(|i| format!("\x1b[<35;{};10M", i % 80 + 1).into_bytes())
                    .collect();
                one.extend_from_slice(&cpr);
                let bytes = one.len();
                let inject = (0..5).map(|r| (1000 + r * 300, one.clone())).collect();
                let (_, typed) = run_with(alt, &[], 0, inject);
                let leaked =
                    typed.split_whitespace().filter(|k| k.split('/').nth(1) == Some("91")).count();
                eprintln!("size {bytes}B x5 writes: leaked '[' = {leaked}");
            }
            continue;
        }
        if !name.contains(filter.as_str()) {
            continue;
        }
        let (replies, typed) = run_with(alt, &[], 0, inject);
        let typed: String = typed
            .split_whitespace()
            .filter_map(|k| k.split('/').nth(1)?.parse::<u32>().ok())
            .filter_map(char::from_u32)
            .collect();
        eprintln!("{name}: replies={replies:?} typed chars={typed:?}");
    }
}
