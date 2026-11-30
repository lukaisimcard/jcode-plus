//! Voice prompting: speak into the focused jcode pane (Ctrl+Alt+D or the status bar mic).
//!
//! Spawns `dictate.ps1` (embedded, written to the jcode+ data dir) which uses Windows
//! dictation when online speech recognition is enabled, else the offline System.Speech
//! recognizer. Each finished phrase is pasted into the target pane's prompt as it arrives,
//! without Enter, so the prompt can be reviewed or edited before sending. The live
//! hypothesis and engine state show in a pill above the status bar.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use alacritty_terminal::event::Event as TerminalEvent;
use alacritty_terminal::event_loop::Msg;

use crate::display::{OverlayRect, OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::event::{EventProxy, EventType};
use crate::workspace::chrome::{mix, rounded_rect, text_px};
use crate::workspace::ext_views::paste_bytes;
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::status_bar::StatusBarLayout;
use crate::workspace::theme::StudioPalette;
use crate::workspace::{PaneKind, Workspace};

const SCRIPT: &str = include_str!("dictate.ps1");
/// After "stop", give the engine this long to flush the last phrase.
const STOP_GRACE: Duration = Duration::from_secs(4);
const NOTICE_FOR: Duration = Duration::from_secs(6);

/// One stdout line of the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Ready(String),
    Part(String),
    Final(String),
    Note(String),
    Err(String),
    Done,
}

pub fn parse_line(line: &str) -> Option<Line> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
    let rest = rest.trim().to_string();
    Some(match tag {
        "READY" => Line::Ready(rest),
        "PART" => Line::Part(rest),
        "FINAL" if !rest.is_empty() => Line::Final(rest),
        "NOTE" => Line::Note(rest),
        "ERR" => Line::Err(rest),
        "DONE" => Line::Done,
        _ => return None,
    })
}

/// Text to paste for a finished phrase: a separating space after earlier phrases.
pub fn phrase_text(phrase: &str, first: bool) -> String {
    let p = phrase.trim();
    if first { p.to_string() } else { format!(" {p}") }
}

#[derive(Debug, Default)]
struct Shared {
    engine: Option<String>,
    partial: String,
    finals: Vec<String>,
    note: Option<String>,
    error: Option<String>,
    exited: bool,
}

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    shared: Arc<Mutex<Shared>>,
    target: PaneId,
    pasted_any: bool,
    stop_at: Option<Instant>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
pub struct Dictation {
    session: Option<Session>,
    /// Message shown in the pill after a session ends (errors, "no speech heard").
    notice: Option<(String, Instant)>,
}

impl Dictation {
    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn script_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("jcode-plus").join("dictate.ps1")
}

fn ensure_script() -> std::io::Result<PathBuf> {
    let path = script_path();
    if std::fs::read_to_string(&path).ok().as_deref() != Some(SCRIPT) {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, SCRIPT)?;
    }
    Ok(path)
}

fn spawn_helper(wake: EventProxy) -> Result<(Child, Arc<Mutex<Shared>>), String> {
    let path = ensure_script().map_err(|e| format!("could not write dictation helper: {e}"))?;
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not start PowerShell: {e}"))?;
    let stdout = child.stdout.take().ok_or("no stdout from dictation helper")?;
    let shared = Arc::new(Mutex::new(Shared::default()));
    let sh = shared.clone();
    let spawned = std::thread::Builder::new().name("jcode-plus-dictate".into()).spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Some(parsed) = parse_line(&line) else { continue };
            {
                let mut s = lock(&sh);
                match parsed {
                    Line::Ready(engine) => s.engine = Some(engine),
                    Line::Part(p) => s.partial = p,
                    Line::Final(f) => {
                        s.partial.clear();
                        s.finals.push(f);
                    },
                    Line::Note(n) => s.note = Some(n),
                    Line::Err(e) => s.error = Some(e),
                    Line::Done => {},
                }
            }
            wake.send_event(EventType::Terminal(TerminalEvent::Wakeup));
        }
        lock(&sh).exited = true;
        wake.send_event(EventType::Terminal(TerminalEvent::Wakeup));
    });
    if spawned.is_err() {
        let _ = child.kill();
        return Err("could not start the dictation reader thread".into());
    }
    Ok((child, shared))
}

impl Workspace {
    /// Start dictating into the focused terminal pane, or stop the running session.
    /// Returns a short status for a toast.
    pub fn toggle_dictation(&mut self) -> String {
        if let Some(session) = self.dictation.session.as_mut() {
            if session.stop_at.is_none() {
                session.stop_at = Some(Instant::now());
                if let Some(stdin) = session.stdin.as_mut() {
                    let _ = stdin.write_all(b"stop\n");
                    let _ = stdin.flush();
                }
                session.stdin = None;
            } else {
                self.dictation.session = None;
            }
            return "Dictation stopped".into();
        }
        let target = self.active_pane_id();
        let Some(PaneKind::Terminal(tp)) = self.panes.get(&target).map(|p| &p.kind) else {
            return "Focus a jcode pane to dictate".into();
        };
        match spawn_helper(tp.event_proxy.clone()) {
            Ok((mut child, shared)) => {
                let stdin = child.stdin.take();
                self.dictation.notice = None;
                self.dictation.session =
                    Some(Session { child, stdin, shared, target, pasted_any: false, stop_at: None });
                "Listening. Speak your prompt, press Ctrl+Alt+D to stop".into()
            },
            Err(e) => {
                self.dictation.notice = Some((format!("Dictation failed: {e}"), Instant::now()));
                format!("Dictation failed: {e}")
            },
        }
    }

    /// Paste finished phrases into the target pane and retire ended sessions.
    pub fn dictation_poll(&mut self) {
        let Some(session) = self.dictation.session.as_mut() else { return };
        let (finals, exited, error) = {
            let mut s = lock(&session.shared);
            (std::mem::take(&mut s.finals), s.exited, s.error.take())
        };
        let target = self.panes.get(&session.target).map(|p| &p.kind);
        let Some(PaneKind::Terminal(tp)) = target else {
            self.dictation.session = None;
            self.dictation.notice = Some(("Dictation stopped: the pane was closed".into(), Instant::now()));
            return;
        };
        if !finals.is_empty() {
            let mode = tp.terminal.try_lock_unfair().map(|t| *t.mode());
            let mode = mode.unwrap_or_else(|| *tp.terminal.lock().mode());
            for phrase in finals {
                let text = phrase_text(&phrase, !session.pasted_any);
                session.pasted_any = true;
                let _ = tp.notifier.0.send(Msg::Input(paste_bytes(&text, mode).into()));
            }
        }
        let timed_out = session.stop_at.is_some_and(|t| t.elapsed() > STOP_GRACE);
        if exited || timed_out || error.is_some() {
            let heard = session.pasted_any;
            let stopped_by_user = session.stop_at.is_some();
            self.dictation.session = None;
            let msg = match error {
                Some(e) => Some(format!("Dictation failed: {e}")),
                None if !stopped_by_user => Some("Dictation ended unexpectedly".into()),
                None if !heard => Some("No speech recognized".into()),
                None => None,
            };
            self.dictation.notice = msg.map(|m| (m, Instant::now()));
        }
    }

    /// Floating pill above the status bar while dictating (or briefly after a failure).
    pub(super) fn build_dictation_pill(
        &mut self,
        window_size: &SizeInfo,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        if self.dictation.notice.as_ref().is_some_and(|(_, at)| at.elapsed() > NOTICE_FOR) {
            self.dictation.notice = None;
        }
        let (label, live) = match self.dictation.session.as_ref() {
            Some(session) => {
                let s = lock(&session.shared);
                let state = match (session.stop_at, s.engine.as_deref()) {
                    (Some(_), _) => "Finishing".to_string(),
                    (None, None) => "Starting microphone".to_string(),
                    (None, Some("windows")) => "Listening".to_string(),
                    (None, Some(_)) => "Listening (offline)".to_string(),
                };
                let mut text = format!("\u{25cf} {state}");
                if !s.partial.is_empty() {
                    text.push_str(": ");
                    text.push_str(&tail_chars(&s.partial, 60));
                } else if let Some(note) = s.note.as_ref().filter(|_| !session.pasted_any) {
                    text.push_str(". ");
                    text.push_str(note);
                }
                text.push_str("   Ctrl+Alt+D stops");
                (text, true)
            },
            None => match self.dictation.notice.as_ref() {
                Some((msg, _)) => (msg.clone(), false),
                None => return,
            },
        };
        let (cw, ch) = self.ui_metrics(window_size);
        let (win_w, win_h) = (window_size.width(), window_size.height());
        let max_chars = ((win_w - 40.0) / cw.max(1.0)).max(10.0) as usize;
        let label = tail_chars(&label, max_chars);
        let status_h = if self.profile.show_status_bar { StatusBarLayout::height_for_cell(ch) } else { 0.0 };
        let w = (text_px(label.chars().count(), cw) + 20.0).round();
        let h = (ch + 10.0).round();
        let x = ((win_w - w) * 0.5).max(4.0).round();
        let y = (win_h - status_h - h - 10.0).round();
        let bg = mix(pal.pill_bg, pal.window_bg, 0.15);
        let edge = if live { pal.danger } else { pal.warning };
        rounded_rect(&mut overlay.rects, PaneRect::new(x - 1.0, y - 1.0, w + 2.0, h + 2.0), edge);
        rounded_rect(&mut overlay.rects, PaneRect::new(x, y, w, h), bg);
        overlay.rects.push(OverlayRect { x, y: y + h - 2.0, width: w, height: 2.0, color: edge, alpha: 0.6 });
        let fg = if live { pal.text_primary } else { pal.warning };
        overlay.text.push(OverlayTextLine { x: x + 10.0, y: y + 5.0, text: label, fg, bg });
    }
}

/// Last `max` chars of `s` (with a leading ellipsis when clipped).
fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let skip = n - max.saturating_sub(1);
    format!("\u{2026}{}", s.chars().skip(skip).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_protocol_lines() {
        assert_eq!(parse_line("READY windows\r\n"), Some(Line::Ready("windows".into())));
        assert_eq!(parse_line("PART add a test"), Some(Line::Part("add a test".into())));
        assert_eq!(parse_line("FINAL Add a test."), Some(Line::Final("Add a test.".into())));
        assert_eq!(parse_line("FINAL "), None);
        assert_eq!(parse_line("DONE "), Some(Line::Done));
        assert_eq!(parse_line("ERR no mic"), Some(Line::Err("no mic".into())));
        assert_eq!(parse_line("garbage"), None);
    }

    #[test]
    fn phrases_are_space_joined() {
        assert_eq!(phrase_text(" Fix the parser ", true), "Fix the parser");
        assert_eq!(phrase_text("and add tests", false), " and add tests");
    }

    #[test]
    fn tail_clips_from_the_front() {
        assert_eq!(tail_chars("hello", 10), "hello");
        assert_eq!(tail_chars("abcdefghij", 5), "\u{2026}ghij");
    }

    #[test]
    fn script_protocol_tags_match_parser() {
        for tag in ["'READY'", "'PART'", "'FINAL'", "'NOTE'", "'ERR'", "'DONE'"] {
            assert!(SCRIPT.contains(tag), "{tag} missing from dictate.ps1");
        }
    }

    /// End to end through the real helper: synthesize speech to a WAV, feed it to the
    /// offline engine, and check a FINAL phrase comes back. `cargo test -- --ignored`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn helper_transcribes_a_wav() {
        let dir = std::env::temp_dir().join("jcode-plus-dictate-test");
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("speech.wav");
        let synth = format!(
            "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
             $s.SetOutputToWaveFile('{}'); $s.Speak('Please add unit tests for the parser'); $s.Dispose()",
            wav.display()
        );
        let ok = Command::new("powershell.exe").args(["-NoProfile", "-Command", &synth]).status().unwrap();
        assert!(ok.success());
        let script = ensure_script().unwrap();
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .env("JCODE_PLUS_DICTATE_WAV", &wav)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<Line> = stdout.lines().filter_map(parse_line).collect();
        assert_eq!(lines.first(), Some(&Line::Ready("offline".into())), "{stdout}");
        assert!(lines.iter().any(|l| matches!(l, Line::Final(t) if !t.is_empty())), "{stdout}");
        assert_eq!(lines.last(), Some(&Line::Done), "{stdout}");
    }
}
