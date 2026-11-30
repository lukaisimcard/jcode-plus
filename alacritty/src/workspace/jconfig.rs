//! Shared helpers for the Tokens / Skills / Plugins views: jcode paths, documented
//! `config.toml` keys edited with a backup first, backed-up JSON writes, and the
//! background-generation counter + window wake used by those views.
//!
//! Nothing here runs on the UI thread except trivial getters; all file IO is called from
//! background threads spawned by `ext_views`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use alacritty_terminal::event::Event as TerminalEvent;

use crate::event::{EventProxy, EventType};

/// `~/.jcode` (or `$JCODE_HOME`).
pub fn jcode_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("JCODE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home));
    }
    home::home_dir().map(|h| h.join(".jcode"))
}

pub fn config_path() -> Option<PathBuf> {
    jcode_home().map(|h| h.join("config.toml"))
}

/// A jcode `config.toml` key this harness may write. Only keys jcode documents (CLI help,
/// slash commands, runtime command docs) are listed, with their allowed values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigKey {
    /// `[compaction] mode`: `/compact mode <reactive|proactive|semantic>`.
    CompactionMode,
    /// `[compaction] max_context_tokens`: the session context budget compaction works against.
    MaxContextTokens,
    /// `[tools] mcp_tools`: `--mcp-tools auto|eager|deferred`.
    McpTools,
    /// `[tools] mcp_tools_token_threshold`: `--mcp-tools-token-threshold`.
    McpThreshold,
    /// `[provider] anthropic_cache_ttl_1h`: `/cache 1h` vs `/cache 5m`.
    CacheTtl1h,
}

impl ConfigKey {
    pub fn path(self) -> (&'static str, &'static str) {
        match self {
            Self::CompactionMode => ("compaction", "mode"),
            Self::MaxContextTokens => ("compaction", "max_context_tokens"),
            Self::McpTools => ("tools", "mcp_tools"),
            Self::McpThreshold => ("tools", "mcp_tools_token_threshold"),
            Self::CacheTtl1h => ("provider", "anthropic_cache_ttl_1h"),
        }
    }

    /// Cycle order shown in the Tokens view.
    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Self::CompactionMode => &["reactive", "proactive", "semantic"],
            Self::MaxContextTokens => &["200000", "400000", "600000", "1000000"],
            Self::McpTools => &["auto", "deferred", "eager"],
            Self::McpThreshold => &["4000", "8000", "16000", "32000"],
            Self::CacheTtl1h => &["true", "false"],
        }
    }

    fn is_int(self) -> bool {
        matches!(self, Self::MaxContextTokens | Self::McpThreshold)
    }

    fn is_bool(self) -> bool {
        matches!(self, Self::CacheTtl1h)
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "compaction_mode" => Self::CompactionMode,
            "max_context_tokens" => Self::MaxContextTokens,
            "mcp_tools" => Self::McpTools,
            "mcp_threshold" => Self::McpThreshold,
            "cache_ttl_1h" => Self::CacheTtl1h,
            _ => return None,
        })
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::CompactionMode => "compaction_mode",
            Self::MaxContextTokens => "max_context_tokens",
            Self::McpTools => "mcp_tools",
            Self::McpThreshold => "mcp_threshold",
            Self::CacheTtl1h => "cache_ttl_1h",
        }
    }
}

/// Current value of `key` as a string (None when unset or unparsable).
pub fn get_key(raw: &str, key: ConfigKey) -> Option<String> {
    let doc = raw.parse::<toml_edit::DocumentMut>().ok()?;
    let (table, k) = key.path();
    let item = doc.get(table)?.get(k)?;
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    if let Some(i) = item.as_integer() {
        return Some(i.to_string());
    }
    item.as_bool().map(|b| b.to_string())
}

/// Next value in the key's cycle after `current`.
pub fn next_choice(key: ConfigKey, current: Option<&str>) -> &'static str {
    let choices = key.choices();
    let idx = current.and_then(|c| choices.iter().position(|v| *v == c));
    match idx {
        Some(i) => choices[(i + 1) % choices.len()],
        None => choices[0],
    }
}

/// Set a documented key in `raw` config text, preserving everything else.
pub fn set_key_in(raw: &str, key: ConfigKey, value: &str) -> Result<String, String> {
    if !key.choices().contains(&value) {
        return Err(format!("{value} is not an allowed value for {}", key.id()));
    }
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| e.to_string())?;
    let (table, k) = key.path();
    if doc.get(table).is_none_or(|t| !t.is_table()) {
        doc[table] = toml_edit::table();
    }
    let v = if key.is_int() {
        toml_edit::value(value.parse::<i64>().map_err(|e| e.to_string())?)
    } else if key.is_bool() {
        toml_edit::value(value == "true")
    } else {
        toml_edit::value(value)
    };
    doc[table][k] = v;
    Ok(doc.to_string())
}

/// Write `key = value` into jcode's config.toml with a backup first. Returns the value set.
pub fn write_key(key: ConfigKey, value: &str) -> Result<(), String> {
    let path = config_path().ok_or("no jcode home")?;
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let next = set_key_in(&raw, key, value)?;
    backup_then_write(&path, &next)
}

/// Backup file names next to `path`: `<name>.jcode-plus.bak` keeps the pristine original
/// (written once), `<name>.jcode-plus.prev` the state before the latest write.
pub fn backup_paths(path: &Path) -> (PathBuf, PathBuf) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (path.with_file_name(format!("{name}.jcode-plus.bak")), path.with_file_name(format!("{name}.jcode-plus.prev")))
}

/// Back up the current contents of `path` (if any), then atomically replace it.
pub fn backup_then_write(path: &Path, contents: &str) -> Result<(), String> {
    if let Ok(old) = std::fs::read(path) {
        let (pristine, prev) = backup_paths(path);
        if !pristine.exists() {
            std::fs::write(&pristine, &old).map_err(|e| format!("backup failed: {e}"))?;
        }
        std::fs::write(&prev, &old).map_err(|e| format!("backup failed: {e}"))?;
    } else if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("jcode-plus.tmp");
    std::fs::write(&tmp, contents).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Read the head of a file (at most `max` bytes) as lossy UTF-8.
pub fn read_head(path: &Path, max: usize) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; max];
    let mut n = 0;
    while n < max {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    buf.truncate(n);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Read the last `max` bytes of a file. Returns (text, file length, whether truncated).
pub fn read_tail(path: &Path, max: u64) -> Option<(String, u64, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf).ok()?;
    Some((String::from_utf8_lossy(&buf).into_owned(), len, start > 0))
}

/// Run a short-lived command without a console window, killing it after `timeout`.
pub fn run_quiet(
    program: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: std::time::Duration,
) -> Result<(bool, String), String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{program}: {e}"))?;
    let out = child.stdout.take();
    let err = child.stderr.take();
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        if let Some(mut o) = out {
            let _ = o.read_to_string(&mut s);
        }
        if let Some(mut e) = err {
            let mut es = String::new();
            let _ = e.read_to_string(&mut es);
            s.push_str(&es);
        }
        s
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out"));
            },
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let text = reader.join().unwrap_or_default();
    Ok((status.success(), text))
}

// ---------------------------------------------------------------------------------------------
// Background generation + wake
// ---------------------------------------------------------------------------------------------

static GENERATION: AtomicU64 = AtomicU64::new(1);
static WAKE: Mutex<Option<EventProxy>> = Mutex::new(None);

#[allow(dead_code)]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn set_wake(proxy: EventProxy) {
    if let Ok(mut w) = WAKE.lock() {
        *w = Some(proxy);
    }
}

/// Mark background data changed and wake the window so views redraw.
pub fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let wake = WAKE.lock().ok().and_then(|w| w.clone());
    if let Some(w) = wake {
        w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_key_edit_preserves_other_settings() {
        let raw = "# top comment\n[display]\nemoji = true\n\n[compaction]\nmode = \"reactive\" # inline\nmax_context_tokens = 400000\n";
        let out = set_key_in(raw, ConfigKey::CompactionMode, "proactive").unwrap();
        assert!(out.contains("# top comment"));
        assert!(out.contains("emoji = true"));
        assert_eq!(get_key(&out, ConfigKey::CompactionMode).as_deref(), Some("proactive"));
        assert_eq!(get_key(&out, ConfigKey::MaxContextTokens).as_deref(), Some("400000"));

        let out = set_key_in(&out, ConfigKey::MaxContextTokens, "600000").unwrap();
        assert_eq!(get_key(&out, ConfigKey::MaxContextTokens).as_deref(), Some("600000"));
        let out = set_key_in("", ConfigKey::CacheTtl1h, "false").unwrap();
        assert_eq!(get_key(&out, ConfigKey::CacheTtl1h).as_deref(), Some("false"));
        // Undocumented values are refused.
        assert!(set_key_in(raw, ConfigKey::McpTools, "everything").is_err());
    }

    #[test]
    fn cycles_choices() {
        assert_eq!(next_choice(ConfigKey::CompactionMode, Some("reactive")), "proactive");
        assert_eq!(next_choice(ConfigKey::CompactionMode, Some("semantic")), "reactive");
        assert_eq!(next_choice(ConfigKey::McpTools, None), "auto");
    }

    #[test]
    fn backup_then_write_keeps_pristine_and_prev() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        std::fs::write(&p, "a = 1\n").unwrap();
        backup_then_write(&p, "a = 2\n").unwrap();
        backup_then_write(&p, "a = 3\n").unwrap();
        let (pristine, prev) = backup_paths(&p);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a = 3\n");
        assert_eq!(std::fs::read_to_string(pristine).unwrap(), "a = 1\n");
        assert_eq!(std::fs::read_to_string(prev).unwrap(), "a = 2\n");
        // New file: no backups needed, parent created.
        let q = dir.path().join("sub").join("mcp.json");
        backup_then_write(&q, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&q).unwrap(), "{}");
    }

    #[test]
    fn head_and_tail_reads() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.txt");
        std::fs::write(&p, "0123456789").unwrap();
        assert_eq!(read_head(&p, 4).unwrap(), "0123");
        let (t, len, cut) = read_tail(&p, 3).unwrap();
        assert_eq!((t.as_str(), len, cut), ("789", 10, true));
        let (t, _, cut) = read_tail(&p, 100).unwrap();
        assert_eq!((t.as_str(), cut), ("0123456789", false));
    }
}
