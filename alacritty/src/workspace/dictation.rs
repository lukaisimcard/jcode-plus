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

use serde::{Deserialize, Serialize};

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
/// After "stop", give the engine this long (plus the pause length) to flush the last phrase.
const STOP_GRACE: Duration = Duration::from_secs(4);
/// Whisper transcribes after stop (and may still be downloading on first use); it reports
/// progress, so the session only times out after this long without any helper output.
const WHISPER_IDLE_GRACE: Duration = Duration::from_secs(30);
const NOTICE_FOR: Duration = Duration::from_secs(8);
/// Peak input level (percent) below which the microphone is treated as silent.
const SILENT_PEAK: u8 = 6;

/// Speech engine choice (Settings > Voice Engine).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceEngine {
    /// Local Whisper (whisper.cpp small.en), downloaded on first use. Most accurate.
    /// Older profiles saved `auto`, which now means Whisper too.
    #[default]
    #[serde(alias = "auto")]
    Whisper,
    /// Windows online dictation only (fails instead of falling back).
    Windows,
    /// Offline System.Speech recognizer.
    Offline,
}

impl VoiceEngine {
    pub fn label(self) -> &'static str {
        match self {
            Self::Whisper => "Whisper (local)",
            Self::Windows => "Windows online",
            Self::Offline => "Windows offline",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Whisper => Self::Windows,
            Self::Windows => Self::Offline,
            Self::Offline => Self::Whisper,
        }
    }

    fn env(self) -> &'static str {
        match self {
            Self::Whisper => "whisper",
            Self::Windows => "windows",
            Self::Offline => "sapi",
        }
    }
}

/// Voice prompting settings, persisted in studio.toml under `[voice]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    pub engine: VoiceEngine,
    /// Capture endpoint id (`{0.0.1.00000000}.{guid}`); empty = Windows default input.
    pub mic_id: String,
    /// Display name of `mic_id`.
    pub mic_name: String,
    /// BCP-47 tag (`en-GB`); empty = system language.
    pub language: String,
    /// Silence that ends a phrase.
    pub pause_ms: u32,
    /// Press Enter after the dictated prompt when dictation is stopped.
    pub auto_send: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            engine: VoiceEngine::Whisper,
            mic_id: String::new(),
            mic_name: String::new(),
            language: String::new(),
            pause_ms: 900,
            auto_send: false,
        }
    }
}

impl VoiceSettings {
    pub const LANGUAGES: [&'static str; 11] =
        ["", "en-US", "en-GB", "en-AU", "en-CA", "en-IN", "de-DE", "fr-FR", "es-ES", "it-IT", "ja-JP"];
    pub const PAUSES: [u32; 5] = [600, 900, 1300, 2000, 3000];

    pub fn mic_label(&self) -> &str {
        if self.mic_id.is_empty() {
            "Windows default"
        } else if self.mic_name.is_empty() {
            &self.mic_id
        } else {
            &self.mic_name
        }
    }

    pub fn language_label(&self) -> &str {
        if self.language.is_empty() { "System" } else { &self.language }
    }

    pub fn next_language(&mut self) {
        let i = Self::LANGUAGES.iter().position(|l| l.eq_ignore_ascii_case(&self.language));
        let next = i.map_or(0, |i| (i + 1) % Self::LANGUAGES.len());
        self.language = Self::LANGUAGES[next].to_string();
    }

    pub fn next_pause(&mut self) {
        self.pause_ms =
            Self::PAUSES.iter().copied().find(|p| *p > self.pause_ms).unwrap_or(Self::PAUSES[0]);
    }

    /// Select the microphone after the current one in `mics` (wrapping through "Windows
    /// default").
    pub fn next_mic(&mut self, mics: &[Mic]) {
        let cur = mics.iter().position(|m| m.id == self.mic_id);
        let next = match cur {
            None if self.mic_id.is_empty() => mics.first(),
            None => None,
            Some(i) => mics.get(i + 1),
        };
        match next {
            Some(m) => {
                self.mic_id = m.id.clone();
                self.mic_name = m.name.clone();
            },
            None => {
                self.mic_id.clear();
                self.mic_name.clear();
            },
        }
    }

    fn apply_env(&self, cmd: &mut Command) {
        cmd.env("JCODE_PLUS_DICTATE_ENGINE", self.engine.env())
            .env("JCODE_PLUS_DICTATE_LANG", &self.language)
            .env("JCODE_PLUS_DICTATE_PAUSE_MS", self.pause_ms.to_string())
            .env("JCODE_PLUS_DICTATE_MIC", &self.mic_id)
            .env_remove("JCODE_PLUS_DICTATE_LIST")
            .env_remove("JCODE_PLUS_DICTATE_WAV");
    }
}

/// A Windows capture device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mic {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Parse a `DEV [*]<id>\t<name>` line from the helper's list mode.
pub fn parse_dev(line: &str) -> Option<Mic> {
    let rest = line.trim_end_matches(['\r', '\n']).strip_prefix("DEV ")?;
    let (id, name) = rest.split_once('\t')?;
    let (id, is_default) = match id.strip_prefix('*') {
        Some(id) => (id, true),
        None => (id, false),
    };
    (!id.is_empty()).then(|| Mic { id: id.to_string(), name: name.trim().to_string(), is_default })
}

#[derive(Default)]
enum MicList {
    #[default]
    Unloaded,
    Loading,
    Ready(Vec<Mic>),
    Failed(String),
}

static MICS: Mutex<MicList> = Mutex::new(MicList::Unloaded);

/// Cached microphone list; `None` while loading (a background listing is started).
pub fn microphones() -> Result<Option<Vec<Mic>>, String> {
    let mut g = MICS.lock().unwrap_or_else(|e| e.into_inner());
    match &*g {
        MicList::Ready(list) => return Ok(Some(list.clone())),
        MicList::Loading => return Ok(None),
        MicList::Failed(e) => {
            let e = e.clone();
            *g = MicList::Unloaded;
            return Err(e);
        },
        MicList::Unloaded => {},
    }
    *g = MicList::Loading;
    drop(g);
    let _ = std::thread::Builder::new().name("jcode-plus-mics".into()).spawn(|| {
        let res = list_microphones();
        *MICS.lock().unwrap_or_else(|e| e.into_inner()) = match res {
            Ok(list) => MicList::Ready(list),
            Err(e) => MicList::Failed(e),
        };
    });
    Ok(None)
}

/// Forget the cached list so the next `microphones()` call lists devices again.
pub fn refresh_microphones() {
    let mut g = MICS.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*g, MicList::Loading) {
        *g = MicList::Unloaded;
    }
}

fn helper_command(path: &std::path::Path) -> Command {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn list_microphones() -> Result<Vec<Mic>, String> {
    let path = ensure_script().map_err(|e| format!("could not write dictation helper: {e}"))?;
    let out = helper_command(&path)
        .env("JCODE_PLUS_DICTATE_LIST", "1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("could not start PowerShell: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if let Some(Line::Err(e)) = text.lines().filter_map(parse_line).find(|l| matches!(l, Line::Err(_))) {
        return Err(e);
    }
    Ok(text.lines().filter_map(parse_dev).collect())
}

/// Open a Windows Settings page (`ms-settings:...`).
pub fn open_windows_settings(uri: &str) -> Result<(), String> {
    Command::new("explorer.exe").arg(uri).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// One stdout line of the helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Ready(String),
    Part(String),
    Final(String),
    Level(u8),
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
        "LEVEL" => Line::Level(rest.parse::<u8>().ok()?.min(100)),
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
    /// Latest input level and the session peak (percent).
    level: u8,
    peak: Option<u8>,
    note: Option<String>,
    error: Option<String>,
    exited: bool,
    /// When the helper last printed anything.
    last_line: Option<Instant>,
}

struct Session {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    shared: Arc<Mutex<Shared>>,
    target: PaneId,
    pasted_any: bool,
    stop_at: Option<Instant>,
    pause: Duration,
    auto_send: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Ask the helper to stop so it restores the Windows default microphone, and reap
        // it off the UI thread; kill it if it does not exit in time.
        let mut stdin = self.stdin.take();
        let Some(mut child) = self.child.take() else { return };
        let _ = std::thread::Builder::new().name("jcode-plus-dictate-reap".into()).spawn(move || {
            if let Some(s) = stdin.as_mut() {
                let _ = s.write_all(b"stop\n");
                let _ = s.flush();
            }
            drop(stdin);
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                if !matches!(child.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        });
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
    crate::config::jcode::local_data_dir().join("dictate.ps1")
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

fn spawn_helper(wake: EventProxy, voice: &VoiceSettings) -> Result<(Child, Arc<Mutex<Shared>>), String> {
    let path = ensure_script().map_err(|e| format!("could not write dictation helper: {e}"))?;
    let mut cmd = helper_command(&path);
    voice.apply_env(&mut cmd);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("could not start PowerShell: {e}"))?;
    crate::workspace::proc_reap::adopt(&child);
    let stdout = child.stdout.take().ok_or("no stdout from dictation helper")?;
    let shared = Arc::new(Mutex::new(Shared::default()));
    let sh = shared.clone();
    let spawned = std::thread::Builder::new().name("jcode-plus-dictate".into()).spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Some(parsed) = parse_line(&line) else { continue };
            {
                let mut s = lock(&sh);
                s.last_line = Some(Instant::now());
                match parsed {
                    Line::Ready(engine) => s.engine = Some(engine),
                    Line::Part(p) => s.partial = p,
                    Line::Final(f) => {
                        s.partial.clear();
                        s.finals.push(f);
                    },
                    Line::Level(l) => {
                        s.level = l;
                        s.peak = Some(s.peak.unwrap_or(0).max(l));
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
    /// Settings > Voice rows (`voice:*`). Changes apply to the next dictation and are
    /// saved to studio.toml right away.
    pub fn voice_action(&mut self, action: &str) -> bool {
        let voice = &mut self.profile.voice;
        let mut hint = None;
        match action {
            "voice:mic" => match microphones() {
                Ok(Some(mics)) if !mics.is_empty() => {
                    voice.next_mic(&mics);
                    let default = mics.iter().find(|m| m.is_default).map(|m| m.name.as_str());
                    hint = Some(match (voice.mic_id.is_empty(), default) {
                        (true, Some(d)) => format!("Microphone: Windows default ({d})"),
                        _ => format!("Microphone: {}", voice.mic_label()),
                    });
                },
                Ok(Some(_)) => hint = Some("No microphones found".into()),
                Ok(None) => hint = Some("Finding microphones, click again in a moment".into()),
                Err(e) => hint = Some(format!("Could not list microphones: {e}")),
            },
            "voice:mic_refresh" => {
                refresh_microphones();
                let _ = microphones();
                hint = Some("Refreshing the microphone list".into());
            },
            "voice:engine" => voice.engine = voice.engine.next(),
            "voice:language" => voice.next_language(),
            "voice:pause" => voice.next_pause(),
            "voice:auto_send" => voice.auto_send = !voice.auto_send,
            "voice:win_sound" => {
                hint = open_windows_settings("ms-settings:sound").err().map(|e| format!("Could not open Settings: {e}"));
            },
            "voice:win_speech" => {
                hint = open_windows_settings("ms-settings:privacy-speech")
                    .err()
                    .map(|e| format!("Could not open Settings: {e}"));
            },
            _ => return false,
        }
        let saved = self.profile.voice.clone();
        std::thread::spawn(move || {
            let mut on_disk = crate::workspace::theme::StudioProfile::load_or_default();
            if on_disk.voice != saved {
                on_disk.voice = saved;
                let _ = on_disk.save();
            }
        });
        if let Some(hint) = hint {
            if let Some(crate::workspace::Pane { kind: PaneKind::Info(info), .. }) = self.active_pane_mut() {
                info.status_hint = hint;
            }
        }
        true
    }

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
        if !cfg!(windows) {
            return "Voice dictation is only available on Windows for now".into();
        }
        let target = self.active_pane_id();
        let Some(PaneKind::Terminal(tp)) = self.panes.get(&target).map(|p| &p.kind) else {
            return "Focus a jcode pane to dictate".into();
        };
        match spawn_helper(tp.event_proxy.clone(), &self.profile.voice) {
            Ok((mut child, shared)) => {
                let stdin = child.stdin.take();
                self.dictation.notice = None;
                self.dictation.session = Some(Session {
                    child: Some(child),
                    stdin,
                    shared,
                    target,
                    pasted_any: false,
                    stop_at: None,
                    pause: Duration::from_millis(self.profile.voice.pause_ms as u64),
                    auto_send: self.profile.voice.auto_send,
                });
                "Listening. Speak your prompt, press Ctrl+Alt+D to stop".into()
            },
            Err(e) => {
                self.dictation.notice = Some((format!("Dictation failed: {e}"), Instant::now()));
                format!("Dictation failed: {e}")
            },
        }
    }

    /// End a dictation session typing into pane `id` (Stop of that pane).
    pub fn dictation_cancel_for(&mut self, id: PaneId) {
        if self.dictation.session.as_ref().is_some_and(|s| s.target == id) {
            self.dictation.session = None;
        }
    }

    /// Paste finished phrases into the target pane and retire ended sessions.
    pub fn dictation_poll(&mut self) {
        let Some(session) = self.dictation.session.as_mut() else { return };
        let (mut finals, exited, error, peak, engine, last_line) = {
            let mut s = lock(&session.shared);
            (std::mem::take(&mut s.finals), s.exited, s.error.take(), s.peak, s.engine.clone(), s.last_line)
        };
        let target = self.panes.get(&session.target).map(|p| &p.kind);
        let Some(PaneKind::Terminal(tp)) = target else {
            self.dictation.session = None;
            self.dictation.notice = Some(("Dictation stopped: the pane was closed".into(), Instant::now()));
            return;
        };
        let timed_out = match (session.stop_at, engine.as_deref()) {
            (Some(_), Some("whisper")) => last_line.is_none_or(|t| t.elapsed() > WHISPER_IDLE_GRACE),
            (Some(t), _) => t.elapsed() > STOP_GRACE + session.pause,
            (None, _) => false,
        };
        let ending = exited || timed_out || error.is_some();
        if ending && finals.is_empty() && !session.pasted_any {
            // Ended with nothing finalized: keep the last hypothesis rather than lose it.
            let mut s = lock(&session.shared);
            if !s.partial.trim().is_empty() {
                finals.push(std::mem::take(&mut s.partial));
            }
        }
        if !finals.is_empty() {
            // A bare spoken "stop" stops the pane's turn (and this dictation) instead of
            // being typed.
            if finals.iter().any(|f| crate::workspace::stop_queue::is_stop_word(f)) {
                let id = session.target;
                self.stopq_stop(id);
                self.dictation.session = None;
                self.dictation.notice = Some(("Stopped".into(), Instant::now()));
                return;
            }
            let mode = tp.terminal.try_lock_unfair().map(|t| *t.mode());
            let mode = mode.unwrap_or_else(|| *tp.terminal.lock().mode());
            for phrase in finals {
                let text = phrase_text(&phrase, !session.pasted_any);
                session.pasted_any = true;
                let _ = tp.notifier.0.send(Msg::Input(paste_bytes(&text, mode).into()));
            }
        }
        if ending {
            let heard = session.pasted_any;
            let stopped_by_user = session.stop_at.is_some();
            if heard && stopped_by_user && error.is_none() && session.auto_send {
                let _ = tp.notifier.0.send(Msg::Input(b"\r".to_vec().into()));
            }
            self.dictation.session = None;
            let msg = match error {
                Some(e) => Some(format!("Dictation failed: {e}")),
                None if !stopped_by_user => Some("Dictation ended unexpectedly".into()),
                None if !heard => Some(no_speech_message(peak, engine.as_deref())),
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
                let transcribing = session.stop_at.is_some() && s.engine.as_deref() == Some("whisper");
                let state = match (session.stop_at, s.engine.as_deref()) {
                    // The helper's note carries progress ("Transcribing 3s", download %).
                    _ if transcribing => s.note.clone().unwrap_or_else(|| "Transcribing".into()),
                    (Some(_), _) => "Finishing".to_string(),
                    (None, None) => "Starting microphone".to_string(),
                    (None, Some("windows")) => "Listening".to_string(),
                    (None, Some("whisper")) => "Listening (Whisper)".to_string(),
                    (None, Some(_)) => "Listening (offline)".to_string(),
                };
                let mut text = format!("\u{25cf} {state}");
                if s.engine.is_some() && session.stop_at.is_none() {
                    text.push(' ');
                    text.push_str(&level_bars(s.level));
                }
                if !s.partial.is_empty() {
                    text.push_str(": ");
                    text.push_str(&tail_chars(&s.partial, 60));
                } else if let Some(note) = s.note.as_ref().filter(|_| !session.pasted_any && !transcribing) {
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
        // Sit above the per-pane composer footer ("Ready ... Send") so neither covers the other.
        let footer_h = ch + 12.0;
        let y = (win_h - status_h - footer_h - h - 10.0).round();
        let bg = mix(pal.pill_bg, pal.window_bg, 0.15);
        let edge = if live { pal.danger } else { pal.warning };
        rounded_rect(&mut overlay.rects, PaneRect::new(x - 1.0, y - 1.0, w + 2.0, h + 2.0), edge);
        rounded_rect(&mut overlay.rects, PaneRect::new(x, y, w, h), bg);
        overlay.rects.push(OverlayRect { x, y: y + h - 2.0, width: w, height: 2.0, color: edge, alpha: 0.6 });
        let fg = if live { pal.text_primary } else { pal.warning };
        overlay.text.push(OverlayTextLine { x: x + 10.0, y: y + 5.0, text: label, fg, bg });
    }
}

/// Five-step input meter (lit bars, then dots).
fn level_bars(level: u8) -> String {
    const BARS: [char; 5] = ['\u{2581}', '\u{2583}', '\u{2584}', '\u{2586}', '\u{2588}'];
    // Speech peaks are usually 10-60%; scale so normal talking fills most of the meter.
    let lit = match level {
        0..=2 => 0,
        3..=7 => 1,
        8..=15 => 2,
        16..=30 => 3,
        31..=50 => 4,
        _ => 5,
    };
    BARS.iter().enumerate().map(|(i, b)| if i < lit { *b } else { '\u{00b7}' }).collect()
}

/// Explain an empty session using the microphone's peak input level.
fn no_speech_message(peak: Option<u8>, engine: Option<&str>) -> String {
    if let Some(peak) = peak.filter(|p| *p < SILENT_PEAK) {
        format!(
            "No speech recognized: the microphone heard silence (peak {peak}%). Pick your mic in \
             Settings > Voice Microphone"
        )
    } else if engine == Some("offline") {
        "No speech recognized by the offline engine. Speak clearly for a few seconds before \
         stopping, and check the mic level bars move"
            .into()
    } else {
        "No speech recognized. Speak a little longer before stopping, or raise Voice Pause in \
         Settings"
            .into()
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
    fn parses_levels_and_devices() {
        assert_eq!(parse_line("LEVEL 42"), Some(Line::Level(42)));
        assert_eq!(parse_line("LEVEL -1"), None);
        let d = parse_dev("DEV *{0.0.1.00000000}.{abc}\tMicrophone (Brio 100)\r").unwrap();
        assert_eq!(d, Mic { id: "{0.0.1.00000000}.{abc}".into(), name: "Microphone (Brio 100)".into(), is_default: true });
        assert!(!parse_dev("DEV {x}\tCable").unwrap().is_default);
        assert_eq!(parse_dev("DEV \tnothing"), None);
        assert_eq!(parse_dev("READY windows"), None);
    }

    #[test]
    fn voice_settings_cycle_and_persist() {
        let mics = vec![
            Mic { id: "a".into(), name: "Mic A".into(), is_default: true },
            Mic { id: "b".into(), name: "Mic B".into(), is_default: false },
        ];
        let mut v = VoiceSettings::default();
        assert_eq!(v.mic_label(), "Windows default");
        v.next_mic(&mics);
        assert_eq!((v.mic_id.as_str(), v.mic_label()), ("a", "Mic A"));
        v.next_mic(&mics);
        assert_eq!(v.mic_id, "b");
        v.next_mic(&mics);
        assert!(v.mic_id.is_empty() && v.mic_name.is_empty());
        // A saved mic that is unplugged falls back to the Windows default.
        v.mic_id = "gone".into();
        v.next_mic(&mics);
        assert!(v.mic_id.is_empty());

        v.next_pause();
        assert_eq!(v.pause_ms, 1300);
        v.pause_ms = 3000;
        v.next_pause();
        assert_eq!(v.pause_ms, 600);
        v.next_language();
        assert_eq!(v.language, "en-US");
        assert_eq!(VoiceEngine::Offline.next(), VoiceEngine::Whisper);
        // Profiles saved before Whisper existed (`engine = "auto"`) now use Whisper.
        let legacy: VoiceSettings = toml::from_str("engine = \"auto\"").unwrap();
        assert_eq!(legacy.engine, VoiceEngine::Whisper);
        assert_eq!(VoiceEngine::Whisper.env(), "whisper");

        v.engine = VoiceEngine::Windows;
        v.auto_send = true;
        let mut p = crate::workspace::theme::StudioProfile::default();
        p.voice = v.clone();
        let back: crate::workspace::theme::StudioProfile = toml::from_str(&toml::to_string_pretty(&p).unwrap()).unwrap();
        assert_eq!(back.voice, v);
        // Older studio.toml files without [voice] load the defaults.
        let old: crate::workspace::theme::StudioProfile = toml::from_str("show_sidebar = false").unwrap();
        assert_eq!(old.voice, VoiceSettings::default());
    }

    #[test]
    fn no_speech_message_explains_silence() {
        assert!(no_speech_message(Some(1), Some("windows")).contains("heard silence"));
        assert!(!no_speech_message(None, Some("windows")).contains("silence"));
        assert!(no_speech_message(Some(40), Some("offline")).contains("offline"));
        assert_eq!(level_bars(0).chars().filter(|c| *c == '\u{00b7}').count(), 5);
        assert_eq!(level_bars(100).chars().filter(|c| *c == '\u{00b7}').count(), 0);
    }

    #[test]
    fn script_protocol_tags_match_parser() {
        for tag in ["'READY'", "'PART'", "'FINAL'", "'LEVEL'", "'NOTE'", "'ERR'", "'DONE'"] {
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
