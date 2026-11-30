//! Plugins manager backend.
//!
//! A plugin here is either a configured MCP server (jcode's `mcp.json`) or an installed
//! skill bundle described by a tiny manifest, `jcode-plus-plugin.json`:
//!
//! ```json
//! {
//!   "name": "my-plugin",
//!   "description": "What it adds",
//!   "version": "1.0.0",
//!   "skills": ["skills/review"],
//!   "mcp_servers": {
//!     "docs": { "command": "node", "args": ["${PLUGIN_DIR}/server.js"] }
//!   }
//! }
//! ```
//!
//! Installing copies the listed skill folders into `~/.jcode/skills`, copies the bundle to
//! `~/.jcode/jcode-plus-plugins/<name>` when a server refers to `${PLUGIN_DIR}`, and merges the
//! servers into `~/.jcode/mcp.json` **disabled** (`"enabled": false`) so nothing downloaded
//! runs until the user enables it. `mcp.json` is backed up before every write. Nothing is
//! executed at install time.
//!
//! jcode reads `~/.jcode/mcp.json` (global), `.jcode/mcp.json` (project) and
//! `.claude/mcp.json` (compatibility), with servers under `servers` (or `mcpServers`), and
//! honors `"enabled": false` / `"disabled": true` (checked with `jcode mcp list`).

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::workspace::jconfig;
use crate::workspace::skills;
use crate::workspace::tokens::estimate_tokens;

pub const MANIFEST: &str = "jcode-plus-plugin.json";
const REGISTRY: &str = "jcode-plus-plugins.json";
const BUNDLES_DIR: &str = "jcode-plus-plugins";
const PLUGIN_DIR_VAR: &str = "${PLUGIN_DIR}";

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Manifest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Map<String, Value>,
}

fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Relative path that stays inside the bundle (no `..`, no root, no drive).
fn safe_relative(p: &str) -> bool {
    use std::path::Component;
    let path = Path::new(p);
    !p.is_empty()
        && !p.contains(':')
        && path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn validate_server(name: &str, v: &Value) -> Result<(), String> {
    if !valid_server_name(name) {
        return Err(format!("MCP server name {name:?} is not allowed"));
    }
    let obj = v.as_object().ok_or_else(|| format!("MCP server {name} must be an object"))?;
    let has_cmd = obj.get("command").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    let has_url = obj.get("url").and_then(Value::as_str).is_some_and(|s| s.starts_with("http"));
    if !has_cmd && !has_url {
        return Err(format!("MCP server {name} needs a command or an http(s) url"));
    }
    Ok(())
}

/// Parse and validate a manifest.
pub fn parse_manifest(raw: &str) -> Result<Manifest, String> {
    let m: Manifest = serde_json::from_str(raw).map_err(|e| format!("{MANIFEST}: {e}"))?;
    if !skills::valid_name(&m.name) {
        return Err(format!("plugin name {:?} must use letters, digits, - or _", m.name));
    }
    for s in &m.skills {
        if !safe_relative(s) {
            return Err(format!("skill path {s:?} must be relative to the plugin folder"));
        }
    }
    for (name, v) in &m.mcp_servers {
        validate_server(name, v)?;
    }
    if m.skills.is_empty() && m.mcp_servers.is_empty() {
        return Err("manifest lists no skills and no mcp_servers".into());
    }
    Ok(m)
}

// ---------------------------------------------------------------------------------------------
// mcp.json
// ---------------------------------------------------------------------------------------------

/// Which top-level key holds the servers (`servers`, else `mcpServers`, default `servers`).
fn servers_key(doc: &Value) -> &'static str {
    if doc.get("servers").is_some() {
        "servers"
    } else if doc.get("mcpServers").is_some() {
        "mcpServers"
    } else {
        "servers"
    }
}

fn servers_mut(doc: &mut Value) -> Result<&mut Map<String, Value>, String> {
    if !doc.is_object() {
        *doc = json!({});
    }
    let key = servers_key(doc);
    let obj = doc.as_object_mut().ok_or("mcp.json is not an object")?;
    let entry = obj.entry(key).or_insert_with(|| json!({}));
    entry.as_object_mut().ok_or_else(|| format!("{key} in mcp.json is not an object"))
}

pub fn is_enabled(v: &Value) -> bool {
    v.get("enabled").and_then(Value::as_bool) != Some(false)
        && v.get("disabled").and_then(Value::as_bool) != Some(true)
}

/// Enable / disable a server in an mcp.json document.
pub fn set_server_enabled(doc: &mut Value, name: &str, enable: bool) -> Result<(), String> {
    let servers = servers_mut(doc)?;
    let s = servers.get_mut(name).and_then(Value::as_object_mut).ok_or_else(|| format!("no server {name}"))?;
    s.remove("disabled");
    if enable {
        s.remove("enabled");
    } else {
        s.insert("enabled".into(), Value::Bool(false));
    }
    Ok(())
}

pub fn remove_server(doc: &mut Value, name: &str) -> Result<(), String> {
    servers_mut(doc)?.remove(name).map(|_| ()).ok_or_else(|| format!("no server {name}"))
}

fn substitute(v: &Value, dir: &str) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace(PLUGIN_DIR_VAR, dir)),
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, dir)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), substitute(x, dir))).collect()),
        other => other.clone(),
    }
}

fn uses_plugin_dir(servers: &Map<String, Value>) -> bool {
    servers.values().any(|v| v.to_string().contains(PLUGIN_DIR_VAR))
}

/// Merge plugin servers into an mcp.json document, disabled. Fails without changes when a
/// name already exists with a different definition.
pub fn merge_servers(doc: &mut Value, add: &Map<String, Value>, plugin_dir: Option<&str>) -> Result<Vec<String>, String> {
    let servers = servers_mut(doc)?;
    let mut prepared = Vec::new();
    for (name, v) in add {
        validate_server(name, v)?;
        let mut v = match plugin_dir {
            Some(d) => substitute(v, d),
            None => v.clone(),
        };
        if let Some(o) = v.as_object_mut() {
            o.remove("disabled");
            o.insert("enabled".into(), Value::Bool(false));
        }
        if let Some(existing) = servers.get(name) {
            let mut a = existing.clone();
            let mut b = v.clone();
            for x in [&mut a, &mut b] {
                if let Some(o) = x.as_object_mut() {
                    o.remove("enabled");
                    o.remove("disabled");
                }
            }
            if a != b {
                return Err(format!("an MCP server named {name} already exists"));
            }
        }
        prepared.push((name.clone(), v));
    }
    let mut names = Vec::new();
    for (name, v) in prepared {
        if !servers.contains_key(&name) {
            servers.insert(name.clone(), v);
        }
        names.push(name);
    }
    Ok(names)
}

/// Parse an "Add server" line: `name command arg...` or `name https://url`.
/// Double quotes group words.
pub fn parse_server_spec(spec: &str) -> Result<(String, Value), String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in spec.trim().chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            },
            c if c.is_whitespace() && !quoted => {
                if any {
                    words.push(std::mem::take(&mut cur));
                    any = false;
                }
            },
            c => {
                cur.push(c);
                any = true;
            },
        }
    }
    if any {
        words.push(cur);
    }
    if quoted {
        return Err("unbalanced quote".into());
    }
    if words.len() < 2 {
        return Err("type: name command [args...]  or  name https://url".into());
    }
    let name = words.remove(0);
    if !valid_server_name(&name) {
        return Err(format!("server name {name:?}: use letters, digits, - or _"));
    }
    let first = words.remove(0);
    let v = if first.starts_with("http://") || first.starts_with("https://") {
        json!({ "type": "http", "url": first })
    } else {
        json!({ "command": first, "args": words })
    };
    Ok((name, v))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub transport: String,
    pub enabled: bool,
    pub summary: String,
    /// Config file defining it.
    pub file: PathBuf,
    pub scope: &'static str,
    /// Tools in jcode's schema cache, and est. tokens of their schemas.
    pub cached_tools: Option<(usize, usize)>,
}

/// mcp.json files jcode reads, with a scope label.
pub fn mcp_files(project: Option<&Path>) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    if let Some(h) = jconfig::jcode_home() {
        out.push(("global", h.join("mcp.json")));
    }
    if let Some(p) = project {
        out.push(("project", p.join(".jcode").join("mcp.json")));
        out.push(("compat", p.join(".claude").join("mcp.json")));
    }
    out
}

pub fn global_mcp_path() -> Option<PathBuf> {
    jconfig::jcode_home().map(|h| h.join("mcp.json"))
}

fn load_doc(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(json!({})),
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.to_string()),
    }
}

fn save_doc(path: &Path, doc: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())?;
    jconfig::backup_then_write(path, &text)
}

/// Apply `f` to the mcp.json at `path` and save with a backup.
pub fn edit_mcp(path: &Path, f: impl FnOnce(&mut Value) -> Result<(), String>) -> Result<(), String> {
    let mut doc = load_doc(path)?;
    f(&mut doc)?;
    save_doc(path, &doc)
}

/// (tools, est. schema tokens) per server from `~/.jcode/mcp-schema-cache.json`.
pub fn schema_cache() -> std::collections::HashMap<String, (usize, usize)> {
    let mut out = std::collections::HashMap::new();
    let Some(path) = jconfig::jcode_home().map(|h| h.join("mcp-schema-cache.json")) else { return out };
    let Ok(raw) = std::fs::read_to_string(path) else { return out };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return out };
    if let Some(servers) = v.get("servers").and_then(Value::as_object) {
        for (name, s) in servers {
            let tools = s.get("tools").and_then(Value::as_array);
            let n = tools.map_or(0, Vec::len);
            let chars = tools.map_or(0, |t| Value::Array(t.clone()).to_string().chars().count());
            out.insert(name.clone(), (n, estimate_tokens(chars)));
        }
    }
    out
}

/// All configured MCP servers. Background thread only.
pub fn list_servers(project: Option<&Path>) -> (Vec<McpServer>, Vec<String>) {
    let cache = schema_cache();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (scope, file) in mcp_files(project) {
        if !seen.insert(crate::workspace::projects::path_key(&file)) || !file.is_file() {
            continue;
        }
        let doc = match load_doc(&file) {
            Ok(d) => d,
            Err(e) => {
                errors.push(e);
                continue;
            },
        };
        let key = servers_key(&doc);
        let Some(servers) = doc.get(key).and_then(Value::as_object) else { continue };
        for (name, v) in servers {
            let url = v.get("url").and_then(Value::as_str);
            let transport = v
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| if url.is_some() { "http".into() } else { "stdio".into() });
            let summary = match url {
                Some(u) => u.to_string(),
                None => {
                    let cmd = v.get("command").and_then(Value::as_str).unwrap_or("");
                    let args: Vec<&str> =
                        v.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                    let cmd_name = Path::new(cmd).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    format!("{cmd_name} {}", args.join(" ")).trim().to_string()
                },
            };
            out.push(McpServer {
                name: name.clone(),
                transport,
                enabled: is_enabled(v),
                summary,
                file: file.clone(),
                scope,
                cached_tools: cache.get(name).copied(),
            });
        }
    }
    (out, errors)
}

// ---------------------------------------------------------------------------------------------
// Installed plugin bundles
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub source: String,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
}

fn registry_path() -> Option<PathBuf> {
    jconfig::jcode_home().map(|h| h.join(REGISTRY))
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

pub fn parse_registry(raw: &str) -> Vec<InstalledPlugin> {
    let Ok(v) = serde_json::from_str::<Value>(raw) else { return Vec::new() };
    let Some(map) = v.get("plugins").and_then(Value::as_object) else { return Vec::new() };
    map.iter()
        .map(|(name, p)| InstalledPlugin {
            name: name.clone(),
            description: p.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
            version: p.get("version").and_then(Value::as_str).map(str::to_string),
            source: p.get("source").and_then(Value::as_str).unwrap_or("").to_string(),
            skills: strings(p.get("skills")),
            mcp_servers: strings(p.get("mcp_servers")),
        })
        .collect()
}

pub fn installed() -> Vec<InstalledPlugin> {
    registry_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|r| parse_registry(&r)).unwrap_or_default()
}

fn write_registry(edit: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let path = registry_path().ok_or("no jcode home")?;
    let mut doc = load_doc(&path)?;
    if !doc.is_object() {
        doc = json!({});
    }
    let obj = doc.as_object_mut().ok_or("bad registry")?;
    let plugins = obj.entry("plugins").or_insert_with(|| json!({}));
    if !plugins.is_object() {
        *plugins = json!({});
    }
    edit(plugins.as_object_mut().ok_or("bad registry")?);
    save_doc(&path, &doc)
}

/// Locations used by an install (overridable in tests).
#[derive(Clone, Debug)]
pub struct InstallTargets {
    pub skills_root: PathBuf,
    pub mcp_file: PathBuf,
    pub bundles_dir: PathBuf,
}

impl InstallTargets {
    pub fn global() -> Option<Self> {
        let h = jconfig::jcode_home()?;
        Some(Self { skills_root: h.join("skills"), mcp_file: h.join("mcp.json"), bundles_dir: h.join(BUNDLES_DIR) })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallReport {
    pub name: String,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
}

/// Install a plugin bundle folder. Checks every conflict before changing anything.
pub fn install_bundle(bundle: &Path, t: &InstallTargets) -> Result<(InstallReport, Manifest), String> {
    let raw = std::fs::read_to_string(bundle.join(MANIFEST)).map_err(|_| format!("no {MANIFEST} in that folder"))?;
    let m = parse_manifest(&raw)?;

    // Pre-flight: skill sources exist and their install names are free.
    let mut skill_srcs = Vec::new();
    for rel in &m.skills {
        let src = bundle.join(rel);
        if !src.join("SKILL.md").is_file() {
            return Err(format!("{rel} has no SKILL.md"));
        }
        let head = jconfig::read_head(&src.join("SKILL.md"), 64 * 1024).unwrap_or_default();
        let folder = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = skills::parse_frontmatter(&head)
            .and_then(|(fm, _)| fm.name)
            .map(|n| skills::slug(&n))
            .unwrap_or_else(|| skills::slug(&folder));
        if t.skills_root.join(&name).exists() || skills::disabled_dir_for(&t.skills_root).join(&name).exists() {
            return Err(format!("skill {name} is already installed"));
        }
        skill_srcs.push(src);
    }
    let bundle_dst = t.bundles_dir.join(&m.name);
    let needs_dir = uses_plugin_dir(&m.mcp_servers);
    if needs_dir && bundle_dst.exists() {
        return Err(format!("{} already exists", bundle_dst.display()));
    }
    let dir_s = bundle_dst.to_string_lossy().replace('\\', "/");
    let mut doc = load_doc(&t.mcp_file)?;
    let servers = merge_servers(&mut doc, &m.mcp_servers, needs_dir.then_some(dir_s.as_str()))?;

    // Apply.
    if needs_dir {
        skills::copy_tree(bundle, &bundle_dst)?;
    }
    let mut installed_skills = Vec::new();
    for src in &skill_srcs {
        match skills::install_skill_dir(src, &t.skills_root) {
            Ok(n) => installed_skills.push(n),
            Err(e) => {
                for n in &installed_skills {
                    let _ = std::fs::remove_dir_all(t.skills_root.join(n));
                }
                if needs_dir {
                    let _ = std::fs::remove_dir_all(&bundle_dst);
                }
                return Err(e);
            },
        }
    }
    if !m.mcp_servers.is_empty() {
        save_doc(&t.mcp_file, &doc)?;
    }
    Ok((InstallReport { name: m.name.clone(), skills: installed_skills, mcp_servers: servers }, m))
}

/// Install a bundle into the global jcode home and record it.
pub fn install_global(bundle: &Path, source: &str) -> Result<InstallReport, String> {
    let t = InstallTargets::global().ok_or("no jcode home")?;
    if installed().iter().any(|p| p.name == plugin_name(bundle).unwrap_or_default()) {
        return Err("a plugin with that name is already installed".into());
    }
    let (report, m) = install_bundle(bundle, &t)?;
    let entry = json!({
        "description": m.description,
        "version": m.version,
        "source": source,
        "skills": report.skills,
        "mcp_servers": report.mcp_servers,
    });
    write_registry(|p| {
        p.insert(report.name.clone(), entry);
    })?;
    Ok(report)
}

fn plugin_name(bundle: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(bundle.join(MANIFEST)).ok()?;
    serde_json::from_str::<Value>(&raw).ok()?.get("name")?.as_str().map(str::to_string)
}

/// Remove an installed plugin: its skills, MCP entries (mcp.json backed up), bundle copy and
/// registry record.
pub fn uninstall_global(name: &str) -> Result<(), String> {
    let t = InstallTargets::global().ok_or("no jcode home")?;
    let p = installed().into_iter().find(|p| p.name == name).ok_or("not installed")?;
    for s in &p.skills {
        if !skills::valid_name(s) {
            continue;
        }
        for dir in [t.skills_root.join(s), skills::disabled_dir_for(&t.skills_root).join(s)] {
            if dir.is_dir() {
                std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
            }
        }
    }
    if !p.mcp_servers.is_empty() && t.mcp_file.is_file() {
        edit_mcp(&t.mcp_file, |doc| {
            for s in &p.mcp_servers {
                let _ = remove_server(doc, s);
            }
            Ok(())
        })?;
    }
    if skills::valid_name(name) {
        let dir = t.bundles_dir.join(name);
        if dir.is_dir() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    write_registry(|reg| {
        reg.remove(name);
    })
}

/// Find the bundle root inside a folder or git checkout (root or one level down).
pub fn find_bundle(src: &Path) -> Option<PathBuf> {
    if src.join(MANIFEST).is_file() {
        return Some(src.to_path_buf());
    }
    std::fs::read_dir(src).ok()?.flatten().map(|e| e.path()).find(|p| p.join(MANIFEST).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANI: &str = r#"{
        "name": "demo",
        "description": "Demo bundle",
        "version": "1.0.0",
        "skills": ["skills/review"],
        "mcp_servers": { "docs": { "command": "node", "args": ["${PLUGIN_DIR}/server.js"] } }
    }"#;

    #[test]
    fn manifest_parsing_and_validation() {
        let m = parse_manifest(MANI).unwrap();
        assert_eq!(m.name, "demo");
        assert_eq!(m.skills, vec!["skills/review".to_string()]);
        assert!(m.mcp_servers.contains_key("docs"));
        assert!(parse_manifest(r#"{"name":"../x","skills":["a"]}"#).is_err());
        assert!(parse_manifest(r#"{"name":"x","skills":["../../etc"]}"#).is_err());
        assert!(parse_manifest(r#"{"name":"x","skills":["C:/abs"]}"#).is_err());
        assert!(parse_manifest(r#"{"name":"x","mcp_servers":{"s":{"args":[]}}}"#).is_err());
        assert!(parse_manifest(r#"{"name":"x"}"#).is_err());
        assert!(parse_manifest("not json").is_err());
    }

    #[test]
    fn merge_toggle_remove_servers() {
        let mut doc: Value = serde_json::from_str(r#"{"servers":{"a":{"command":"x"}}}"#).unwrap();
        let add: Map<String, Value> =
            serde_json::from_str(r#"{"b":{"command":"${PLUGIN_DIR}/b.exe","env":{"K":"${PLUGIN_DIR}"}}}"#).unwrap();
        let names = merge_servers(&mut doc, &add, Some("C:/p")).unwrap();
        assert_eq!(names, vec!["b".to_string()]);
        let b = &doc["servers"]["b"];
        assert_eq!(b["command"], "C:/p/b.exe");
        assert_eq!(b["env"]["K"], "C:/p");
        assert_eq!(b["enabled"], false, "plugin servers install disabled");
        assert!(!is_enabled(b));
        assert!(is_enabled(&doc["servers"]["a"]));

        // Identical re-merge is fine, a different definition conflicts and changes nothing.
        assert!(merge_servers(&mut doc, &add, Some("C:/p")).is_ok());
        let clash: Map<String, Value> = serde_json::from_str(r#"{"a":{"command":"other"}}"#).unwrap();
        assert!(merge_servers(&mut doc, &clash, None).is_err());
        assert_eq!(doc["servers"]["a"]["command"], "x");

        set_server_enabled(&mut doc, "b", true).unwrap();
        assert!(is_enabled(&doc["servers"]["b"]));
        assert!(doc["servers"]["b"].get("enabled").is_none());
        set_server_enabled(&mut doc, "a", false).unwrap();
        assert!(!is_enabled(&doc["servers"]["a"]));
        remove_server(&mut doc, "a").unwrap();
        assert!(doc["servers"].get("a").is_none());

        // mcpServers layout (Claude style) is honored.
        let mut doc: Value = serde_json::from_str(r#"{"mcpServers":{}}"#).unwrap();
        merge_servers(&mut doc, &add, None).unwrap();
        assert!(doc["mcpServers"].get("b").is_some());
        assert!(doc.get("servers").is_none());
    }

    #[test]
    fn server_spec_parsing() {
        let (n, v) = parse_server_spec(r#"fs npx -y "@scope/server fs" C:\data"#).unwrap();
        assert_eq!(n, "fs");
        assert_eq!(v["command"], "npx");
        assert_eq!(v["args"], json!(["-y", "@scope/server fs", "C:\\data"]));
        let (_, v) = parse_server_spec("remote https://mcp.example.com/mcp").unwrap();
        assert_eq!(v["type"], "http");
        assert!(parse_server_spec("onlyname").is_err());
        assert!(parse_server_spec("bad/name cmd").is_err());
        assert!(parse_server_spec("x \"open").is_err());
    }

    #[test]
    fn install_bundle_copies_skills_and_merges_with_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle = tmp.path().join("bundle");
        std::fs::create_dir_all(bundle.join("skills").join("review")).unwrap();
        std::fs::write(bundle.join(MANIFEST), MANI).unwrap();
        std::fs::write(bundle.join("skills").join("review").join("SKILL.md"), "---\nname: review\ndescription: r\n---\n").unwrap();
        std::fs::write(bundle.join("server.js"), "// never executed").unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mcp = home.join("mcp.json");
        std::fs::write(&mcp, r#"{"servers":{"keep":{"command":"k"}}}"#).unwrap();
        let t = InstallTargets { skills_root: home.join("skills"), mcp_file: mcp.clone(), bundles_dir: home.join(BUNDLES_DIR) };

        let (rep, _) = install_bundle(&bundle, &t).unwrap();
        assert_eq!(rep.skills, vec!["review".to_string()]);
        assert_eq!(rep.mcp_servers, vec!["docs".to_string()]);
        assert!(home.join("skills").join("review").join("SKILL.md").is_file());
        assert!(home.join(BUNDLES_DIR).join("demo").join("server.js").is_file());
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&mcp).unwrap()).unwrap();
        assert_eq!(doc["servers"]["keep"]["command"], "k");
        assert_eq!(doc["servers"]["docs"]["enabled"], false);
        let arg = doc["servers"]["docs"]["args"][0].as_str().unwrap();
        assert!(arg.ends_with("jcode-plus-plugins/demo/server.js"), "{arg}");
        let (pristine, _) = jconfig::backup_paths(&mcp);
        assert_eq!(std::fs::read_to_string(pristine).unwrap(), r#"{"servers":{"keep":{"command":"k"}}}"#);

        // Second install conflicts before touching anything.
        let before = std::fs::read_to_string(&mcp).unwrap();
        assert!(install_bundle(&bundle, &t).is_err());
        assert_eq!(std::fs::read_to_string(&mcp).unwrap(), before);
    }

    #[test]
    fn registry_roundtrip() {
        let reg = r#"{"plugins":{"demo":{"description":"d","version":"1","source":"https://x","skills":["review"],"mcp_servers":["docs"]}}}"#;
        let v = parse_registry(reg);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].skills, vec!["review".to_string()]);
        assert_eq!(v[0].mcp_servers, vec!["docs".to_string()]);
        assert!(parse_registry("garbage").is_empty());
    }
}
