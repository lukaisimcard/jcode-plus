//! Thread index: fast head/tail scan of `~/.jcode/sessions`, short LLM summaries per thread,
//! one-line project summaries, and `Workspace::open_thread` (resume in the thread's folder).
//!
//! Everything slow (directory scans, file reads, `jcode run` summaries) happens on background
//! threads. UI-thread calls (`index`, `generation`, `thread_summary`, `project_summary`) only
//! take a short mutex and clone an `Arc`.

// Part of the API is consumed by the sidebar (projects lane).
#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use alacritty_terminal::event::Event as TerminalEvent;

use crate::config::UiConfig;
use crate::config::jcode::{JCODE_PROGRAM, default_program, studio_config_dir};
use crate::display::SizeInfo;
use crate::event::{Event, EventProxy, EventType};
use crate::workspace::layout::PaneId;
use crate::workspace::projects;
use crate::workspace::{Pane, PaneKind, SpawnOptions, Workspace};

/// Rescan the sessions directory at most this often (on demand).
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
/// Bytes read from the start / end of each session file.
const HEAD_BYTES: u64 = 48 * 1024;
const TAIL_BYTES: u64 = 24 * 1024;
/// Max concurrent `jcode run` summary processes.
const MAX_WORKERS: usize = 2;
/// Per-summary timeout.
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(45);
/// Cheap fast model for summaries (falls back to the default model on failure).
const SUMMARY_MODEL: &str = "claude-haiku-5-5";
/// Marker prefixed to summary prompts so leaked summary sessions can be filtered out.
const SUMMARY_MARKER: &str = "[jcode+ title]";
/// Re-summarize when the session file grew past this factor (and by at least `RESUMMARIZE_MIN`).
const RESUMMARIZE_FACTOR: u64 = 3;
const RESUMMARIZE_MIN: u64 = 512 * 1024;
/// Max chars kept per extracted user message.
const USER_TEXT_CHARS: usize = 600;

/// One jcode thread (session) as shown in the sidebar / Sessions view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadInfo {
    pub id: String,
    /// Short 3-7 word title: LLM summary when available, else a cleaned heuristic.
    pub summary: String,
    /// Raw jcode title (usually the first prompt).
    pub raw_title: String,
    pub working_dir: Option<PathBuf>,
    /// Last modification time, unix seconds.
    pub updated: u64,
    pub model: Option<String>,
    /// Rough message count estimate (from file size; never parses whole files).
    pub msg_estimate: usize,
    pub short_name: Option<String>,
    /// True once `summary` came from the LLM.
    pub summarized: bool,
}

/// Raw metadata extracted from a session file's head/tail.
#[derive(Clone, Debug, Default)]
struct RawMeta {
    id: String,
    title: String,
    parent_id: Option<String>,
    working_dir: Option<String>,
    model: Option<String>,
    short_name: Option<String>,
    is_debug: bool,
    user_texts: Vec<String>,
    last_text: Option<String>,
    len: u64,
    mtime: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CachedTitle {
    title: String,
    /// Session file size when summarized.
    len: u64,
    /// Prompt version; older titles are regenerated.
    #[serde(default)]
    v: u32,
}

/// Bump when the summary prompt changes meaningfully.
const PROMPT_VERSION: u32 = 2;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CachedProject {
    summary: String,
    /// Number of threads seen when summarized.
    threads: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TitleStore {
    #[serde(default)]
    threads: HashMap<String, CachedTitle>,
    #[serde(default)]
    projects: HashMap<String, CachedProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Job {
    Thread(String),
    Project(String),
}

#[derive(Default)]
struct State {
    threads: Arc<Vec<ThreadInfo>>,
    /// Per-file metadata cache keyed by path: reused while (mtime, len) are unchanged.
    meta: HashMap<PathBuf, RawMeta>,
    store: TitleStore,
    store_loaded: bool,
    /// Heuristic (non-LLM) project summaries keyed by `projects::path_key`.
    project_heuristic: HashMap<String, String>,
    /// Display path for each project key.
    project_paths: HashMap<String, PathBuf>,
    last_scan: Option<Instant>,
    scanning: bool,
    queue: VecDeque<Job>,
    in_flight: HashSet<Job>,
    failed: HashSet<Job>,
    workers: usize,
    wake: Option<EventProxy>,
    /// Pane -> thread id for panes opened via `open_thread`.
    pane_threads: HashMap<PaneId, String>,
    /// Terminal panes already considered for new-thread matching.
    known_panes: HashSet<PaneId>,
    /// Fresh panes waiting for their new jcode session to appear: (first seen ms, cwd key).
    pending_new: HashMap<PaneId, (u64, Option<String>)>,
    /// Generation at the last new-thread matching attempt.
    matched_gen: u64,
    /// Overrides the sessions dir (tests).
    home_override: Option<PathBuf>,
    /// Disable LLM summaries (tests).
    no_llm: bool,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn state() -> MutexGuard<'static, State> {
    let m = STATE.get_or_init(|| Mutex::new(State::default()));
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn bump() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let wake = state().wake.clone();
    if let Some(w) = wake {
        w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
    }
}

// ---------------------------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------------------------

/// Cached thread list, newest first. Swarm workers, probes and summary sessions are hidden.
/// Never blocks on IO: kicks a background rescan when stale.
pub fn index() -> Arc<Vec<ThreadInfo>> {
    let mut st = state();
    let stale = st.last_scan.is_none_or(|t| t.elapsed() >= SCAN_INTERVAL);
    if stale && !st.scanning {
        st.scanning = true;
        st.last_scan = Some(Instant::now());
        let home = st.home_override.clone();
        drop(st);
        let spawned = std::thread::Builder::new()
            .name("jcode-thread-scan".into())
            .spawn(move || scan(home));
        let mut st = state();
        if spawned.is_err() {
            st.scanning = false;
        }
        return st.threads.clone();
    }
    st.threads.clone()
}

/// Bumps whenever the index or any summary changes.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Window to wake (TerminalEvent::Wakeup) when background data changes.
pub fn set_wake(proxy: EventProxy) {
    state().wake = Some(proxy);
}

/// Threads whose working dir is `path`.
pub fn threads_for_project(path: &Path) -> Vec<ThreadInfo> {
    index()
        .iter()
        .filter(|t| t.working_dir.as_deref().is_some_and(|w| projects::same_path(w, path)))
        .cloned()
        .collect()
}

/// Lookup a single thread by id.
pub fn thread(id: &str) -> Option<ThreadInfo> {
    index().iter().find(|t| t.id == id).cloned()
}

/// Short summary title for a thread id.
pub fn thread_summary(id: &str) -> Option<String> {
    if let Some(t) = index().iter().find(|t| t.id == id) {
        return Some(t.summary.clone());
    }
    let st = state();
    st.store.threads.get(id).map(|c| c.title.clone())
}

/// One-line description of a project folder (LLM if available, else README/manifest).
pub fn project_summary(path: &Path) -> Option<String> {
    let key = projects::path_key(path);
    let st = state();
    st.store
        .projects
        .get(&key)
        .map(|p| p.summary.clone())
        .filter(|s| !s.is_empty())
        .or_else(|| st.project_heuristic.get(&key).cloned())
}

/// Thread id resumed in `pane`, if it was opened via `open_thread`.
pub fn pane_thread(pane: PaneId) -> Option<String> {
    state().pane_threads.get(&pane).cloned()
}

/// Sessions spawned by session `parent` (swarm workers), newest first: (id, name, mtime).
/// Reads the last scan's metadata only (no IO).
pub fn children_of(parent: &str) -> Vec<(String, String, u64)> {
    let st = state();
    let mut out: Vec<(String, String, u64)> = st
        .meta
        .values()
        .filter(|m| m.parent_id.as_deref() == Some(parent))
        .map(|m| (m.id.clone(), m.short_name.clone().unwrap_or_else(|| m.title.clone()), m.mtime))
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out
}

/// Link `pane` to thread `id` (workspace restore resumes it with `--resume`).
pub fn link_pane(pane: PaneId, id: &str) {
    let mut st = state();
    st.pending_new.remove(&pane);
    st.known_panes.insert(pane);
    st.pane_threads.insert(pane, id.to_string());
}

/// Forget a closed pane's thread link.
pub fn forget_pane(pane: PaneId) {
    let mut st = state();
    st.pane_threads.remove(&pane);
    st.pending_new.remove(&pane);
    st.known_panes.remove(&pane);
}

// ---------------------------------------------------------------------------------------------
// Scanning
// ---------------------------------------------------------------------------------------------

fn scan(home: Option<PathBuf>) {
    let files = projects::session_files(home.as_deref());
    // Reuse cached metadata for unchanged files, read the rest outside the lock.
    let cached: HashMap<PathBuf, RawMeta> = {
        let st = state();
        files
            .iter()
            .filter_map(|(_, p)| st.meta.get(p).map(|m| (p.clone(), m.clone())))
            .collect()
    };
    let mut metas: Vec<(PathBuf, RawMeta)> = Vec::with_capacity(files.len());
    for (mtime, path) in &files {
        let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if let Some(m) = cached.get(path).filter(|m| m.mtime == *mtime && m.len == len) {
            metas.push((path.clone(), m.clone()));
            continue;
        }
        if let Some(mut m) = read_meta(path) {
            m.mtime = *mtime;
            if is_orphan_summary(&m) {
                // Leftover from an interrupted summary run (ours: carries the marker).
                delete_summary_session(&m.id);
                continue;
            }
            metas.push((path.clone(), m));
        }
    }

    let (changed, jobs) = {
        let mut st = state();
        if !st.store_loaded {
            st.store = load_store();
            st.store_loaded = true;
        }
        // New session files (even hidden ones) may be what a fresh pane is waiting for.
        let new_session = !st.pending_new.is_empty() && metas.iter().any(|(p, _)| !st.meta.contains_key(p));
        st.meta = metas.iter().cloned().collect();

        let mut threads = Vec::new();
        let mut project_threads: HashMap<String, (PathBuf, usize)> = HashMap::new();
        for (_, m) in &metas {
            if is_hidden(m) {
                continue;
            }
            let cached = st.store.threads.get(&m.id);
            let summarized = cached.is_some();
            let summary = cached
                .map(|c| c.title.clone())
                .unwrap_or_else(|| heuristic_title(m));
            let working_dir = m.working_dir.as_ref().map(PathBuf::from);
            if let Some(dir) = &working_dir {
                let e = project_threads.entry(projects::path_key(dir)).or_insert((dir.clone(), 0));
                e.1 += 1;
            }
            threads.push(ThreadInfo {
                id: m.id.clone(),
                summary,
                raw_title: clean_ws(&m.title),
                working_dir,
                updated: m.mtime,
                model: m.model.clone(),
                msg_estimate: (m.len / 6000).max(1) as usize,
                short_name: m.short_name.clone(),
                summarized,
            });
        }
        threads.sort_by(|a, b| b.updated.cmp(&a.updated));

        // Project heuristics (README / manifests), computed once per folder.
        let mut new_projects = Vec::new();
        for (key, (dir, _)) in &project_threads {
            st.project_paths.insert(key.clone(), dir.clone());
            if !st.project_heuristic.contains_key(key) {
                new_projects.push((key.clone(), dir.clone()));
            }
        }
        drop(st);
        let heur: Vec<(String, String)> = new_projects
            .into_iter()
            .map(|(k, d)| {
                let s = manifest_summary(&d).unwrap_or_default();
                (k, s)
            })
            .collect();
        let mut st = state();
        let mut changed = new_session || !heur.iter().all(|(_, s)| s.is_empty());
        for (k, s) in heur {
            st.project_heuristic.insert(k, s);
        }

        if *st.threads != threads {
            st.threads = Arc::new(threads);
            changed = true;
        }

        // Queue summary jobs: newest threads first, then projects.
        let mut jobs = Vec::new();
        if !st.no_llm {
            for t in st.threads.iter() {
                let job = Job::Thread(t.id.clone());
                let len = st.meta.values().find(|m| m.id == t.id).map_or(0, |m| m.len);
                let needs = match st.store.threads.get(&t.id) {
                    None => true,
                    Some(c) => {
                        c.v < PROMPT_VERSION
                            || (len > c.len.saturating_mul(RESUMMARIZE_FACTOR)
                                && len - c.len >= RESUMMARIZE_MIN)
                    },
                };
                if needs && !st.failed.contains(&job) {
                    jobs.push(job);
                }
            }
            let mut projs: Vec<_> = project_threads.iter().collect();
            projs.sort_by(|a, b| b.1.1.cmp(&a.1.1));
            for (key, (_, count)) in projs {
                let job = Job::Project(key.clone());
                let needs = match st.store.projects.get(key) {
                    None => true,
                    Some(p) => *count >= p.threads + 5 && *count >= p.threads * 2,
                };
                if needs && !st.failed.contains(&job) {
                    jobs.push(job);
                }
            }
        }
        st.scanning = false;
        (changed, jobs)
    };

    enqueue(jobs);
    if changed {
        bump();
    }
}

fn enqueue(jobs: Vec<Job>) {
    let mut st = state();
    // Rebuild the queue in priority order, skipping in-flight jobs.
    let mut q = VecDeque::new();
    for j in jobs {
        if !st.in_flight.contains(&j) {
            q.push_back(j);
        }
    }
    st.queue = q;
    while st.workers < MAX_WORKERS && !st.queue.is_empty() {
        st.workers += 1;
        let ok = std::thread::Builder::new()
            .name("jcode-thread-title".into())
            .spawn(worker_loop)
            .is_ok();
        if !ok {
            st.workers -= 1;
            break;
        }
    }
}

fn worker_loop() {
    loop {
        let job = {
            let mut st = state();
            match st.queue.pop_front() {
                Some(j) => {
                    st.in_flight.insert(j.clone());
                    j
                },
                None => {
                    st.workers -= 1;
                    return;
                },
            }
        };
        let ok = match &job {
            Job::Thread(id) => summarize_thread(id),
            Job::Project(key) => summarize_project(key),
        };
        {
            let mut st = state();
            st.in_flight.remove(&job);
            if !ok {
                st.failed.insert(job);
            }
        }
        if ok {
            bump();
        }
    }
}

fn summarize_thread(id: &str) -> bool {
    let (meta, folder) = {
        let st = state();
        let Some(m) = st.meta.values().find(|m| m.id == id).cloned() else { return false };
        let folder = m
            .working_dir
            .as_deref()
            .map(|w| projects::folder_name(Path::new(w)))
            .unwrap_or_default();
        (m, folder)
    };
    let prompt = thread_prompt(&meta, &folder);
    let Some(title) = run_summary(&prompt).map(|t| clean_title(&t, 7, 48)).filter(|t| !t.is_empty())
    else {
        return false;
    };
    let mut st = state();
    st.store
        .threads
        .insert(id.to_string(), CachedTitle { title: title.clone(), len: meta.len, v: PROMPT_VERSION });
    let mut threads: Vec<ThreadInfo> = (*st.threads).clone();
    if let Some(t) = threads.iter_mut().find(|t| t.id == id) {
        t.summary = title;
        t.summarized = true;
    }
    st.threads = Arc::new(threads);
    save_store(&st.store);
    true
}

fn summarize_project(key: &str) -> bool {
    let (dir, heuristic, titles, count) = {
        let st = state();
        let Some(dir) = st.project_paths.get(key).cloned() else { return false };
        let in_dir: Vec<&ThreadInfo> = st
            .threads
            .iter()
            .filter(|t| t.working_dir.as_deref().is_some_and(|w| projects::path_key(w) == key))
            .collect();
        let titles: Vec<String> = in_dir.iter().take(12).map(|t| t.summary.clone()).collect();
        (dir, st.project_heuristic.get(key).cloned().unwrap_or_default(), titles, in_dir.len())
    };
    let mut prompt = format!(
        "{SUMMARY_MARKER} Write a one-line description (max 10 words, no quotes, no trailing \
         period) of what the software project in folder \"{}\" is.",
        projects::folder_name(&dir)
    );
    if !heuristic.is_empty() {
        prompt.push_str(&format!("\nIts README/manifest says: {heuristic}"));
    }
    if !titles.is_empty() {
        prompt.push_str("\nRecent coding threads in it:\n");
        for t in &titles {
            prompt.push_str("- ");
            prompt.push_str(t);
            prompt.push('\n');
        }
    }
    prompt.push_str("\nReply with ONLY the description.");
    let Some(summary) = run_summary(&prompt).map(|t| clean_title(&t, 12, 72)).filter(|t| !t.is_empty())
    else {
        return false;
    };
    let mut st = state();
    st.store.projects.insert(key.to_string(), CachedProject { summary, threads: count });
    save_store(&st.store);
    true
}

fn thread_prompt(m: &RawMeta, folder: &str) -> String {
    let mut p = format!(
        "{SUMMARY_MARKER} Give a 3 to 7 word title summarizing the actual task or topic of this \
         coding-agent thread (like \"Model picker for jcode+\" or \"Fix ConPTY image passthrough\"). \
         Never use generic words like Resume, Continue, Previous, Session or Work; name the concrete \
         feature, bug, or goal. No quotes, no trailing punctuation, Title Case.\nProject folder: {folder}\n"
    );
    let mut budget = 1800usize;
    for (i, t) in m.user_texts.iter().enumerate() {
        let t: String = t.chars().take(budget).collect();
        budget = budget.saturating_sub(t.chars().count());
        p.push_str(&format!("User message {}: {t}\n", i + 1));
        if budget == 0 {
            break;
        }
    }
    if let Some(last) = &m.last_text {
        let last: String = last.chars().take(1200).collect();
        p.push_str(&format!("Most recent activity in the thread: {last}\n"));
    }
    p.push_str("Reply with ONLY the title.");
    p
}

// ---------------------------------------------------------------------------------------------
// jcode CLI
// ---------------------------------------------------------------------------------------------

fn jcode_binary() -> String {
    default_program().map(|p| p.program().to_string()).unwrap_or_else(|| JCODE_PROGRAM.into())
}

/// Run a no-tools one-shot prompt; returns the reply text. The created session file is deleted.
fn run_summary(prompt: &str) -> Option<String> {
    run_summary_with(prompt, Some(SUMMARY_MODEL)).or_else(|| run_summary_with(prompt, None))
}

fn run_summary_with(prompt: &str, model: Option<&str>) -> Option<String> {
    let mut args: Vec<&str> =
        vec!["run", "--json", "--quiet", "--no-update", "--no-selfdev", "--tool-profile", "none"];
    if let Some(m) = model {
        args.push("-m");
        args.push(m);
    }
    args.push(prompt);
    let mut cmd = Command::new(jcode_binary());
    cmd.args(&args)
        .current_dir(std::env::temp_dir())
        .env("NO_COLOR", "1")
        .env("JCODE_NO_TELEMETRY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + SUMMARY_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            },
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break,
        }
    }
    let raw = String::from_utf8_lossy(&reader.join().ok()?).into_owned();
    let start = raw.find('{')?;
    let json: serde_json::Value = serde_json::from_str(raw[start..].trim()).ok()?;
    if let Some(sid) = json.get("session_id").and_then(|v| v.as_str()) {
        delete_summary_session(sid);
    }
    json.get("text").and_then(|v| v.as_str()).map(str::to_string)
}

/// Remove the throwaway session `jcode run` created for a summary (it would pollute the list).
fn delete_summary_session(sid: &str) {
    if sid.is_empty() || sid.contains(['/', '\\', '.']) {
        return;
    }
    let home = state().home_override.clone();
    let Some(dir) = home
        .or_else(|| std::env::var_os("JCODE_HOME").map(PathBuf::from))
        .or_else(|| home::home_dir().map(|h| h.join(".jcode")))
        .map(|h| h.join("sessions"))
    else {
        return;
    };
    for ext in ["json", "bak", "journal.jsonl"] {
        let _ = fs::remove_file(dir.join(format!("{sid}.{ext}")));
    }
}

// ---------------------------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------------------------

fn store_path() -> Option<PathBuf> {
    studio_config_dir().map(|d| d.join("thread_titles.json"))
}

fn load_store() -> TitleStore {
    if state_no_persist() {
        return TitleStore::default();
    }
    store_path()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_store(store: &TitleStore) {
    if store_is_test(store) {
        return;
    }
    let Some(path) = store_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(s) = serde_json::to_string_pretty(store) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, s).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn state_no_persist() -> bool {
    cfg!(test)
}

fn store_is_test(_store: &TitleStore) -> bool {
    cfg!(test)
}

// ---------------------------------------------------------------------------------------------
// Session file parsing (head/tail only)
// ---------------------------------------------------------------------------------------------

fn read_meta(path: &Path) -> Option<RawMeta> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = vec![0u8; HEAD_BYTES.min(len) as usize];
    file.read_exact(&mut head).ok()?;
    let head = String::from_utf8_lossy(&head).into_owned();
    let tail = if len > HEAD_BYTES {
        let start = len.saturating_sub(TAIL_BYTES).max(HEAD_BYTES);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        file.read_to_end(&mut buf).ok()?;
        String::from_utf8_lossy(&buf).into_owned()
    } else {
        String::new()
    };
    let mut m = parse_meta(&head, &tail);
    if m.id.is_empty() {
        m.id = path.file_stem()?.to_string_lossy().into_owned();
    }
    m.len = len;
    Some(m)
}

fn parse_meta(head: &str, tail: &str) -> RawMeta {
    // Top-level header fields come before "messages".
    let header_end = head.find("\"messages\":[").unwrap_or_else(|| floor_char_boundary(head, 2048));
    let header = &head[..header_end];
    // Top-level trailer fields come after the last message and before "env_snapshots".
    let whole = if tail.is_empty() { head } else { tail };
    let trailer_end = whole.rfind("\"env_snapshots\":[").unwrap_or(whole.len());
    let trailer_start = whole[..trailer_end].rfind("}],\"").unwrap_or(0);
    let trailer = &whole[trailer_start..trailer_end];

    let get = |hay: &str, key: &str, last: bool| json_string_field(hay, key, last);
    let mut user_texts = Vec::new();
    let pat = "\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"";
    let mut pos = header_end;
    while user_texts.len() < 5 {
        let Some(off) = head[pos..].find(pat) else { break };
        let start = pos + off + pat.len();
        let (text, _) = decode_json_string(&head[start..]);
        pos = start;
        let t = text.trim();
        if t.starts_with("<system-reminder>") || t.is_empty() {
            continue;
        }
        user_texts.push(t.chars().take(USER_TEXT_CHARS).collect());
    }
    let last_text = {
        // Last few text snippets (user or assistant) near the end of the thread.
        let pat = "\"type\":\"text\",\"text\":\"";
        let src = if tail.is_empty() { head } else { tail };
        let mut out: Vec<String> = Vec::new();
        let mut end = src.len();
        while out.len() < 4 {
            let Some(i) = src[..end].rfind(pat) else { break };
            let (t, _) = decode_json_string(&src[i + pat.len()..]);
            end = i;
            let t = clean_ws(&t);
            if t.len() >= 12 && !t.starts_with("<system-reminder>") {
                out.push(t.chars().take(300).collect());
            }
        }
        out.reverse();
        (!out.is_empty()).then(|| out.join(" | "))
    };

    RawMeta {
        id: get(header, "id", false).unwrap_or_default(),
        title: get(header, "title", false).unwrap_or_default(),
        parent_id: get(header, "parent_id", false),
        working_dir: get(trailer, "working_dir", true).or_else(|| get(whole, "working_dir", true)),
        model: get(trailer, "model", true),
        short_name: get(trailer, "short_name", true),
        is_debug: trailer.contains("\"is_debug\":true"),
        user_texts,
        last_text,
        len: 0,
        mtime: 0,
    }
}

fn json_string_field(hay: &str, key: &str, last: bool) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let i = if last { hay.rfind(&pat)? } else { hay.find(&pat)? };
    let (s, complete) = decode_json_string(&hay[i + pat.len()..]);
    complete.then_some(s)
}

/// Largest char boundary `<= max` (slicing a `str` mid-codepoint panics).
fn floor_char_boundary(s: &str, max: usize) -> usize {
    let mut i = max.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Decode a JSON string body (after the opening quote). Tolerates truncation: returns
/// `(decoded, complete)`.
fn decode_json_string(s: &str) -> (String, bool) {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return (out, true),
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('b') | Some('f') => out.push(' '),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let Ok(cp) = u32::from_str_radix(&hex, 16) else { return (out, false) };
                    if (0xD800..0xDC00).contains(&cp) {
                        // High surrogate: expect \uXXXX low surrogate.
                        let rest: String = chars.by_ref().take(6).collect();
                        let lo = rest.strip_prefix("\\u").and_then(|h| u32::from_str_radix(h, 16).ok());
                        if let Some(lo) = lo.filter(|l| (0xDC00..0xE000).contains(l)) {
                            let full = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                            out.extend(char::from_u32(full));
                        }
                    } else {
                        out.extend(char::from_u32(cp));
                    }
                },
                Some(other) => out.push(other),
                None => return (out, false),
            },
            c => out.push(c),
        }
    }
    (out, false)
}

/// Our own LLM summary session (marker in title/first prompt).
fn is_summary(m: &RawMeta) -> bool {
    m.title.starts_with(SUMMARY_MARKER) || m.user_texts.first().is_some_and(|t| t.starts_with(SUMMARY_MARKER))
}

/// A summary session (marker in title/first prompt) untouched for 2+ minutes.
fn is_orphan_summary(m: &RawMeta) -> bool {
    let ours = is_summary(m);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    ours && now.saturating_sub(m.mtime) > 120
}

/// Swarm workers, headless probes, and our own summary sessions are hidden from thread lists.
fn is_hidden(m: &RawMeta) -> bool {
    if m.parent_id.is_some() || m.is_debug {
        return true;
    }
    // One-shot probes run from temp dirs.
    if let Some(w) = &m.working_dir {
        let temp = projects::path_key(&std::env::temp_dir());
        if projects::path_key(Path::new(w)).starts_with(&temp) {
            return true;
        }
    }
    let t = m.title.trim_start();
    // Raw kitty keyboard protocol garbage (e.g. "R[114:82;2:3u...").
    if t.matches(";1:3u").count() >= 3 {
        return true;
    }
    let first = m.user_texts.first().map(String::as_str).unwrap_or("");
    const HIDDEN_PREFIXES: [&str; 3] =
        [SUMMARY_MARKER, "Begin your assigned todo lane", "Repo F:\\jcode+ (jcode+ = Alacritty"];
    if HIDDEN_PREFIXES.iter().any(|p| t.starts_with(p) || first.starts_with(p)) {
        return true;
    }
    // Harness probes: "[note] Reply with exactly: ok", "Use read on X then answer".
    const PROBES: [&str; 4] = ["reply with exactly", "reply with only", "use read on", "say ok"];
    let probe = strip_brackets(if first.is_empty() { t } else { first }).to_lowercase();
    PROBES.iter().any(|p| probe.starts_with(p))
}

fn strip_brackets(mut s: &str) -> &str {
    s = s.trim();
    while s.starts_with('[') {
        match s.find(']') {
            Some(i) => s = s[i + 1..].trim_start(),
            None => break,
        }
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Heuristic titles & manifests
// ---------------------------------------------------------------------------------------------

fn clean_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Boilerplate phrases removed from the start of prompts.
const BOILERPLATE: [&str; 12] = [
    "continue working from last session",
    "continue working from the last session",
    "continue from the last session",
    "continue from last session",
    "resume from last session",
    "resume the last session",
    "what was done last session",
    "continue where we left off",
    "continue from where we left off",
    "pick up where we left off",
    "continue",
    "please",
];

const STOP_LEADS: [&str; 6] = ["and ", "then ", "also ", "so ", "now ", "ok "];

/// Clean the first meaningful user prompt into a short Title Cased label.
pub fn heuristic_title_from(texts: &[&str], raw_title: &str, folder: &str) -> String {
    for t in texts.iter().copied().chain(std::iter::once(raw_title)) {
        let cleaned = strip_prompt(t);
        if cleaned.split_whitespace().count() >= 2 {
            return title_case_words(&cleaned, 6);
        }
    }
    if folder.is_empty() { "Untitled Thread".into() } else { format!("{folder} Work") }
}

fn heuristic_title(m: &RawMeta) -> String {
    let folder = m
        .working_dir
        .as_deref()
        .map(|w| project_label(Path::new(w)))
        .unwrap_or_default();
    let texts: Vec<&str> = m.user_texts.iter().map(String::as_str).collect();
    heuristic_title_from(&texts, &m.title, &folder)
}

/// Folder label, skipping build dirs (`target/release` -> the crate folder).
fn project_label(p: &Path) -> String {
    let mut p = p;
    while let Some(name) = p.file_name().and_then(|n| n.to_str()) {
        let n = name.to_ascii_lowercase();
        if ["release", "debug", "target", "bin", "build", "dist"].contains(&n.as_str()) {
            match p.parent() {
                Some(parent) => p = parent,
                None => break,
            }
        } else {
            break;
        }
    }
    projects::folder_name(p)
}

fn strip_prompt(text: &str) -> String {
    // Drop bracketed harness notes like "[Harness note: ...]" / "[image 1]".
    let s = strip_brackets(text);
    let mut s = clean_ws(s);
    loop {
        let lower = s.to_lowercase();
        let mut stripped = false;
        for b in BOILERPLATE.iter().chain(STOP_LEADS.iter()) {
            if lower.starts_with(b) {
                s = s[b.len()..].trim_start_matches([' ', ',', '.', ':', ';', '-']).to_string();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    // Remove paths and URLs; stop at the first sentence end.
    let mut words = Vec::new();
    for w in s.split_whitespace() {
        let is_path = w.contains(":\\")
            || w.starts_with("http")
            || w.matches('/').count() >= 2
            || w.matches('\\').count() >= 1;
        if is_path {
            continue;
        }
        let end = w.ends_with(['.', '?', '!']) && words.len() >= 2;
        words.push(w.trim_matches(|c: char| "\"'`()[]{}<>,;:".contains(c)).to_string());
        if end || words.len() >= 14 {
            break;
        }
    }
    words.retain(|w| !w.is_empty());
    words.join(" ")
}

fn title_case_words(s: &str, max_words: usize) -> String {
    const SMALL: [&str; 14] =
        ["a", "an", "the", "of", "to", "in", "on", "for", "and", "or", "at", "with", "by", "from"];
    let words: Vec<String> = s
        .split_whitespace()
        .take(max_words)
        .enumerate()
        .map(|(i, w)| {
            let w = w.trim_end_matches(['.', '?', '!', ',']);
            if i > 0 && SMALL.contains(&w.to_lowercase().as_str()) {
                return w.to_lowercase();
            }
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect();
    words.join(" ")
}

/// Normalize an LLM reply into a short single-line title.
fn clean_title(raw: &str, max_words: usize, max_chars: usize) -> String {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let line = line
        .trim_start_matches(|c: char| c == '#' || c == '*' || c == '-' || c.is_whitespace())
        .trim_start_matches("Title:")
        .trim();
    let line = line.replace(['\u{2014}', '\u{2013}'], "-").replace(['"', '`', '*'], "");
    let words: Vec<&str> = line.split_whitespace().take(max_words).collect();
    let mut out = words.join(" ");
    out = out.trim_end_matches(['.', '!', ',', ';', ':']).trim().to_string();
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars).collect::<String>().trim_end().to_string();
    }
    out
}

/// One-line description from README heading / Cargo.toml / package.json.
pub fn manifest_summary(dir: &Path) -> Option<String> {
    let read_small = |p: PathBuf| -> Option<String> {
        let f = File::open(p).ok()?;
        let mut s = String::new();
        f.take(16 * 1024).read_to_string(&mut s).ok()?;
        Some(s)
    };
    if let Some(pkg) = read_small(dir.join("package.json")) {
        if let Some(d) = json_string_field(&pkg, "description", false).filter(|d| !d.trim().is_empty()) {
            return Some(clean_title(&d, 14, 90));
        }
    }
    if let Some(cargo) = read_small(dir.join("Cargo.toml")) {
        for line in cargo.lines() {
            let l = line.trim();
            if let Some(rest) = l.strip_prefix("description") {
                let v = rest.trim_start_matches([' ', '=']).trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(clean_title(v, 14, 90));
                }
            }
        }
    }
    for name in ["README.md", "readme.md", "README.txt", "README"] {
        let Some(readme) = read_small(dir.join(name)) else { continue };
        let mut in_code = false;
        for line in readme.lines() {
            let l = line.trim();
            if l.starts_with("```") {
                in_code = !in_code;
                continue;
            }
            if in_code {
                continue;
            }
            let text = strip_html(l);
            let text = text.trim_start_matches(['#', ' ', '>']).trim();
            if text.len() >= 4 && !text.starts_with('[') && !text.starts_with('!') {
                return Some(clean_title(text, 14, 90));
            }
        }
    }
    None
}

fn strip_html(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {},
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Workspace integration
// ---------------------------------------------------------------------------------------------

/// Link pending new panes to threads created after they appeared (same folder when known).
fn match_new_threads(st: &mut State) {
    let taken: HashSet<String> = st.pane_threads.values().cloned().collect();
    let mut pending: Vec<(PaneId, u64, Option<String>)> =
        st.pending_new.iter().map(|(p, (t, c))| (*p, *t, c.clone())).collect();
    pending.sort_by_key(|p| p.1);
    let mut used = taken;
    // Every scanned session, not just listed threads: a pane whose session is hidden from the
    // lists (temp-dir cwd, probe-like first prompt) still needs its link for the harness view.
    for (pane, seen_ms, cwd) in pending {
        let best = st
            .meta
            .values()
            .filter(|m| m.parent_id.is_none() && !m.is_debug && !is_summary(m))
            .filter(|m| !used.contains(&m.id))
            .filter_map(|m| Some((m, created_ms(&m.id)?)))
            .filter(|(_, c)| *c + 5_000 >= seen_ms && *c <= seen_ms + 30 * 60_000)
            .filter(|(m, _)| match (&cwd, &m.working_dir) {
                (Some(c), Some(w)) => projects::path_key(Path::new(w)) == *c,
                _ => true,
            })
            .min_by_key(|(_, c)| *c)
            .map(|(m, _)| m.id.clone());
        if let Some(id) = best {
            used.insert(id.clone());
            st.pending_new.remove(&pane);
            st.pane_threads.insert(pane, id);
        } else if SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|d| d.as_millis() as u64 > seen_ms + 30 * 60_000)
        {
            st.pending_new.remove(&pane);
        }
    }
}

/// Session ids look like `session_<name>_<unix ms>_<hash>`.
fn created_ms(id: &str) -> Option<u64> {
    id.split('_').find(|p| p.len() >= 12 && p.bytes().all(|b| b.is_ascii_digit()))?.parse().ok()
}

impl Workspace {
    fn thread_wake_proxy(&self) -> Option<EventProxy> {
        self.panes.values().find_map(|p| match &p.kind {
            PaneKind::Terminal(tp) => Some(tp.event_proxy.clone()),
            PaneKind::Info(_) => None,
        })
    }

    /// Resume thread `id` in its project folder, titled with its summary. Focuses the existing
    /// tab when the thread is already open. Returns true when a tab was focused or opened.
    pub fn open_thread(
        &mut self,
        id: &str,
        config: &Rc<UiConfig>,
        size: SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        if id.is_empty() {
            return false;
        }
        // Already open? Focus its tab (and pane).
        let open_pane = {
            let st = state();
            st.pane_threads
                .iter()
                .find(|(pid, tid)| tid.as_str() == id && self.panes.contains_key(pid))
                .map(|(pid, _)| *pid)
        };
        if let Some(pid) = open_pane {
            if let Some(idx) = self.tabs.iter().position(|t| t.root.contains(pid)) {
                self.select_tab(idx);
                self.tabs[idx].focused_pane = pid;
                return true;
            }
        }

        let info = thread(id);
        let cwd = info
            .as_ref()
            .and_then(|t| t.working_dir.clone())
            .or_else(|| {
                let st = state();
                st.meta.values().find(|m| m.id == id).and_then(|m| m.working_dir.clone()).map(PathBuf::from)
            })
            .filter(|p| p.is_dir());
        let title = info
            .as_ref()
            .map(|t| t.summary.clone())
            .unwrap_or_else(|| format!("jcode:{}", id.chars().take(10).collect::<String>()));
        let spawn = SpawnOptions {
            cwd: cwd.clone(),
            extra_args: vec!["--resume".into(), id.to_string()],
            ..Default::default()
        };
        match Pane::spawn_terminal_opts(config, size, window_id, proxy.clone(), None, &spawn, Some(title)) {
            Ok(pane) => {
                let pid = pane.id;
                if let PaneKind::Terminal(tp) = &pane.kind {
                    set_wake(tp.event_proxy.clone());
                }
                state().pane_threads.insert(pid, id.to_string());
                self.add_tab(pane);
                if let Some(dir) = cwd {
                    self.spawn_defaults.cwd.get_or_insert(dir);
                }
                true
            },
            Err(err) => {
                log::warn!("failed to resume jcode thread {id}: {err}");
                false
            },
        }
    }

    /// Keep tabs of resumed threads titled with their summary (jcode's OSC titles would
    /// otherwise overwrite them). Cheap (no IO, returns early when no thread panes); call
    /// once per frame before building the overlay.
    pub fn sync_thread_titles(&mut self) {
        let mut st = state();
        if st.wake.is_none() {
            st.wake = self.thread_wake_proxy();
        }
        // New terminal panes (not resumed): remember when they appeared so the jcode session
        // they create can be linked to them once the scanner sees it.
        // The state is shared by all windows: closed panes are forgotten via `forget_pane`
        // (terminal drop), never by retaining only this window's panes.
        if self.panes.keys().any(|p| !st.known_panes.contains(p)) {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let cwd = self.spawn_defaults.cwd.as_deref().map(projects::path_key);
            let panes: Vec<(PaneId, bool)> = self.panes.iter().map(|(id, p)| (*id, p.is_terminal())).collect();
            for (id, is_term) in panes {
                if st.known_panes.insert(id) && is_term && !st.pane_threads.contains_key(&id) {
                    st.pending_new.insert(id, (now, cwd.clone()));
                }
            }
        }
        let gen_now = generation();
        if !st.pending_new.is_empty() {
            // Keep the scanner ticking (5s staleness) while new panes wait for their session.
            drop(st);
            let _ = index();
            st = state();
        }
        if !st.pending_new.is_empty() && st.matched_gen != gen_now {
            st.matched_gen = gen_now;
            match_new_threads(&mut st);
        }
        if st.pane_threads.is_empty() {
            return;
        }
        let st = &*st;
        for (pid, tid) in &st.pane_threads {
            let Some(t) = st.threads.iter().find(|t| &t.id == tid) else { continue };
            if let Some(p) = self.panes.get_mut(pid) {
                if p.title != t.summary {
                    p.title.clone_from(&t.summary);
                }
            }
            for tab in self.tabs.iter_mut().filter(|tab| tab.focused_pane == *pid) {
                if tab.title != t.summary {
                    tab.title.clone_from(&t.summary);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_json_string_handles_escapes_and_truncation() {
        assert_eq!(decode_json_string(r#"a\nb \"q\" \u00e9\ud83d\ude00" rest"#), ("a\nb \"q\" \u{e9}\u{1F600}".into(), true));
        assert_eq!(decode_json_string("abc"), ("abc".into(), false));
    }

    #[test]
    fn parse_meta_without_messages_key_survives_multibyte_at_cut() {
        // 2047 ASCII bytes then a 3-byte char straddling the 2048 cap.
        let head = format!("{}\u{20ac}tail", "a".repeat(2047));
        let _ = parse_meta(&head, "");
        assert_eq!(floor_char_boundary(&head, 2048), 2047);
        assert_eq!(floor_char_boundary("ab", 99), 2);
    }

    #[test]
    fn parse_meta_extracts_header_users_and_trailer() {
        let head = r#"{"id":"session_x_1","title":"continue from last session","created_at":"t","messages":[{"id":"m1","role":"user","content":[{"type":"text","text":"<system-reminder>\nctx</system-reminder>"}],"display_role":"system"},{"id":"m2","role":"user","content":[{"type":"text","text":"continue from last session and fix the conpty image passthrough"}]},{"id":"m3","role":"assistant","content":[{"type":"text","text":"done"}]}],"model":"claude-opus-5-5","is_debug":false,"working_dir":"F:\\proj","short_name":"fox","env_snapshots":[{"working_dir":"C:\\other","is_debug":true}]}"#;
        let m = parse_meta(head, "");
        assert_eq!(m.id, "session_x_1");
        assert_eq!(m.user_texts, vec!["continue from last session and fix the conpty image passthrough".to_string()]);
        assert_eq!(m.working_dir.as_deref(), Some("F:\\proj"));
        assert_eq!(m.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(m.short_name.as_deref(), Some("fox"));
        assert!(!m.is_debug);
        assert!(!is_hidden(&m));
        assert_eq!(heuristic_title(&m), "Fix the Conpty Image Passthrough");
    }

    #[test]
    fn hides_workers_and_summary_sessions() {
        let mut m = RawMeta { title: "Begin your assigned todo lane x".into(), ..Default::default() };
        assert!(is_hidden(&m));
        m.title = format!("{SUMMARY_MARKER} Give a title");
        assert!(is_hidden(&m));
        m.title = "fix bug".into();
        m.parent_id = Some("p".into());
        assert!(is_hidden(&m));
    }

    #[test]
    fn new_panes_link_to_hidden_sessions_but_not_summaries() {
        let pane = PaneId(1);
        let mut st = State::default();
        st.pending_new.insert(pane, (1_796_170_531_000, None));
        let tmp = std::env::temp_dir().join("probe").to_string_lossy().into_owned();
        let summary = RawMeta {
            id: "session_ant_1796170531500_aa".into(),
            title: format!("{SUMMARY_MARKER} title"),
            ..Default::default()
        };
        let hidden = RawMeta {
            id: "session_fox_1796170532113_bb".into(),
            title: "Reply with only pong".into(),
            working_dir: Some(tmp),
            ..Default::default()
        };
        assert!(is_hidden(&hidden));
        st.meta.insert(PathBuf::from("a.json"), summary);
        st.meta.insert(PathBuf::from("b.json"), hidden);
        match_new_threads(&mut st);
        assert_eq!(st.pane_threads.get(&pane).map(String::as_str), Some("session_fox_1796170532113_bb"));
        assert!(st.pending_new.is_empty());
    }

    #[test]
    fn heuristic_titles_strip_boilerplate_and_paths() {
        assert_eq!(
            heuristic_title_from(&["continue from last session"], "continue from last session", "jcode+"),
            "jcode+ Work"
        );
        assert_eq!(
            heuristic_title_from(&["my c drive is getting eaten up, clear up junk and caches"], "", ""),
            "My C Drive Is Getting Eaten"
        );
        assert_eq!(
            heuristic_title_from(&["[Harness note: x] look at F:\\gfa\\src and add tests for parser"], "", ""),
            "Look at and Add Tests for"
        );
    }

    #[test]
    fn clean_title_normalizes_llm_reply() {
        assert_eq!(clean_title("\"Fix ConPTY Image Passthrough.\"\nextra", 7, 48), "Fix ConPTY Image Passthrough");
        assert_eq!(clean_title("Title: A \u{2014} B", 7, 48), "A - B");
    }

    #[test]
    fn created_ms_parses_session_ids() {
        assert_eq!(created_ms("session_dolphin_1795991511211_4a3f936a8dd86ee0"), Some(1795991511211));
        assert_eq!(created_ms("weird"), None);
    }

    #[test]
    #[ignore]
    fn dump_real_index() {
        state().no_llm = true;
        let t0 = Instant::now();
        scan(None);
        let threads = state().threads.clone();
        println!("scan: {} visible threads in {:?}", threads.len(), t0.elapsed());
        let t1 = Instant::now();
        scan(None);
        println!("rescan (cached): {:?}", t1.elapsed());
        for t in threads.iter().take(40) {
            println!("{:<44} | {:?} | {}", t.summary, t.working_dir, t.raw_title.chars().take(50).collect::<String>());
        }
        for dir in [Path::new("F:\\jcode+")] {
            println!("project {dir:?}: {:?}", project_summary(dir));
        }
    }

    #[test]
    fn manifest_summary_reads_readme_heading() {
        let dir = std::env::temp_dir().join(format!("jcode-threads-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        fs::write(dir.join("README.md"), "<p><img src=x></p>\n\n# My Cool Tool\n\ntext").unwrap();
        assert_eq!(manifest_summary(&dir).as_deref(), Some("My Cool Tool"));
        let _ = fs::remove_dir_all(&dir);
    }
}
