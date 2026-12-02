//! Tokens / Skills / Plugins views: UI glue over `tokens`, `skills`, `plugins` and `jconfig`.
//!
//! The views reuse the sortable `InfoPane` table (keyboard navigation, filter, click, Enter).
//! Their rows are built here from data computed on background threads; the table copies them
//! only when the row generation changes, so idle frames do no work. All file IO, git and
//! config writes run off the UI thread and wake the window when done.
//!
//! Extra keys while one of these views is focused: Ctrl+O opens the selected item's folder,
//! Delete removes the selected MCP server / plugin (press twice), F5 refreshes. Text prompts
//! (new skill name, git URL, MCP server) draw at the bottom of the view.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use winit::event::KeyEvent;
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::WindowId;

use alacritty_terminal::event::Event as TerminalEvent;
use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;

use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::display::{OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::event::{Event, EventProxy, EventType};
use crate::workspace::info_pane::{InfoKind, InfoRow};
use crate::workspace::jconfig::{self, ConfigKey};
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::plugins::{self, InstalledPlugin, McpServer};
use crate::workspace::skills::{self, Skill};
use crate::workspace::theme::StudioPalette;
use crate::workspace::tokens::{self, Findings, Price, SessionReport, fmt_tokens};
use crate::workspace::{Pane, PaneKind, Workspace, WorkspaceInputResult};
use crate::workspace::{chrome, effort_picker, projects, stop_queue, threads};

/// Documented jcode keys shown in the Tokens view, in display order.
pub const CONFIG_KEYS: [ConfigKey; 5] = [
    ConfigKey::CompactionMode,
    ConfigKey::MaxContextTokens,
    ConfigKey::McpTools,
    ConfigKey::McpThreshold,
    ConfigKey::CacheTtl1h,
];

const MAX_PROMPT_CHARS: usize = 1000;
const STATUS_TTL: Duration = Duration::from_secs(10);
const CONFIRM_TTL: Duration = Duration::from_secs(4);
const METER_INTERVAL: Duration = Duration::from_millis(1000);
const TOKENS_REFRESH: Duration = Duration::from_secs(10);
const LISTS_REFRESH: Duration = Duration::from_secs(20);
const SEED_TIMEOUT: Duration = Duration::from_secs(90);
/// Wait after a new jcode pane shows its title before pasting the carry-over text.
const SEED_SETTLE: Duration = Duration::from_millis(2500);
const CARRY_SUMMARY_CHARS: usize = 5000;
const CARRY_PROMPT_CHARS: usize = 300;

pub fn is_ext(kind: InfoKind) -> bool {
    matches!(kind, InfoKind::Tokens | InfoKind::Skills | InfoKind::Plugins)
}

/// Columns and widths for an ext view.
pub fn columns(kind: InfoKind) -> (Vec<&'static str>, Vec<usize>) {
    match kind {
        InfoKind::Tokens => (vec!["Item", "Value", "Details (Enter acts on a row)"], vec![22, 24, 64]),
        InfoKind::Skills => {
            (vec!["Skill", "Scope", "State", "Tokens est.", "Description"], vec![24, 8, 6, 14, 58])
        },
        _ => (vec!["Name", "Kind", "State", "Tools / est.", "Details"], vec![22, 10, 6, 14, 58]),
    }
}

/// Title-row hints for an ext view.
pub fn hints(kind: InfoKind) -> &'static str {
    match kind {
        InfoKind::Tokens => "est. = chars/4  \u{00b7}  Enter act  F5 refresh",
        InfoKind::Skills => "Enter on/off  Ctrl+O open  F5 refresh",
        _ => "Enter on/off  Del remove  Ctrl+O open  F5 refresh",
    }
}

/// Rows for the three views, rebuilt on the UI thread when their data changes.
#[derive(Clone, Debug, Default)]
pub struct ExtRows {
    pub generation: u64,
    pub tokens: Vec<InfoRow>,
    pub skills: Vec<InfoRow>,
    pub plugins: Vec<InfoRow>,
    pub status: String,
}

impl ExtRows {
    pub fn rows(&self, kind: InfoKind) -> &[InfoRow] {
        match kind {
            InfoKind::Tokens => &self.tokens,
            InfoKind::Skills => &self.skills,
            InfoKind::Plugins => &self.plugins,
            _ => &[],
        }
    }
}

/// Context use of a thread: `used` of `budget` tokens (`budget` 0 = unknown).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meter {
    pub used: u64,
    pub budget: u64,
    /// Read from jcode's status line (vs the last recorded call).
    pub live: bool,
}

impl Meter {
    pub fn frac(&self) -> Option<f64> {
        (self.budget > 0).then(|| self.used as f64 / self.budget as f64)
    }

    /// Short status bar label, e.g. `ctx 98.3k/400k 25%`.
    pub fn label(&self) -> String {
        match self.frac() {
            Some(f) => format!(
                "ctx {}/{} {:.0}%",
                fmt_tokens(self.used),
                fmt_tokens(self.budget),
                (f * 100.0).min(999.0)
            ),
            None => format!("ctx {}", fmt_tokens(self.used)),
        }
    }
}

/// Est. per-turn cost of enabled MCP servers (from jcode's schema cache).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct McpCost {
    pub enabled: usize,
    pub tools: usize,
    pub tokens: usize,
    /// Enabled servers with no cached schema yet.
    pub uncached: usize,
}

/// Everything the Tokens view shows, computed on a background thread.
#[derive(Clone, Debug, Default)]
pub struct TokensData {
    pub pane: Option<PaneId>,
    pub session: Option<String>,
    /// Session picked as the newest thread in the project (pane not linked to one yet).
    pub guessed: bool,
    pub report: Option<SessionReport>,
    pub price: Option<Price>,
    /// Instruction files (AGENTS.md / CLAUDE.md) with est. tokens.
    pub instructions: Vec<(PathBuf, usize)>,
    pub config: Vec<(ConfigKey, Option<String>)>,
    /// (enabled skills, est. listing tokens)
    pub skills_listed: (usize, usize),
    pub mcp: McpCost,
}

impl TokensData {
    fn config_value(&self, key: ConfigKey) -> Option<&str> {
        self.config.iter().find(|(k, _)| *k == key).and_then(|(_, v)| v.as_deref())
    }
}

#[derive(Debug, Default)]
struct Shared {
    generation: u64,
    tokens: Option<TokensData>,
    skills: Option<Vec<Skill>>,
    servers: Option<(Vec<McpServer>, Vec<String>)>,
    plugins: Option<Vec<InstalledPlugin>>,
    messages: Vec<String>,
    tokens_stale: bool,
    running: Vec<&'static str>,
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    NewSkill,
    SkillGit,
    PluginGit,
    AddServer,
}

impl PromptKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::NewSkill => "New skill name",
            Self::SkillGit => "Install skills from git URL",
            Self::PluginGit => "Install plugin from git URL",
            Self::AddServer => "Add MCP server: name command args, or name https://url",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::NewSkill => "e.g. release-notes",
            Self::SkillGit | Self::PluginGit => "https://github.com/owner/repo.git",
            Self::AddServer => "docs npx -y @example/docs-mcp",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub kind: PromptKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptStep {
    Edited,
    Submit,
    Cancel,
    Ignored,
}

/// Edit a prompt with one key press. `paste` is only called for Ctrl+V / Shift+Insert.
pub fn prompt_key(
    p: &mut Prompt,
    key: &Key,
    mods: ModifiersState,
    paste: impl FnOnce() -> Option<String>,
) -> PromptStep {
    let push = |p: &mut Prompt, s: &str| {
        for c in s.chars().filter(|c| !c.is_control()) {
            if p.text.chars().count() >= MAX_PROMPT_CHARS {
                break;
            }
            p.text.push(c);
        }
    };
    match key {
        Key::Named(NamedKey::Enter) => PromptStep::Submit,
        Key::Named(NamedKey::Escape) => PromptStep::Cancel,
        Key::Named(NamedKey::Backspace) => {
            if mods.control_key() {
                p.text.clear();
            } else {
                p.text.pop();
            }
            PromptStep::Edited
        },
        Key::Named(NamedKey::Space) => {
            push(p, " ");
            PromptStep::Edited
        },
        Key::Named(NamedKey::Insert) if mods.shift_key() => {
            if let Some(t) = paste() {
                push(p, t.trim());
            }
            PromptStep::Edited
        },
        Key::Character(c) if mods.control_key() && c.eq_ignore_ascii_case("v") => {
            if let Some(t) = paste() {
                push(p, t.trim());
            }
            PromptStep::Edited
        },
        Key::Character(c) if !mods.control_key() && !mods.alt_key() => {
            push(p, c.as_str());
            PromptStep::Edited
        },
        _ => PromptStep::Ignored,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickFor {
    Skills,
    Plugin,
}

#[derive(Debug)]
struct Seed {
    pane: PaneId,
    text: String,
    since: Instant,
    title_seen: Option<Instant>,
}

/// Window-level state of the ext views.
#[derive(Default)]
pub struct ExtState {
    shared: Arc<Mutex<Shared>>,
    seen_gen: u64,
    rows: Arc<ExtRows>,
    dirty: bool,
    /// Last focused terminal pane (the thread the Tokens view reports on).
    target: Option<PaneId>,
    tokens: Option<TokensData>,
    skills: Vec<Skill>,
    servers: Vec<McpServer>,
    server_errors: Vec<String>,
    plugins: Vec<InstalledPlugin>,
    running: Vec<&'static str>,
    status: Option<(String, Instant)>,
    prompt: Option<Prompt>,
    pick: Option<(PickFor, projects::PickSlot)>,
    confirm: Option<(String, Instant)>,
    seed: Option<Seed>,
    meter: Option<Meter>,
    meter_at: Option<Instant>,
    effort_seen: Option<&'static str>,
    last_tokens: Option<Instant>,
    last_lists: Option<Instant>,
}

impl ExtState {
    pub fn rows(&self) -> Arc<ExtRows> {
        self.rows.clone()
    }

    pub fn meter(&self) -> Option<Meter> {
        self.meter
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
        self.dirty = true;
    }

    /// Run `f` on a background thread unless a job with the same name is running.
    fn spawn_job(
        &mut self,
        name: &'static str,
        wake: Option<EventProxy>,
        f: impl FnOnce(&Mutex<Shared>) + Send + 'static,
    ) -> bool {
        {
            let mut s = lock(&self.shared);
            if s.running.contains(&name) {
                return false;
            }
            s.running.push(name);
            self.running = s.running.clone();
        }
        self.dirty = true;
        let sh = self.shared.clone();
        let spawned = std::thread::Builder::new().name(format!("jcode-plus-{name}")).spawn(move || {
            f(&sh);
            {
                let mut s = lock(&sh);
                s.running.retain(|n| *n != name);
                s.generation += 1;
            }
            jconfig::bump();
            if let Some(w) = wake {
                w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
            }
        });
        if spawned.is_err() {
            lock(&self.shared).running.retain(|n| *n != name);
            return false;
        }
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Background work
// ---------------------------------------------------------------------------------------------

fn global_skills_root() -> Option<PathBuf> {
    jconfig::jcode_home().map(|h| h.join("skills"))
}

fn mcp_cost(servers: &[McpServer]) -> McpCost {
    let mut c = McpCost::default();
    for s in servers.iter().filter(|s| s.enabled) {
        c.enabled += 1;
        match s.cached_tools {
            Some((n, t)) => {
                c.tools += n;
                c.tokens += t;
            },
            None => c.uncached += 1,
        }
    }
    c
}

fn compute_tokens(pane: Option<PaneId>, session: Option<String>, guessed: bool, project: Option<PathBuf>) -> TokensData {
    let home = jconfig::jcode_home();
    let report = match (&session, &home) {
        (Some(id), Some(h)) => tokens::read_report(&h.join("sessions").join(format!("{id}.json"))),
        _ => None,
    };
    let price = report
        .as_ref()
        .and_then(|r| r.model.clone())
        .and_then(|m| tokens::load_pricing().and_then(|p| tokens::price_for(&p, &m)));
    let instructions = tokens::instruction_files(project.as_deref())
        .into_iter()
        .map(|p| {
            let len = std::fs::metadata(&p).map_or(0, |m| m.len() as usize);
            (p, tokens::estimate_tokens(len))
        })
        .collect();
    let raw = jconfig::config_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let config = CONFIG_KEYS.iter().map(|k| (*k, jconfig::get_key(&raw, *k))).collect();
    let all_skills = skills::scan(&skills::roots(project.as_deref()));
    let enabled: Vec<&Skill> = all_skills.iter().filter(|s| s.enabled).collect();
    let skills_listed = (enabled.len(), enabled.iter().map(|s| s.listing_tokens).sum());
    let (servers, _) = plugins::list_servers(project.as_deref());
    TokensData {
        pane,
        session,
        guessed,
        report,
        price,
        instructions,
        config,
        skills_listed,
        mcp: mcp_cost(&servers),
    }
}

fn reload_lists(sh: &Mutex<Shared>, project: Option<&Path>) {
    let skills = skills::scan(&skills::roots(project));
    let servers = plugins::list_servers(project);
    let installed = plugins::installed();
    let mut s = lock(sh);
    s.skills = Some(skills);
    s.servers = Some(servers);
    s.plugins = Some(installed);
}

fn push_msg(sh: &Mutex<Shared>, msg: String) {
    let mut s = lock(sh);
    s.messages.push(msg);
    s.tokens_stale = true;
}

fn install_skills_from(src: &Path) -> String {
    let Some(root) = global_skills_root() else { return "No jcode home folder".into() };
    let dirs = skills::find_skill_dirs(src);
    if dirs.is_empty() {
        return "No SKILL.md found (looked in the folder, skills/*, and */)".into();
    }
    let mut ok = Vec::new();
    let mut errs = Vec::new();
    for d in dirs {
        match skills::install_skill_dir(&d, &root) {
            Ok(n) => ok.push(n),
            Err(e) => errs.push(e),
        }
    }
    let mut msg = if ok.is_empty() {
        "No skills installed".to_string()
    } else {
        format!("Installed {} skill(s): {}. Review them before use", ok.len(), ok.join(", "))
    };
    if !errs.is_empty() {
        msg.push_str(&format!(" ({})", errs.join("; ")));
    }
    msg
}

fn install_plugin_from(src: &Path, source: &str) -> String {
    let Some(bundle) = plugins::find_bundle(src) else {
        return format!("No {} found in that folder", plugins::MANIFEST);
    };
    match plugins::install_global(&bundle, source) {
        Ok(r) => format!(
            "Installed plugin {}: {} skill(s), {} MCP server(s) added disabled. Enable them here",
            r.name,
            r.skills.len(),
            r.mcp_servers.len()
        ),
        Err(e) => format!("Plugin not installed: {e}"),
    }
}

/// Open a folder, or reveal a file, in the system file manager (never blocks the UI).
fn open_path(path: PathBuf) {
    let _ = std::thread::Builder::new().name("jcode-plus-open".into()).spawn(move || {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut cmd = std::process::Command::new("explorer.exe");
            if path.is_file() {
                cmd.raw_arg(format!("/select,\"{}\"", path.display()));
            } else {
                cmd.raw_arg(format!("\"{}\"", path.display()));
            }
            let _ = cmd.spawn();
        }
        #[cfg(not(windows))]
        {
            let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
        }
    });
}

fn clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        use copypasta::ClipboardProvider;
        let mut c = copypasta::ClipboardContext::new().ok()?;
        c.get_contents().ok()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn clipboard_set(text: &str) {
    #[cfg(windows)]
    {
        use copypasta::ClipboardProvider;
        if let Ok(mut c) = copypasta::ClipboardContext::new() {
            let _ = c.set_contents(text.to_owned());
        }
    }
    #[cfg(not(windows))]
    let _ = text;
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (tested)
// ---------------------------------------------------------------------------------------------

fn one_line(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        flat.chars().take(max).collect::<String>() + "..."
    } else {
        flat
    }
}

/// Carry-over message for a fresh thread: jcode's compaction summary (when the thread was
/// compacted) and the latest user requests. One line, since it is pasted into jcode's input.
pub fn carry_text(id: &str, f: &Findings) -> String {
    let mut s = format!("Continuing from jcode thread {id}. ");
    if let Some(sum) = f.compaction_summary.as_deref().filter(|s| !s.trim().is_empty()) {
        s.push_str("Summary so far: ");
        s.push_str(&one_line(sum, CARRY_SUMMARY_CHARS));
        s.push(' ');
    }
    let prompts: Vec<String> = f
        .recent_prompts
        .iter()
        .rev()
        .take(5)
        .rev()
        .map(|p| one_line(p, CARRY_PROMPT_CHARS))
        .filter(|p| !p.is_empty())
        .collect();
    if !prompts.is_empty() {
        s.push_str("Recent requests: ");
        s.push_str(&prompts.join(" | "));
        s.push_str(". ");
    }
    s.push_str("Check the current state of the files, then continue from here.");
    s
}

/// Text pasted into a terminal app without pressing Enter (bracketed when supported).
pub fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut out = Vec::with_capacity(clean.len() + 12);
    if mode.contains(TermMode::BRACKETED_PASTE) {
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
    } else {
        out.extend_from_slice(clean.as_bytes());
    }
    out
}

/// A slash command typed into jcode followed by Enter.
pub fn command_bytes(cmd: &str, mode: TermMode) -> Vec<u8> {
    let mut out = cmd.as_bytes().to_vec();
    out.extend_from_slice(stop_queue::enter_bytes(mode));
    out
}

/// Next effort level for `provider` after `current`.
pub fn next_effort(provider: Option<&str>, current: Option<&str>) -> Option<&'static str> {
    let levels: Vec<&'static str> = effort_picker::levels_for(provider).map(|(id, _)| *id).collect();
    let idx = current.and_then(|c| levels.iter().position(|l| *l == c));
    match idx {
        Some(i) => levels.get((i + 1) % levels.len()).copied(),
        None => levels.first().copied(),
    }
}

/// jcode's `used/budget` indicator anywhere on the visible screen (bottom up).
pub(crate) fn screen_usage<T>(term: &alacritty_terminal::term::Term<T>) -> Option<(u64, u64)> {
    let grid = term.grid();
    let lines = grid.screen_lines();
    let cols = grid.columns();
    let mut buf = String::with_capacity(cols);
    for l in (0..lines).rev() {
        let row = &grid[Line(l as i32)];
        if !(0..cols).any(|c| row[Column(c)].c == '/') {
            continue;
        }
        buf.clear();
        buf.extend((0..cols).map(|c| row[Column(c)].c));
        if let Some(u) = tokens::parse_status_usage(&buf) {
            return Some(u);
        }
    }
    None
}

fn row(cells: Vec<String>, payload: Option<String>) -> InfoRow {
    InfoRow { cells, sort_keys: Vec::new(), payload }
}

fn header(title: &str, width: usize) -> InfoRow {
    let mut cells = vec![title.to_string()];
    cells.resize(width, String::new());
    row(cells, None)
}

fn config_label(key: ConfigKey) -> (&'static str, &'static str) {
    match key {
        ConfigKey::CompactionMode => (
            "Compaction mode",
            "reactive / proactive / semantic. Live thread: /compact mode <mode>",
        ),
        ConfigKey::MaxContextTokens => ("Context budget", "max_context_tokens that compaction works against"),
        ConfigKey::McpTools => (
            "MCP tool loading",
            "deferred sends MCP tool schemas only when needed. auto switches at the threshold",
        ),
        ConfigKey::McpThreshold => ("MCP auto threshold", "Est. schema tokens where auto switches to deferred"),
        ConfigKey::CacheTtl1h => ("Prompt cache 1h", "Anthropic cache TTL 1h instead of 5m. Live thread: /cache 1h"),
    }
}

/// Tokens view rows. `meter` is the live context of the target pane when known.
pub fn tokens_rows(data: Option<&TokensData>, meter: Option<Meter>, effort: Option<&str>) -> Vec<InfoRow> {
    let mut out = Vec::new();
    let s = |v: &str| v.to_string();
    out.push(header("THREAD", 3));
    let report = data.and_then(|d| d.report.as_ref());
    match (data, report) {
        (None, _) => out.push(row(vec![s("Thread"), s("loading"), s("Reading the session files")], None)),
        (Some(d), None) => {
            let why = if d.pane.is_none() {
                "Focus a jcode tab, then open Tokens again (Ctrl+Shift+O)"
            } else if d.session.is_none() {
                "This tab is not linked to a jcode thread yet (send a message first)"
            } else {
                "No recorded usage in this thread yet"
            };
            out.push(row(vec![s("Thread"), s("-"), s(why)], None));
        },
        (Some(d), Some(r)) => {
            let short = threads::thread_summary(&r.id).unwrap_or_else(|| r.id.clone());
            let link = if d.guessed { "newest thread in this project" } else { "linked to this tab" };
            out.push(row(vec![s("Thread"), one_line(&short, 24), format!("{} ({link})", r.id)], None));
        },
    }
    let budget = data
        .and_then(|d| d.config_value(ConfigKey::MaxContextTokens))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let ctx = meter.or_else(|| {
        report.and_then(|r| r.totals.last).map(|u| Meter { used: u.context(), budget, live: false })
    });
    if let Some(m) = ctx {
        let value = if m.budget > 0 {
            format!("{} / {}", fmt_tokens(m.used), fmt_tokens(m.budget))
        } else {
            fmt_tokens(m.used)
        };
        let src = if m.live { "jcode status line" } else { "prompt tokens of the last recorded call" };
        let detail = match m.frac() {
            Some(f) => format!("{} {:.0}%  {src}", tokens::text_meter(f, 20), f * 100.0),
            None => s(src),
        };
        out.push(row(vec![s("Context now"), value, detail], None));
    }
    if let Some(r) = report {
        let t = &r.totals;
        let scope = if r.truncated {
            format!("recent tail of a {:.1} MB thread", r.file_len as f64 / 1_048_576.0)
        } else {
            s("whole thread")
        };
        out.push(row(
            vec![
                s("Recorded usage"),
                format!("{} calls", t.calls),
                format!("in {}  out {}  ({scope})", fmt_tokens(t.input), fmt_tokens(t.output)),
            ],
            None,
        ));
        if let Some(hit) = t.cache_hit_rate() {
            out.push(row(
                vec![
                    s("Prompt cache"),
                    format!("{:.0}% hit", hit * 100.0),
                    format!("read {}  write {}", fmt_tokens(t.cache_read), fmt_tokens(t.cache_write)),
                ],
                None,
            ));
        }
        out.push(row(vec![s("Peak context"), fmt_tokens(t.peak_context), s("Largest prompt sent in the scanned calls")], None));
        if let (Some(p), Some(model)) = (data.and_then(|d| d.price), r.model.as_deref()) {
            out.push(row(
                vec![
                    s("Cost (approx.)"),
                    format!("${:.2}", tokens::cost_usd(t, &p)),
                    format!("models.dev prices for {model} x recorded usage"),
                ],
                None,
            ));
        }
    }

    out.push(header("OPTIMIZE", 3));
    let has_thread = report.is_some();
    out.push(row(
        vec![s("Compact now"), s("/compact"), s("jcode summarizes older turns into a short summary")],
        Some(s("ext:compact")),
    ));
    if has_thread {
        out.push(row(
            vec![
                s("New thread + summary"),
                s("carry over"),
                s("Opens a fresh tab and pastes this thread's summary (review, then Enter)"),
            ],
            Some(s("ext:carry")),
        ));
    }
    let mut any_finding = false;
    if let Some(r) = report {
        let f = &r.findings;
        for (tool, est) in f.big_tool_outputs.iter().take(5) {
            any_finding = true;
            out.push(row(
                vec![
                    s("Big tool output"),
                    format!("{tool} ~{} est.", fmt_tokens(*est as u64)),
                    s("Stays in context until compaction. Ask for narrower output (head, grep, ranges)"),
                ],
                Some(s("ext:compact")),
            ));
        }
        for (file, times, est) in f.repeated_reads.iter().take(5) {
            any_finding = true;
            let name = Path::new(file).file_name().map_or_else(|| file.clone(), |n| n.to_string_lossy().into_owned());
            out.push(row(
                vec![
                    s("Repeated reads"),
                    format!("{} x{times}", one_line(&name, 16)),
                    format!("~{} est. re-read. Point jcode at line ranges instead", fmt_tokens(*est as u64)),
                ],
                None,
            ));
        }
        for est in f.big_pastes.iter().take(3) {
            any_finding = true;
            out.push(row(
                vec![
                    s("Big paste"),
                    format!("~{} est.", fmt_tokens(*est as u64)),
                    s("Pasted text is resent every turn. Save it to a file and reference the path"),
                ],
                None,
            ));
        }
    }
    if has_thread && !any_finding {
        out.push(row(vec![s("Findings"), s("none"), s("No large tool outputs, repeated reads or pastes in the scanned calls")], None));
    }
    if let Some(d) = data {
        for (path, est) in &d.instructions {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let note = if *est >= tokens::BIG_INSTRUCTIONS_TOKENS {
                "Large: sent with every turn. Enter opens it to trim"
            } else {
                "Sent with every turn. Enter opens it"
            };
            out.push(row(
                vec![s("Instructions"), format!("{name} ~{} est.", fmt_tokens(*est as u64)), s(note)],
                Some(format!("ext:open:{}", path.display())),
            ));
        }
        let (n, est) = d.skills_listed;
        out.push(row(
            vec![
                s("Skills listing"),
                format!("{n} on ~{} est.", fmt_tokens(est as u64)),
                s("Names + descriptions listed each turn. Enter: Skills view"),
            ],
            Some(s("ext:view:skills")),
        ));
        let m = d.mcp;
        let value = if m.uncached > 0 {
            format!("{} on ~{}+ est.", m.enabled, fmt_tokens(m.tokens as u64))
        } else {
            format!("{} on ~{} est.", m.enabled, fmt_tokens(m.tokens as u64))
        };
        out.push(row(
            vec![s("MCP tool schemas"), value, format!("{} tools. Enter: Plugins view. Deferred loading cuts this", m.tools)],
            Some(s("ext:view:plugins")),
        ));
    }

    out.push(header("SETTINGS (config.toml, backed up, new threads)", 3));
    if let Some(d) = data {
        for key in CONFIG_KEYS {
            let (label, desc) = config_label(key);
            let value = d.config_value(key).map_or_else(|| s("default"), str::to_string);
            out.push(row(vec![s(label), value, format!("Enter cycles. {desc}")], Some(format!("ext:cfg:{}", key.id()))));
        }
    }
    out.push(row(
        vec![
            s("Reasoning effort"),
            s(effort_picker::label_for(effort)),
            s("Enter cycles and sends /effort to the thread. Lower effort uses fewer tokens"),
        ],
        Some(s("ext:effort")),
    ));
    out
}

pub fn skills_rows(list: &[Skill]) -> Vec<InfoRow> {
    let s = |v: &str| v.to_string();
    let mut out = vec![
        row(vec![s("+ New skill"), s("global"), s(""), s(""), s("Create ~/.jcode/skills/<name>/SKILL.md from a template")], Some(s("ext:skill:new"))),
        row(vec![s("+ Install from git"), s("global"), s(""), s(""), s("Shallow clone (no hooks, nothing run), copy SKILL.md folders")], Some(s("ext:skill:git"))),
        row(vec![s("+ Install from folder"), s("global"), s(""), s(""), s("Copy skill folders from a local folder")], Some(s("ext:skill:folder"))),
    ];
    if let Some(root) = global_skills_root() {
        out.push(row(vec![s("Open skills folder"), s("global"), s(""), s(""), root.display().to_string()], Some(format!("ext:open:{}", root.display()))));
    }
    let on = list.iter().filter(|k| k.enabled).count();
    let listed: usize = list.iter().filter(|k| k.enabled).map(|k| k.listing_tokens).sum();
    out.push(header(&format!("SKILLS  {on} on, ~{} est. listed per turn", fmt_tokens(listed as u64)), 5));
    if list.is_empty() {
        out.push(row(vec![s("No skills yet"), s(""), s(""), s(""), s("jcode loads ~/.jcode/skills, .jcode/skills, .claude/skills, .agents/skills")], None));
    }
    for k in list {
        let desc = if k.has_frontmatter {
            one_line(&k.description, 200)
        } else {
            format!("(no frontmatter) {}", one_line(&k.description, 180))
        };
        out.push(row(
            vec![
                k.name.clone(),
                s(k.scope.label()),
                s(if k.enabled { "on" } else { "off" }),
                format!("{} / {}", fmt_tokens(k.listing_tokens as u64), fmt_tokens(k.body_tokens as u64)),
                desc,
            ],
            Some(format!("ext:skill:toggle:{}", k.dir.display())),
        ));
    }
    out
}

pub fn plugins_rows(servers: &[McpServer], errors: &[String], installed: &[InstalledPlugin]) -> Vec<InfoRow> {
    let s = |v: &str| v.to_string();
    let mut out = vec![
        row(vec![s("+ Add MCP server"), s("mcp"), s(""), s(""), s("Adds to ~/.jcode/mcp.json (backed up). New threads start it")], Some(s("ext:mcp:add"))),
        row(vec![s("+ Plugin from git"), s("plugin"), s(""), s(""), format!("Repo with {}: skills + MCP servers, servers added off", plugins::MANIFEST)], Some(s("ext:plug:git"))),
        row(vec![s("+ Plugin from folder"), s("plugin"), s(""), s(""), format!("Local folder with {}", plugins::MANIFEST)], Some(s("ext:plug:folder"))),
    ];
    if let Some(p) = plugins::global_mcp_path() {
        out.push(row(vec![s("Open mcp.json"), s("file"), s(""), s(""), p.display().to_string()], Some(format!("ext:open:{}", p.display()))));
    }
    let cost = mcp_cost(servers);
    out.push(header(&format!("MCP SERVERS  {} on, ~{} est. schema tokens", cost.enabled, fmt_tokens(cost.tokens as u64)), 5));
    if servers.is_empty() {
        out.push(row(vec![s("No MCP servers"), s(""), s(""), s(""), s("Add one above or install a plugin")], None));
    }
    for e in errors {
        out.push(row(vec![s("mcp.json error"), s(""), s(""), s(""), one_line(e, 200)], None));
    }
    for v in servers {
        let tools = match v.cached_tools {
            Some((n, t)) => format!("{n} / ~{}", fmt_tokens(t as u64)),
            None => s("not cached"),
        };
        out.push(row(
            vec![
                v.name.clone(),
                v.transport.clone(),
                s(if v.enabled { "on" } else { "off" }),
                tools,
                format!("{}: {}", v.scope, one_line(&v.summary, 160)),
            ],
            Some(format!("ext:mcp:toggle:{}|{}", v.file.display(), v.name)),
        ));
    }
    out.push(header("PLUGINS", 5));
    if installed.is_empty() {
        out.push(row(vec![s("None installed"), s(""), s(""), s(""), format!("A plugin is a folder or repo with {}", plugins::MANIFEST)], None));
    }
    for p in installed {
        out.push(row(
            vec![
                p.name.clone(),
                s("plugin"),
                p.version.clone().unwrap_or_default(),
                format!("{} skill, {} srv", p.skills.len(), p.mcp_servers.len()),
                format!("{}  ({})", one_line(&p.description, 120), one_line(&p.source, 60)),
            ],
            Some(format!("ext:plug:info:{}", p.name)),
        ));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Workspace glue
// ---------------------------------------------------------------------------------------------

impl Workspace {
    fn ext_wake(&self) -> Option<EventProxy> {
        self.panes.values().find_map(|p| match &p.kind {
            PaneKind::Terminal(tp) => Some(tp.event_proxy.clone()),
            PaneKind::Info(_) => None,
        })
    }

    fn ext_focused_kind(&self) -> Option<InfoKind> {
        match self.active_pane().map(|p| &p.kind) {
            Some(PaneKind::Info(i)) if is_ext(i.kind) => Some(i.kind),
            _ => None,
        }
    }

    fn ext_selected_payload(&self) -> Option<String> {
        match self.active_pane().map(|p| &p.kind) {
            Some(PaneKind::Info(i)) => i.selected_payload().map(str::to_string),
            _ => None,
        }
    }

    /// Remember the focused terminal pane as the Tokens target.
    fn ext_note_target(&mut self) {
        let id = self.active_pane_id();
        if self.panes.get(&id).is_some_and(Pane::is_terminal) {
            self.ext.target = Some(id);
        } else if self.ext.target.is_some_and(|t| !self.panes.contains_key(&t)) {
            self.ext.target = self.panes.iter().find(|(_, p)| p.is_terminal()).map(|(id, _)| *id);
        }
    }

    /// Open (or focus) the Tokens, Skills or Plugins view and refresh its data.
    pub fn open_ext_view(&mut self, kind: InfoKind) {
        self.ext_note_target();
        let snap = self.info_snapshot();
        self.open_or_focus_info_tab(kind, &snap);
        self.ext_refresh(kind);
    }

    fn ext_refresh(&mut self, kind: InfoKind) {
        let wake = self.ext_wake();
        if kind == InfoKind::Tokens {
            let pane = self.ext.target;
            let linked = pane.and_then(threads::pane_thread);
            let project_dir = self.project_dir();
            let (session, guessed) = match linked {
                Some(id) => (Some(id), false),
                None if pane.is_some() => {
                    let newest = project_dir.as_deref().and_then(|p| threads::threads_for_project(p).into_iter().next());
                    (newest.map(|t| t.id), true)
                },
                None => (None, false),
            };
            let project = session
                .as_deref()
                .and_then(threads::thread)
                .and_then(|t| t.working_dir)
                .or(project_dir);
            if self.ext.spawn_job("tokens", wake, move |sh| {
                let data = compute_tokens(pane, session, guessed, project);
                lock(sh).tokens = Some(data);
            }) {
                self.ext.last_tokens = Some(Instant::now());
            }
        } else {
            let project = self.project_dir();
            if self.ext.spawn_job("lists", wake, move |sh| reload_lists(sh, project.as_deref())) {
                self.ext.last_lists = Some(Instant::now());
            }
        }
    }

    /// Per-frame poll (cheap when no ext view is open): pulls background results, delivers
    /// folder picks and carry-over pastes, updates the context meter, rebuilds rows if needed.
    pub fn ext_poll(&mut self) {
        self.ext_note_target();
        let focused = self.ext_focused_kind();
        if focused.is_none() && self.ext.prompt.take().is_some() {
            self.ext.dirty = true;
        }

        // Background results.
        let mut stale = false;
        {
            let mut s = lock(&self.ext.shared);
            if s.generation != self.ext.seen_gen {
                self.ext.seen_gen = s.generation;
                if let Some(t) = s.tokens.take() {
                    self.ext.tokens = Some(t);
                }
                if let Some(v) = s.skills.take() {
                    self.ext.skills = v;
                }
                if let Some((v, e)) = s.servers.take() {
                    self.ext.servers = v;
                    self.ext.server_errors = e;
                }
                if let Some(p) = s.plugins.take() {
                    self.ext.plugins = p;
                }
                if let Some(m) = s.messages.drain(..).last() {
                    self.ext.status = Some((m, Instant::now()));
                }
                stale = std::mem::take(&mut s.tokens_stale);
                self.ext.running = s.running.clone();
                self.ext.dirty = true;
            }
        }

        // Folder picker result.
        if let Some((purpose, slot)) = &self.ext.pick {
            let done = slot.lock().ok().and_then(|mut s| s.take());
            if let Some(picked) = done {
                let purpose = *purpose;
                self.ext.pick = None;
                if let Some(dir) = picked {
                    let wake = self.ext_wake();
                    let project = self.project_dir();
                    let name = if purpose == PickFor::Skills { "skill-install" } else { "plugin-install" };
                    self.ext.spawn_job(name, wake, move |sh| {
                        let msg = match purpose {
                            PickFor::Skills => install_skills_from(&dir),
                            PickFor::Plugin => install_plugin_from(&dir, &dir.display().to_string()),
                        };
                        push_msg(sh, msg);
                        reload_lists(sh, project.as_deref());
                    });
                }
            }
        }

        self.ext_poll_seed();

        // Live context meter of the target pane (rate limited, only for the status bar or the
        // Tokens view).
        let wants_meter = self.profile.show_status_bar || focused == Some(InfoKind::Tokens);
        if wants_meter && self.ext.meter_at.is_none_or(|t| t.elapsed() >= METER_INTERVAL) {
            self.ext.meter_at = Some(Instant::now());
            let live = self.ext.target.and_then(|id| match self.panes.get(&id).map(|p| &p.kind) {
                Some(PaneKind::Terminal(tp)) => tp.terminal.try_lock_unfair().and_then(|t| screen_usage(&t)),
                _ => None,
            });
            let meter = live.map(|(used, budget)| Meter { used, budget, live: true }).or_else(|| {
                let d = self.ext.tokens.as_ref().filter(|d| d.pane.is_some() && d.pane == self.ext.target)?;
                let used = d.report.as_ref()?.totals.last?.context();
                let budget = d.config_value(ConfigKey::MaxContextTokens).and_then(|v| v.parse().ok()).unwrap_or(0);
                Some(Meter { used, budget, live: false })
            });
            if meter != self.ext.meter {
                self.ext.meter = meter;
                self.ext.dirty = true;
            }
        }

        // Expire transient messages.
        if self.ext.status.as_ref().is_some_and(|(_, t)| t.elapsed() > STATUS_TTL) {
            self.ext.status = None;
            self.ext.dirty = true;
        }
        if self.ext.confirm.as_ref().is_some_and(|(_, t)| t.elapsed() > CONFIRM_TTL) {
            self.ext.confirm = None;
        }

        // Auto refresh of visible views.
        let mut visible = [false; 3];
        for (id, _) in &self.last_pane_rects {
            if let Some(PaneKind::Info(i)) = self.panes.get(id).map(|p| &p.kind) {
                match i.kind {
                    InfoKind::Tokens => visible[0] = true,
                    InfoKind::Skills => visible[1] = true,
                    InfoKind::Plugins => visible[2] = true,
                    _ => {},
                }
            }
        }
        if visible[0] {
            let retarget = self.ext.tokens.as_ref().is_some_and(|d| d.pane != self.ext.target);
            if stale || retarget || self.ext.last_tokens.is_none_or(|t| t.elapsed() >= TOKENS_REFRESH) {
                self.ext_refresh(InfoKind::Tokens);
            }
        }
        if (visible[1] || visible[2]) && self.ext.last_lists.is_none_or(|t| t.elapsed() >= LISTS_REFRESH) {
            self.ext_refresh(InfoKind::Skills);
        }

        let provider = self.spawn_defaults.provider.clone();
        let effort = effort_picker::current_effort(self.model_picker.effort.picked, provider.as_deref());
        if effort != self.ext.effort_seen {
            self.ext.effort_seen = effort;
            self.ext.dirty = true;
        }

        if std::mem::take(&mut self.ext.dirty) {
            let e = &self.ext;
            let status = match (&e.status, e.running.first()) {
                (Some((m, _)), _) => m.clone(),
                (None, Some(job)) => format!("Working: {job}"),
                _ => String::new(),
            };
            let meter = e.meter.filter(|_| e.tokens.as_ref().is_some_and(|d| d.pane == e.target));
            self.ext.rows = Arc::new(ExtRows {
                generation: e.rows.generation + 1,
                tokens: tokens_rows(e.tokens.as_ref(), meter, effort),
                skills: skills_rows(&e.skills),
                plugins: plugins_rows(&e.servers, &e.server_errors, &e.plugins),
                status,
            });
        }
    }

    /// Paste the carry-over text into the new jcode pane once it is up.
    fn ext_poll_seed(&mut self) {
        let Some(seed) = self.ext.seed.as_mut() else { return };
        let Some(PaneKind::Terminal(tp)) = self.panes.get(&seed.pane).map(|p| &p.kind) else {
            self.ext.seed = None;
            return;
        };
        if seed.since.elapsed() > SEED_TIMEOUT {
            self.ext.seed = None;
            self.ext.set_status("New thread did not become ready. The summary is on the clipboard");
            return;
        }
        let Some(term) = tp.terminal.try_lock_unfair() else { return };
        let title = term.title().unwrap_or("").to_string();
        let mode = *term.mode();
        drop(term);
        let idle = stop_queue::parse_title(&title) == stop_queue::TitleState::Idle;
        if !idle && !title.to_ascii_lowercase().contains("jcode") {
            return;
        }
        let first = seed.title_seen.is_none();
        let seen = *seed.title_seen.get_or_insert_with(Instant::now);
        if !idle && seen.elapsed() < SEED_SETTLE {
            if first {
                // No frames arrive while jcode sits idle: wake once after the settle delay.
                if let Some(w) = Some(tp.event_proxy.clone()) {
                    let _ = std::thread::Builder::new().name("jcode-plus-seed".into()).spawn(move || {
                        std::thread::sleep(SEED_SETTLE + Duration::from_millis(200));
                        w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
                    });
                }
            }
            return;
        }
        let bytes = paste_bytes(&seed.text, mode);
        let _ = tp.notifier.0.send(Msg::Input(bytes.into()));
        self.ext.seed = None;
        self.ext.set_status("Summary pasted into the new thread. Review it, then press Enter there");
    }

    /// Send `/compact` to a jcode pane. Returns false (with a status) when it cannot.
    fn ext_compact_pane(&mut self, id: Option<PaneId>) -> bool {
        let Some(id) = id else {
            self.ext.set_status("No jcode tab to compact. Focus one first");
            return false;
        };
        let Some(pane) = self.panes.get(&id) else { return false };
        if pane.is_busy() {
            self.ext.set_status("jcode is working. Compact when the turn ends (or Stop first)");
            return false;
        }
        let PaneKind::Terminal(tp) = &pane.kind else { return false };
        let mode = *tp.terminal.lock().mode();
        let _ = tp.notifier.0.send(Msg::Input(command_bytes("/compact", mode).into()));
        self.ext.set_status("Sent /compact. jcode is summarizing older turns");
        self.ext.last_tokens = Some(Instant::now() - TOKENS_REFRESH + Duration::from_secs(4));
        true
    }

    /// Keybind: compact the focused jcode pane (or the Tokens view's thread).
    pub fn ext_compact_focused(&mut self) -> bool {
        self.ext_note_target();
        let id = self.active_pane_id();
        let target = if self.panes.get(&id).is_some_and(Pane::is_terminal) { Some(id) } else { self.ext.target };
        self.ext_compact_pane(target)
    }

    fn ext_carry(&mut self, config: &Rc<UiConfig>, size: &SizeInfo, window_id: WindowId, proxy: &EventLoopProxy<Event>) {
        let Some(report) = self.ext.tokens.as_ref().and_then(|d| d.report.as_ref()) else {
            self.ext.set_status("No thread data yet");
            return;
        };
        let text = carry_text(&report.id, &report.findings);
        let cwd = threads::thread(&report.id).and_then(|t| t.working_dir).filter(|p| p.is_dir());
        let mut opts = self.spawn_defaults.clone();
        if cwd.is_some() {
            opts.cwd = cwd;
        }
        match Pane::spawn_terminal_opts(config, *size, window_id, proxy.clone(), None, &opts, Some("Continued".into())) {
            Ok(pane) => {
                let id = pane.id;
                self.add_tab(pane);
                clipboard_set(&text);
                self.ext.seed = Some(Seed { pane: id, text, since: Instant::now(), title_seen: None });
                self.ext.set_status("Opened a new thread. The summary is pasted once jcode is ready (also on the clipboard)");
            },
            Err(e) => self.ext.set_status(format!("Could not open a new thread: {e}")),
        }
    }

    fn ext_cycle_config(&mut self, id: &str) {
        let Some(key) = ConfigKey::from_id(id) else { return };
        let current = self.ext.tokens.as_ref().and_then(|d| d.config_value(key)).map(str::to_string);
        let next = jconfig::next_choice(key, current.as_deref());
        let wake = self.ext_wake();
        let (label, _) = config_label(key);
        self.ext.spawn_job("config", wake, move |sh| {
            let msg = match jconfig::write_key(key, next) {
                Ok(()) => format!("{label} = {next} (config.toml backed up). Applies to new threads"),
                Err(e) => format!("Config not saved: {e}"),
            };
            push_msg(sh, msg);
        });
    }

    fn ext_cycle_effort(&mut self) {
        let provider = self.spawn_defaults.provider.clone();
        let current = effort_picker::current_effort(self.model_picker.effort.picked, provider.as_deref());
        let Some(next) = next_effort(provider.as_deref(), current) else { return };
        self.apply_effort_choice(next);
        let target = self.ext.target;
        if let Some(PaneKind::Terminal(tp)) = target.and_then(|t| self.panes.get(&t)).map(|p| &p.kind) {
            let _ = tp.notifier.0.send(Msg::Input(effort_picker::effort_command(next).into()));
            self.ext.set_status(format!("Effort {} (sent /effort {next} to the thread)", effort_picker::label_for(Some(next))));
        } else {
            self.ext.set_status(format!("Effort {} for new threads", effort_picker::label_for(Some(next))));
        }
    }

    fn ext_start_pick(&mut self, purpose: PickFor) {
        if self.ext.pick.is_some() {
            return;
        }
        let title = match purpose {
            PickFor::Skills => "Choose a folder with skills (SKILL.md)",
            PickFor::Plugin => "Choose a plugin folder",
        };
        let wake = self.ext_wake();
        let slot = projects::pick_folder_async(title.into(), self.project_dir(), move || {
            if let Some(w) = wake {
                w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
            }
        });
        self.ext.pick = Some((purpose, slot));
    }

    fn ext_prompt(&mut self, kind: PromptKind) {
        self.ext.prompt = Some(Prompt { kind, text: String::new() });
        self.ext.dirty = true;
    }

    fn ext_submit_prompt(&mut self, p: Prompt) {
        let text = p.text.trim().to_string();
        if text.is_empty() {
            self.ext.set_status("Nothing entered");
            return;
        }
        let wake = self.ext_wake();
        let project = self.project_dir();
        match p.kind {
            PromptKind::NewSkill => {
                self.ext.spawn_job("new-skill", wake, move |sh| {
                    let msg = match global_skills_root().ok_or("no jcode home".to_string()).and_then(|r| skills::create_skill(&r, &text)) {
                        Ok(dir) => {
                            open_path(dir.join("SKILL.md"));
                            format!("Created {}. Edit SKILL.md, jcode picks it up in new threads", dir.display())
                        },
                        Err(e) => format!("Skill not created: {e}"),
                    };
                    push_msg(sh, msg);
                    reload_lists(sh, project.as_deref());
                });
            },
            PromptKind::SkillGit | PromptKind::PluginGit => {
                if !skills::valid_git_url(&text) {
                    self.ext.set_status("Use an https://, ssh:// or git@ URL");
                    return;
                }
                let plugin = p.kind == PromptKind::PluginGit;
                self.ext.spawn_job("git-install", wake, move |sh| {
                    let msg = match skills::git_clone(&text) {
                        Ok(dir) => {
                            let m = if plugin { install_plugin_from(&dir, &text) } else { install_skills_from(&dir) };
                            skills::cleanup_staging(&dir);
                            m
                        },
                        Err(e) => e,
                    };
                    push_msg(sh, msg);
                    reload_lists(sh, project.as_deref());
                });
            },
            PromptKind::AddServer => {
                let (name, spec) = match plugins::parse_server_spec(&text) {
                    Ok(v) => v,
                    Err(e) => {
                        self.ext.set_status(e);
                        return;
                    },
                };
                let Some(file) = plugins::global_mcp_path() else { return };
                self.ext.spawn_job("mcp-edit", wake, move |sh| {
                    let mut add = serde_json::Map::new();
                    add.insert(name.clone(), spec);
                    let res = plugins::edit_mcp(&file, |doc| {
                        plugins::merge_servers(doc, &add, None)?;
                        plugins::set_server_enabled(doc, &name, true)
                    });
                    let msg = match res {
                        Ok(()) => format!("Added MCP server {name} (mcp.json backed up). New threads start it"),
                        Err(e) => format!("Server not added: {e}"),
                    };
                    push_msg(sh, msg);
                    reload_lists(sh, project.as_deref());
                });
            },
        }
    }

    fn ext_toggle_skill(&mut self, dir: &str) {
        let Some(k) = self.ext.skills.iter().find(|k| k.dir.display().to_string() == dir).cloned() else { return };
        let wake = self.ext_wake();
        let project = self.project_dir();
        self.ext.spawn_job("skill-toggle", wake, move |sh| {
            let msg = match skills::set_enabled(&k.dir, &k.root, !k.enabled) {
                Ok(_) if k.enabled => format!("Disabled {} (moved to {})", k.name, skills::disabled_dir_for(&k.root).display()),
                Ok(_) => format!("Enabled {}. New threads list it", k.name),
                Err(e) => format!("Could not change {}: {e}", k.name),
            };
            push_msg(sh, msg);
            reload_lists(sh, project.as_deref());
        });
    }

    fn ext_server(&self, arg: &str) -> Option<McpServer> {
        let (file, name) = arg.rsplit_once('|')?;
        self.ext.servers.iter().find(|s| s.name == name && s.file.display().to_string() == file).cloned()
    }

    fn ext_toggle_server(&mut self, arg: &str) {
        let Some(srv) = self.ext_server(arg) else { return };
        let wake = self.ext_wake();
        let project = self.project_dir();
        self.ext.spawn_job("mcp-edit", wake, move |sh| {
            let enable = !srv.enabled;
            let msg = match plugins::edit_mcp(&srv.file, |doc| plugins::set_server_enabled(doc, &srv.name, enable)) {
                Ok(()) if enable => format!("Enabled {}: new threads run {}", srv.name, one_line(&srv.summary, 60)),
                Ok(()) => format!("Disabled {} (mcp.json backed up)", srv.name),
                Err(e) => format!("Could not change {}: {e}", srv.name),
            };
            push_msg(sh, msg);
            reload_lists(sh, project.as_deref());
        });
    }

    /// Delete key: remove the selected MCP server or uninstall the selected plugin (asks twice).
    fn ext_delete_selected(&mut self) {
        let Some(payload) = self.ext_selected_payload() else { return };
        let what = if let Some(arg) = payload.strip_prefix("ext:mcp:toggle:") {
            self.ext_server(arg).map(|s| format!("MCP server {}", s.name))
        } else {
            payload.strip_prefix("ext:plug:info:").map(|n| format!("plugin {n}"))
        };
        let Some(what) = what else {
            if payload.starts_with("ext:skill:toggle:") {
                self.ext.set_status("Skills are not deleted here. Enter turns one off, Ctrl+O opens its folder");
            }
            return;
        };
        let confirmed = self.ext.confirm.as_ref().is_some_and(|(p, t)| *p == payload && t.elapsed() <= CONFIRM_TTL);
        if !confirmed {
            self.ext.confirm = Some((payload, Instant::now()));
            self.ext.set_status(format!("Press Delete again to remove {what}"));
            return;
        }
        self.ext.confirm = None;
        let wake = self.ext_wake();
        let project = self.project_dir();
        if let Some(arg) = payload.strip_prefix("ext:mcp:toggle:") {
            let Some(srv) = self.ext_server(arg) else { return };
            self.ext.spawn_job("mcp-edit", wake, move |sh| {
                let msg = match plugins::edit_mcp(&srv.file, |doc| plugins::remove_server(doc, &srv.name)) {
                    Ok(()) => format!("Removed {} (previous mcp.json kept as .jcode-plus.prev)", srv.name),
                    Err(e) => format!("Could not remove {}: {e}", srv.name),
                };
                push_msg(sh, msg);
                reload_lists(sh, project.as_deref());
            });
        } else if let Some(name) = payload.strip_prefix("ext:plug:info:").map(str::to_string) {
            self.ext.spawn_job("plugin-remove", wake, move |sh| {
                let msg = match plugins::uninstall_global(&name) {
                    Ok(()) => format!("Uninstalled plugin {name}"),
                    Err(e) => format!("Could not uninstall {name}: {e}"),
                };
                push_msg(sh, msg);
                reload_lists(sh, project.as_deref());
            });
        }
    }

    /// Ctrl+O: open the selected item's folder or file.
    fn ext_open_selected(&mut self) {
        let Some(payload) = self.ext_selected_payload() else { return };
        let path = if let Some(dir) = payload.strip_prefix("ext:skill:toggle:") {
            Some(PathBuf::from(dir).join("SKILL.md"))
        } else if let Some(arg) = payload.strip_prefix("ext:mcp:toggle:") {
            self.ext_server(arg).map(|s| s.file)
        } else if let Some(name) = payload.strip_prefix("ext:plug:info:") {
            jconfig::jcode_home().map(|h| h.join("jcode-plus-plugins").join(name)).filter(|p| p.is_dir())
        } else {
            payload.strip_prefix("ext:open:").map(PathBuf::from)
        };
        match path {
            Some(p) => open_path(p),
            None => self.ext.set_status("Nothing to open for this row"),
        }
    }

    /// Keys for a focused ext view (prompt editing, Ctrl+O, Delete, F5). `None` lets the
    /// regular info-pane keys (arrows, Enter, filter) handle it.
    pub fn ext_key(&mut self, key: &KeyEvent, mods: &ModifiersState) -> Option<WorkspaceInputResult> {
        let kind = self.ext_focused_kind()?;
        if let Some(p) = self.ext.prompt.as_mut() {
            match prompt_key(p, &key.logical_key, *mods, clipboard_text) {
                PromptStep::Submit => {
                    if let Some(p) = self.ext.prompt.take() {
                        self.ext_submit_prompt(p);
                    }
                },
                PromptStep::Cancel => self.ext.prompt = None,
                PromptStep::Edited | PromptStep::Ignored => {},
            }
            self.ext.dirty = true;
            return Some(WorkspaceInputResult::Consumed);
        }
        match &key.logical_key {
            Key::Character(c) if mods.control_key() && !mods.shift_key() && c.eq_ignore_ascii_case("o") => {
                self.ext_open_selected();
            },
            Key::Named(NamedKey::Delete) => self.ext_delete_selected(),
            Key::Named(NamedKey::F5) => {
                self.ext_refresh(kind);
                self.ext.set_status("Refreshing");
            },
            _ => return None,
        }
        Some(WorkspaceInputResult::Consumed)
    }

    /// Run an `ext:` row payload. Returns false for other payloads.
    pub fn ext_payload(
        &mut self,
        payload: &str,
        window_size: &SizeInfo,
        config: &Rc<UiConfig>,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        let Some(rest) = payload.strip_prefix("ext:") else { return false };
        let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
        match verb {
            "compact" => {
                let target = self.ext.target;
                self.ext_compact_pane(target);
            },
            "carry" => self.ext_carry(config, window_size, window_id, proxy),
            "open" => open_path(PathBuf::from(arg)),
            "view" => match arg {
                "skills" => self.open_ext_view(InfoKind::Skills),
                "plugins" => self.open_ext_view(InfoKind::Plugins),
                _ => self.open_ext_view(InfoKind::Tokens),
            },
            "cfg" => self.ext_cycle_config(arg),
            "effort" => self.ext_cycle_effort(),
            "skill" => match arg.split_once(':') {
                Some(("toggle", dir)) => self.ext_toggle_skill(dir),
                _ => match arg {
                    "new" => self.ext_prompt(PromptKind::NewSkill),
                    "git" => self.ext_prompt(PromptKind::SkillGit),
                    "folder" => self.ext_start_pick(PickFor::Skills),
                    _ => {},
                },
            },
            "mcp" => match arg.split_once(':') {
                Some(("toggle", a)) => self.ext_toggle_server(a),
                _ => {
                    if arg == "add" {
                        self.ext_prompt(PromptKind::AddServer);
                    }
                },
            },
            "plug" => match arg.split_once(':') {
                Some(("info", name)) => {
                    let p = self.ext.plugins.iter().find(|p| p.name == name);
                    let msg = p.map(|p| {
                        format!(
                            "{}: skills {} | servers {} | Delete uninstalls",
                            p.name,
                            if p.skills.is_empty() { "-".into() } else { p.skills.join(", ") },
                            if p.mcp_servers.is_empty() { "-".into() } else { p.mcp_servers.join(", ") }
                        )
                    });
                    if let Some(m) = msg {
                        self.ext.set_status(m);
                    }
                },
                _ => match arg {
                    "git" => self.ext_prompt(PromptKind::PluginGit),
                    "folder" => self.ext_start_pick(PickFor::Plugin),
                    _ => {},
                },
            },
            _ => return false,
        }
        self.ext.dirty = true;
        true
    }

    /// Draw the prompt box over the focused ext view.
    pub fn build_ext_overlay(
        &mut self,
        view: Option<PaneRect>,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        let (Some(r), Some(p)) = (view, self.ext.prompt.as_ref()) else { return };
        let h = (ch * 2.0 + 12.0).round();
        if r.height < h + 8.0 || r.width < cw * 20.0 {
            return;
        }
        let bx = PaneRect::new((r.x + 8.0).round(), (r.y + r.height - h - 6.0).round(), (r.width - 16.0).round(), h);
        chrome::rounded_outline(&mut overlay.rects, bx, pal.border_focus, pal.pill_bg);
        let cols = ((bx.width - 20.0) / cw.max(1.0)).floor().max(4.0) as usize;
        let push = |overlay: &mut WorkspaceRenderOverlay, y: f32, text: String, fg: Rgb| {
            overlay.text.push(OverlayTextLine { x: (bx.x + 10.0).round(), y, text, fg, bg: pal.pill_bg });
        };
        let label = format!("{}   Enter confirm  Esc cancel  Ctrl+V paste", p.kind.label());
        push(overlay, (bx.y + 5.0).round(), one_line(&label, cols), pal.text_muted);
        let (line, fg) = if p.text.is_empty() {
            (format!("> {}", p.kind.placeholder()), pal.text_faint())
        } else {
            let n = p.text.chars().count();
            let room = cols.saturating_sub(3);
            let tail: String = p.text.chars().skip(n.saturating_sub(room)).collect();
            (format!("> {tail}_"), pal.text_primary)
        };
        push(overlay, (bx.y + 5.0 + ch + 2.0).round(), line, fg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::tokens::{Totals, Usage};

    fn data() -> TokensData {
        let report = SessionReport {
            id: "session_x_1796001432552_ab".into(),
            model: Some("claude-opus-5-5".into()),
            provider_key: None,
            totals: Totals {
                calls: 3,
                input: 300,
                output: 120,
                cache_read: 2800,
                cache_write: 400,
                last: Some(Usage { prompt_tokens: 98_300, ..Default::default() }),
                peak_context: 98_300,
            },
            findings: Findings {
                big_tool_outputs: vec![("bash".into(), 12_000)],
                repeated_reads: vec![("src\\main.rs".into(), 3, 5_000)],
                big_pastes: vec![],
                compaction_summary: Some("We fixed\nthe parser.".into()),
                recent_prompts: vec!["fix the bug".into()],
            },
            truncated: true,
            file_len: 8 * 1_048_576,
        };
        TokensData {
            pane: None,
            session: Some(report.id.clone()),
            guessed: true,
            report: Some(report),
            price: Some(Price { input: 15.0, output: 75.0, cache_read: 1.5, cache_write: 18.75 }),
            instructions: vec![(PathBuf::from("C:\\p\\AGENTS.md"), 2_500)],
            config: vec![(ConfigKey::CompactionMode, Some("proactive".into())), (ConfigKey::MaxContextTokens, Some("400000".into()))],
            skills_listed: (4, 300),
            mcp: McpCost { enabled: 2, tools: 9, tokens: 4_000, uncached: 0 },
        }
    }

    fn find<'a>(rows: &'a [InfoRow], first: &str) -> &'a InfoRow {
        rows.iter().find(|r| r.cells[0] == first).unwrap_or_else(|| panic!("no row {first}"))
    }

    #[test]
    fn tokens_rows_show_usage_findings_and_actions() {
        let d = data();
        let rows = tokens_rows(Some(&d), None, Some("high"));
        let ctx = find(&rows, "Context now");
        assert_eq!(ctx.cells[1], "98.3k / 400k");
        assert!(ctx.cells[2].contains("25%") && ctx.cells[2].contains("last recorded call"));
        assert!(find(&rows, "Recorded usage").cells[2].contains("recent tail of a 8.0 MB thread"));
        assert!(find(&rows, "Cost (approx.)").cells[1].starts_with('$'));
        assert_eq!(find(&rows, "Compact now").payload.as_deref(), Some("ext:compact"));
        assert_eq!(find(&rows, "New thread + summary").payload.as_deref(), Some("ext:carry"));
        assert!(find(&rows, "Big tool output").cells[1].contains("est."));
        assert!(find(&rows, "Repeated reads").cells[1].contains("main.rs x3"));
        assert!(find(&rows, "Instructions").cells[2].starts_with("Large"));
        assert_eq!(find(&rows, "Compaction mode").cells[1], "proactive");
        assert_eq!(find(&rows, "Compaction mode").payload.as_deref(), Some("ext:cfg:compaction_mode"));
        assert_eq!(find(&rows, "MCP tool loading").cells[1], "default");
        assert_eq!(find(&rows, "Reasoning effort").cells[1], "High");
        assert!(find(&rows, "Thread").cells[2].contains("newest thread"));
        // No em dashes in UI text.
        assert!(rows.iter().flat_map(|r| &r.cells).all(|c| !c.contains('\u{2014}')));

        // A live meter wins over the recorded call.
        let live = Meter { used: 120_000, budget: 400_000, live: true };
        let rows = tokens_rows(Some(&d), Some(live), None);
        assert!(find(&rows, "Context now").cells[2].contains("jcode status line"));
    }

    #[test]
    fn tokens_rows_without_thread_explain_why() {
        let rows = tokens_rows(Some(&TokensData::default()), None, None);
        assert!(find(&rows, "Thread").cells[2].contains("Focus a jcode tab"));
        assert!(rows.iter().all(|r| r.cells[0] != "New thread + summary"));
        assert!(rows.iter().any(|r| r.payload.as_deref() == Some("ext:compact")));
        let rows = tokens_rows(None, None, None);
        assert_eq!(find(&rows, "Thread").cells[1], "loading");
    }

    #[test]
    fn prompt_editing() {
        let mut p = Prompt { kind: PromptKind::NewSkill, text: String::new() };
        let none = ModifiersState::empty();
        assert_eq!(prompt_key(&mut p, &Key::Character("a".into()), none, || None), PromptStep::Edited);
        prompt_key(&mut p, &Key::Named(NamedKey::Space), none, || None);
        prompt_key(&mut p, &Key::Character("b".into()), none, || None);
        assert_eq!(p.text, "a b");
        prompt_key(&mut p, &Key::Named(NamedKey::Backspace), none, || None);
        assert_eq!(p.text, "a ");
        let step = prompt_key(&mut p, &Key::Character("v".into()), ModifiersState::CONTROL, || Some(" x\r\ny ".into()));
        assert_eq!(step, PromptStep::Edited);
        assert_eq!(p.text, "a xy", "paste is trimmed and control chars dropped");
        assert_eq!(prompt_key(&mut p, &Key::Character("c".into()), ModifiersState::CONTROL, || None), PromptStep::Ignored);
        assert_eq!(prompt_key(&mut p, &Key::Named(NamedKey::Enter), none, || None), PromptStep::Submit);
        assert_eq!(prompt_key(&mut p, &Key::Named(NamedKey::Escape), none, || None), PromptStep::Cancel);
        prompt_key(&mut p, &Key::Named(NamedKey::Backspace), ModifiersState::CONTROL, || None);
        assert!(p.text.is_empty());
    }

    #[test]
    fn carry_text_is_one_line_with_summary_and_prompts() {
        let d = data();
        let f = &d.report.as_ref().unwrap().findings;
        let t = carry_text("session_x", f);
        assert!(t.contains("Summary so far: We fixed the parser."));
        assert!(t.contains("Recent requests: fix the bug."));
        assert!(!t.chars().any(char::is_control));
        let long = Findings { compaction_summary: Some("w ".repeat(10_000)), ..Default::default() };
        let t = carry_text("s", &long);
        assert!(t.chars().count() < CARRY_SUMMARY_CHARS + 200);
        assert!(t.ends_with("continue from here."));
    }

    #[test]
    fn paste_and_command_bytes() {
        assert_eq!(paste_bytes("a\nb\x1b", TermMode::BRACKETED_PASTE), b"\x1b[200~ab\x1b[201~".to_vec());
        assert_eq!(paste_bytes("hi", TermMode::empty()), b"hi".to_vec());
        assert_eq!(command_bytes("/compact", TermMode::empty()), b"/compact\r".to_vec());
        assert_eq!(command_bytes("/compact", TermMode::REPORT_ALL_KEYS_AS_ESC), b"/compact\x1b[13u".to_vec());
    }

    #[test]
    fn effort_cycles_within_provider_levels() {
        let first = next_effort(Some("claude"), None).unwrap();
        let mut cur = Some(first);
        let mut seen = vec![first];
        for _ in 0..10 {
            cur = next_effort(Some("claude"), cur);
            seen.push(cur.unwrap());
        }
        assert!(!seen.contains(&"minimal"), "minimal is OpenAI only");
        assert_eq!(seen.iter().filter(|l| **l == first).count() >= 2, true, "wraps around");
    }

    #[test]
    fn meter_labels() {
        let m = Meter { used: 98_300, budget: 400_000, live: true };
        assert_eq!(m.label(), "ctx 98.3k/400k 25%");
        assert_eq!(Meter { used: 5_000, budget: 0, live: false }.label(), "ctx 5.0k");
        assert!(Meter { used: 5, budget: 0, live: false }.frac().is_none());
    }

    #[test]
    fn skills_and_plugins_rows_have_actions_and_payloads() {
        let k = Skill {
            name: "review".into(),
            description: "Code review checklist".into(),
            scope: skills::Scope::Global,
            enabled: false,
            dir: PathBuf::from("C:\\h\\.jcode\\skills-disabled\\review"),
            root: PathBuf::from("C:\\h\\.jcode\\skills"),
            listing_tokens: 9,
            body_tokens: 800,
            has_frontmatter: true,
        };
        let rows = skills_rows(&[k]);
        assert_eq!(find(&rows, "+ New skill").payload.as_deref(), Some("ext:skill:new"));
        let r = find(&rows, "review");
        assert_eq!(r.cells[2], "off");
        assert_eq!(r.payload.as_deref(), Some("ext:skill:toggle:C:\\h\\.jcode\\skills-disabled\\review"));

        let srv = McpServer {
            name: "docs".into(),
            transport: "stdio".into(),
            enabled: true,
            summary: "node server.js".into(),
            file: PathBuf::from("C:\\h\\.jcode\\mcp.json"),
            scope: "global",
            cached_tools: Some((4, 1_200)),
        };
        let plug = InstalledPlugin { name: "kit".into(), skills: vec!["review".into()], ..Default::default() };
        let rows = plugins_rows(&[srv], &["bad json".into()], &[plug]);
        let r = find(&rows, "docs");
        assert_eq!(r.cells[3], "4 / ~1.2k");
        assert_eq!(r.payload.as_deref(), Some("ext:mcp:toggle:C:\\h\\.jcode\\mcp.json|docs"));
        assert!(rows.iter().any(|r| r.cells[0] == "mcp.json error"));
        assert_eq!(find(&rows, "kit").payload.as_deref(), Some("ext:plug:info:kit"));
        assert!(rows.iter().any(|r| r.cells[0].starts_with("MCP SERVERS  1 on, ~1.2k")));
    }
}
