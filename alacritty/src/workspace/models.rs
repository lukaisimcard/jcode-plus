//! Model catalog for the jcode+ model picker.
//!
//! A background thread asks the bundled `jcode` binary which providers are logged in
//! (`jcode auth status`) and which models each one offers (`jcode model list -p <id> --json`).
//! Results are cached in memory (shared by every window) and on disk in
//! `studio_config_dir()/models.json` so the picker is populated instantly on startup.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use alacritty_terminal::event::Event as TerminalEvent;

use crate::config::jcode::{JCODE_PROGRAM, default_program, studio_config_dir};
use crate::event::{EventProxy, EventType};

/// Catalog older than this is refreshed when the picker opens.
pub const STALE_AFTER: Duration = Duration::from_secs(10 * 60);

/// Maximum time a single `jcode` CLI query may take before it is killed.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);

/// Models offered by one logged-in provider.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModels {
    /// Provider id accepted by `jcode -p` (e.g. `claude`, `openai`, `opencode-go`).
    pub id: String,
    /// Human readable provider name reported by jcode (e.g. `Anthropic/Claude`).
    pub label: String,
    /// Model jcode selects by default for this provider.
    #[serde(default)]
    pub selected_model: Option<String>,
    pub models: Vec<String>,
}

/// In-memory model catalog.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub providers: Vec<ProviderModels>,
    /// Unix seconds of the last successful refresh.
    #[serde(default)]
    pub fetched_at: u64,
    #[serde(skip)]
    pub loading: bool,
    #[serde(skip)]
    pub last_error: Option<String>,
    /// Bumped whenever `providers`, `loading` or `last_error` change.
    #[serde(skip)]
    pub generation: u64,
    /// When the last refresh attempt finished in this process (success or failure).
    #[serde(skip)]
    pub last_attempt: Option<std::time::Instant>,
}

pub type SharedCatalog = Arc<Mutex<ModelCatalog>>;

impl ModelCatalog {
    pub fn cache_path() -> Option<PathBuf> {
        studio_config_dir().map(|d| d.join("models.json"))
    }

    pub fn load_cache() -> Self {
        let mut cat = Self::cache_path()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default();
        if !cat.providers.is_empty() {
            cat.generation = 1;
        }
        cat
    }

    pub fn save_cache(&self) {
        let Some(path) = Self::cache_path() else { return };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }

    pub fn provider(&self, id: &str) -> Option<&ProviderModels> {
        self.providers.iter().find(|p| p.id == id)
    }

    /// Provider id offering `model`, preferring `hint` when it lists the model.
    pub fn provider_for_model(&self, model: &str, hint: Option<&str>) -> Option<&str> {
        if let Some(h) = hint.and_then(|h| self.provider(h)) {
            if h.models.iter().any(|m| m == model) {
                return Some(&h.id);
            }
        }
        self.providers.iter().find(|p| p.models.iter().any(|m| m == model)).map(|p| p.id.as_str())
    }
}

/// Global catalog shared by every window.
pub fn shared_catalog() -> SharedCatalog {
    static CATALOG: OnceLock<SharedCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| Arc::new(Mutex::new(ModelCatalog::load_cache()))).clone()
}

/// Alias of [`shared_catalog`].
pub fn global() -> SharedCatalog {
    shared_catalog()
}

/// Lock a catalog, recovering from poisoning.
pub fn lock(shared: &SharedCatalog) -> MutexGuard<'_, ModelCatalog> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// Start a refresh when the catalog is older than `max_age` (or empty) and no attempt finished
/// within `max_age`. Returns true when a refresh was started.
pub fn refresh_if_stale(shared: &SharedCatalog, max_age: Duration, wake: Option<EventProxy>) -> bool {
    {
        let cat = lock(shared);
        let age = now_secs().saturating_sub(cat.fetched_at);
        let stale = cat.providers.is_empty() || age > max_age.as_secs();
        let recent_attempt = cat.last_attempt.is_some_and(|t| t.elapsed() < max_age);
        if cat.loading || !stale || recent_attempt {
            return false;
        }
    }
    spawn_refresh(shared, wake);
    true
}

/// Start a background refresh unless one is already running. `wake` is poked when done.
pub fn spawn_refresh(catalog: &SharedCatalog, wake: Option<EventProxy>) {
    {
        let mut cat = lock(catalog);
        if cat.loading {
            return;
        }
        cat.loading = true;
        cat.generation += 1;
    }
    let catalog = catalog.clone();
    let _ = std::thread::Builder::new().name("jcode-model-catalog".into()).spawn(move || {
        let result = fetch_catalog();
        {
            let mut cat = lock(&catalog);
            cat.loading = false;
            cat.generation += 1;
            cat.last_attempt = Some(std::time::Instant::now());
            match result {
                Ok(providers) => {
                    cat.providers = providers;
                    cat.fetched_at = now_secs();
                    cat.last_error = None;
                    cat.save_cache();
                },
                Err(err) => {
                    log::warn!("jcode model catalog refresh failed: {err}");
                    cat.last_error = Some(err);
                },
            }
        }
        if let Some(proxy) = wake {
            proxy.send_event(EventType::Terminal(TerminalEvent::Wakeup));
        }
    });
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn jcode_binary() -> String {
    default_program().map(|p| p.program().to_string()).unwrap_or_else(|| JCODE_PROGRAM.into())
}

fn run_jcode(args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(jcode_binary());
    cmd.args(args)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("failed to run jcode: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`jcode {}` timed out", args.join(" ")));
            },
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let buf = reader.join().map_err(|_| "reader thread panicked")?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn fetch_catalog() -> Result<Vec<ProviderModels>, String> {
    let status = run_jcode(&["auth", "status"])?;
    let ids = parse_available_providers(&status);
    if ids.is_empty() {
        return Err("No logged-in providers".into());
    }
    let handles: Vec<_> = ids
        .into_iter()
        .map(|id| {
            std::thread::spawn(move || {
                let raw = run_jcode(&["model", "list", "-p", &id, "--json", "--quiet"]).ok()?;
                parse_model_list(&id, &raw)
            })
        })
        .collect();
    let providers: Vec<ProviderModels> =
        handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect();
    if providers.is_empty() {
        return Err("No models reported".into());
    }
    Ok(providers)
}

/// Provider ids whose `jcode auth status` row reports `available`.
pub fn parse_available_providers(raw: &str) -> Vec<String> {
    raw.lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let id = cols.next()?.trim();
            let status = cols.next()?.trim();
            (!id.is_empty() && status.eq_ignore_ascii_case("available")).then(|| id.to_string())
        })
        .collect()
}

#[derive(Deserialize)]
struct ModelListJson {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    selected_model: Option<String>,
    #[serde(default)]
    models: Vec<String>,
}

/// Parse `jcode model list -p <id> --json` output.
pub fn parse_model_list(id: &str, raw: &str) -> Option<ProviderModels> {
    let start = raw.find('{')?;
    let parsed: ModelListJson = serde_json::from_str(raw[start..].trim()).ok()?;
    if parsed.models.is_empty() {
        return None;
    }
    let label = if parsed.provider.is_empty() { id.to_string() } else { parsed.provider };
    Some(ProviderModels {
        id: id.to_string(),
        label,
        selected_model: parsed.selected_model.filter(|m| !m.is_empty() && m != "default"),
        models: parsed.models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a logged-in local jcode"]
    fn live_fetch_catalog() {
        let providers = fetch_catalog().expect("catalog");
        for p in &providers {
            eprintln!("{} ({}): {} models, default {:?}", p.id, p.label, p.models.len(), p.selected_model);
        }
        assert!(providers.iter().all(|p| !p.models.is_empty()));
    }

    #[test]
    fn parses_auth_status_rows() {
        let raw = "claude\tavailable\tOAuth\tx\ny\n\
                   anthropic-api\tnot_configured\tAPI key\nopencode-go\tavailable\tAPI key\n";
        assert_eq!(parse_available_providers(raw), vec!["claude", "opencode-go"]);
    }

    #[test]
    fn parses_model_list_json() {
        let raw = r#"{"provider":"OpenAI","selected_model":"gpt-6","models":["gpt-6","gpt-5"],"routes":[]}"#;
        let p = parse_model_list("openai", raw).unwrap();
        assert_eq!(p.label, "OpenAI");
        assert_eq!(p.selected_model.as_deref(), Some("gpt-6"));
        assert_eq!(p.models.len(), 2);
        assert!(parse_model_list("x", "{\"models\":[]}").is_none());
        let p = parse_model_list("ag", r#"{"provider":"","selected_model":"default","models":["a"]}"#)
            .unwrap();
        assert_eq!(p.label, "ag");
        assert!(p.selected_model.is_none());
    }

    #[test]
    fn provider_for_model_prefers_hint() {
        let cat = ModelCatalog {
            providers: vec![
                ProviderModels { id: "a".into(), models: vec!["m".into()], ..Default::default() },
                ProviderModels { id: "b".into(), models: vec!["m".into()], ..Default::default() },
            ],
            ..Default::default()
        };
        assert_eq!(cat.provider_for_model("m", Some("b")), Some("b"));
        assert_eq!(cat.provider_for_model("m", None), Some("a"));
        assert_eq!(cat.provider_for_model("z", None), None);
    }
}
