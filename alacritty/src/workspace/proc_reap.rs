//! Process cleanup for Stop and pane close / app exit.
//!
//! Stop: after jcode's interrupt key lands, kill whatever the stopped turn left running: new
//! descendants of the pane's PTY child and (when no other pane is mid-turn) new descendants of
//! jcode's shared server, which runs the agent's tools. jcode processes themselves (pane
//! clients, the server, jcode+) are never killed. Pane close kills the pane's whole tree minus
//! jcode processes. Helper processes jcode+ spawns itself (dictation PowerShell) are put in a
//! kill-on-close Job Object, so Windows reaps them when jcode+ exits for any reason.

use std::collections::{HashMap, HashSet, VecDeque};

/// One process of a system snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// Creation time (FILETIME, 100 ns since 1601), 0 when unknown.
    pub created: u64,
    pub name: String,
}

/// Grace before the Stop reap, so jcode can cancel its turn (and persist it) on its own.
pub const STOP_GRACE_MS: u64 = 2500;

/// Current time as a FILETIME tick count.
pub fn now_filetime() -> u64 {
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_nanos() / 100) as u64)
        .unwrap_or(0);
    UNIX_EPOCH_AS_FILETIME + since_unix
}

/// jcode / jcode+ executables: never killed by the reaper.
pub fn is_jcode_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("jcode") && (n.ends_with(".exe") || !n.contains('.'))
}

fn is_jcode_plus(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("jcode-plus")
}

/// Descendants of `roots` (roots excluded), parents first.
///
/// Parent links are trusted only when the parent is older than the child (PIDs are reused on
/// Windows). Protected processes are never returned and are walked through only when
/// `descend_protected`. With `since`, only processes created at or after it are returned
/// (older ones are still walked, so a new child of an old process is found).
pub fn select_tree(
    procs: &[Proc],
    roots: &[u32],
    since: Option<u64>,
    descend_protected: bool,
    protect: &dyn Fn(&Proc) -> bool,
) -> Vec<u32> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for p in procs {
        if p.pid == p.ppid || p.pid == 0 {
            continue;
        }
        let Some(parent) = by_pid.get(&p.ppid) else { continue };
        let ordered = parent.created == 0 || p.created == 0 || parent.created <= p.created;
        if ordered {
            children.entry(p.ppid).or_default().push(p);
        }
    }
    let mut out = Vec::new();
    let mut seen: HashSet<u32> = roots.iter().copied().collect();
    let mut queue: VecDeque<u32> = roots.iter().copied().filter(|r| by_pid.contains_key(r)).collect();
    while let Some(pid) = queue.pop_front() {
        for c in children.get(&pid).into_iter().flatten() {
            if !seen.insert(c.pid) {
                continue;
            }
            if protect(c) {
                if descend_protected {
                    queue.push_back(c.pid);
                }
                continue;
            }
            if since.is_none_or(|s| c.created != 0 && c.created >= s) {
                out.push(c.pid);
            }
            queue.push_back(c.pid);
        }
    }
    out
}

/// jcode server candidates: jcode processes (not jcode+) whose parent is gone, as left by
/// `jcode server start` after it daemonizes.
pub fn server_roots(procs: &[Proc]) -> Vec<u32> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    procs
        .iter()
        .filter(|p| is_jcode_name(&p.name) && !is_jcode_plus(&p.name))
        .filter(|p| match by_pid.get(&p.ppid) {
            None => true,
            Some(parent) => parent.created != 0 && p.created != 0 && parent.created > p.created,
        })
        .map(|p| p.pid)
        .collect()
}

/// What a Stop of the pane rooted at `root` kills: processes started since `since` under the
/// pane, plus under the jcode server when no other pane is mid-turn (their tools would be
/// there too). `own` is jcode+'s PID.
pub fn stop_targets(procs: &[Proc], root: u32, since: u64, other_busy: bool, own: u32) -> Vec<u32> {
    let protect = |p: &Proc| p.pid == own || p.pid == root || is_jcode_name(&p.name);
    let mut roots = vec![root];
    if !other_busy {
        roots.extend(server_roots(procs).into_iter().filter(|&r| r != root));
    }
    select_tree(procs, &roots, Some(since), true, &protect)
}

/// What closing the pane rooted at `root` kills: its whole tree except jcode processes (and
/// anything under them, e.g. a shared server some old jcode build started from the pane).
pub fn close_targets(procs: &[Proc], root: u32, own: u32) -> Vec<u32> {
    let protect = |p: &Proc| p.pid == own || is_jcode_name(&p.name);
    select_tree(procs, &[root], None, true, &protect)
}

/// Stop: reap the stopped turn's leftovers off the UI thread after a short grace.
pub fn reap_turn(root: u32, since: Option<u64>, other_busy: bool) {
    let Some(since) = since else { return };
    if root == 0 {
        return;
    }
    let _ = std::thread::Builder::new().name("jcode-plus-stop-reap".into()).spawn(move || {
        let own = std::process::id();
        // Record the tree now: once jcode cancels a tool, its orphaned children lose the
        // parent link that ties them to this pane.
        let before = sys::snapshot();
        let first: Vec<(u32, u64)> = created_of(&before, &stop_targets(&before, root, since, other_busy, own));
        std::thread::sleep(std::time::Duration::from_millis(STOP_GRACE_MS));
        let after = sys::snapshot();
        let mut kill = created_of(&after, &stop_targets(&after, root, since, other_busy, own));
        let alive: Vec<u32> = first
            .iter()
            .filter(|(pid, at)| after.iter().any(|p| p.pid == *pid && p.created == *at))
            .map(|&(pid, _)| pid)
            .collect();
        let protect = |p: &Proc| p.pid == own || p.pid == root || is_jcode_name(&p.name);
        let mut extra = alive.clone();
        extra.extend(select_tree(&after, &alive, None, false, &protect));
        for (pid, at) in created_of(&after, &extra) {
            if !kill.iter().any(|&(p, _)| p == pid) {
                kill.push((pid, at));
            }
        }
        if !kill.is_empty() {
            log::info!("stop: reaping {} leftover process(es) of pane pid {root}", kill.len());
        }
        // Deepest first, so parents cannot respawn killed children.
        for &(pid, at) in kill.iter().rev() {
            sys::kill(pid, at);
        }
    });
}

/// Pane close: kill the pane's tree (minus jcode processes) now.
pub fn reap_pane(root: u32) {
    if root == 0 {
        return;
    }
    let procs = sys::snapshot();
    let kill = created_of(&procs, &close_targets(&procs, root, std::process::id()));
    for &(pid, at) in kill.iter().rev() {
        sys::kill(pid, at);
    }
}

fn created_of(procs: &[Proc], pids: &[u32]) -> Vec<(u32, u64)> {
    pids.iter().filter_map(|&pid| procs.iter().find(|p| p.pid == pid).map(|p| (pid, p.created))).collect()
}

/// Put a helper process jcode+ spawned into the kill-on-close job, so it dies with jcode+.
pub fn adopt(child: &std::process::Child) {
    sys::adopt(child);
}

#[cfg(windows)]
mod sys {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
    };

    use super::Proc;

    fn created(handle: HANDLE) -> u64 {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
        // SAFETY: valid process handle and out pointers.
        if unsafe { GetProcessTimes(handle, &mut c, &mut e, &mut k, &mut u) } == 0 {
            return 0;
        }
        ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64
    }

    fn created_of_pid(pid: u32) -> u64 {
        // SAFETY: plain Win32 call; the handle is closed below.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return 0;
        }
        let at = created(h);
        unsafe { CloseHandle(h) };
        at
    }

    pub fn snapshot() -> Vec<Proc> {
        let mut out = Vec::new();
        // SAFETY: Toolhelp snapshot walk with a correctly sized entry; handle closed below.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return out;
            }
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                out.push(Proc {
                    pid: e.th32ProcessID,
                    ppid: e.th32ParentProcessID,
                    created: 0,
                    name: String::from_utf16_lossy(&e.szExeFile[..len]),
                });
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        for p in &mut out {
            if p.pid != 0 {
                p.created = created_of_pid(p.pid);
            }
        }
        out
    }

    /// Terminate `pid` if it is still the process created at `at` (guards PID reuse).
    pub fn kill(pid: u32, at: u64) {
        if pid == 0 || pid == std::process::id() || at == 0 {
            return;
        }
        // SAFETY: plain Win32 calls on a handle we own and close.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return;
            }
            if created(h) == at {
                TerminateProcess(h, 1);
            }
            CloseHandle(h);
        }
    }

    struct Job(HANDLE);
    // SAFETY: a job handle is a process-wide kernel handle, usable from any thread.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    /// The kill-on-close job. Its handle is never closed: Windows closes it when jcode+ exits
    /// (even on a crash), killing every process assigned to it.
    fn job() -> Option<HANDLE> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            // SAFETY: plain Win32 calls with a zeroed, correctly sized info struct.
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(h);
                return None;
            }
            Some(Job(h))
        })
        .as_ref()
        .map(|j| j.0)
    }

    pub fn adopt(child: &std::process::Child) {
        if let Some(job) = job() {
            // SAFETY: valid job and child process handles.
            unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) };
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use super::Proc;

    pub fn snapshot() -> Vec<Proc> {
        Vec::new()
    }

    pub fn kill(_pid: u32, _at: u64) {}

    pub fn adopt(_child: &std::process::Child) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, created: u64, name: &str) -> Proc {
        Proc { pid, ppid, created, name: name.into() }
    }

    /// jcode+ (1) -> pane client jcode.exe (10) -> mcp.exe (11, old) and cargo.exe (12, new)
    /// -> rustc.exe (13). Orphaned server jcode.exe (20, parent 99 gone) -> old lsp (21),
    /// new cmd (22) -> new node (23). Unrelated (30) under explorer (2).
    fn world() -> Vec<Proc> {
        vec![
            p(1, 2, 100, "jcode-plus.exe"),
            p(2, 0, 50, "explorer.exe"),
            p(10, 1, 110, "jcode.exe"),
            p(11, 10, 120, "mcp.exe"),
            p(12, 10, 500, "cargo.exe"),
            p(13, 12, 510, "rustc.exe"),
            p(20, 99, 90, "jcode.exe"),
            p(21, 20, 95, "lsp.exe"),
            p(22, 20, 505, "cmd.exe"),
            p(23, 22, 506, "node.exe"),
            p(30, 2, 600, "notepad.exe"),
        ]
    }

    fn sorted(mut v: Vec<u32>) -> Vec<u32> {
        v.sort_unstable();
        v
    }

    #[test]
    fn stop_kills_only_the_turns_new_processes() {
        let w = world();
        assert_eq!(sorted(stop_targets(&w, 10, 400, false, 1)), vec![12, 13, 22, 23]);
    }

    #[test]
    fn stop_leaves_the_server_alone_while_another_pane_is_busy() {
        let w = world();
        assert_eq!(sorted(stop_targets(&w, 10, 400, true, 1)), vec![12, 13]);
    }

    #[test]
    fn stop_never_kills_jcode_processes() {
        let mut w = world();
        // A jcode spawned during the turn (e.g. a nested server) survives; its children do not.
        w.push(p(40, 10, 520, "jcode.exe"));
        w.push(p(41, 40, 530, "git.exe"));
        let t = stop_targets(&w, 10, 400, false, 1);
        assert!(!t.contains(&40) && !t.contains(&10) && !t.contains(&20) && !t.contains(&1));
        assert!(t.contains(&41));
    }

    #[test]
    fn reused_pids_are_not_treated_as_children() {
        // 50 claims parent 12 but is older than 12: a stale parent PID.
        let mut w = world();
        w.push(p(50, 12, 200, "victim.exe"));
        assert!(!stop_targets(&w, 10, 0, true, 1).contains(&50));
    }

    #[test]
    fn close_kills_the_pane_tree_except_jcode() {
        let mut w = world();
        w.push(p(40, 10, 520, "jcode.exe"));
        w.push(p(41, 40, 530, "git.exe"));
        assert_eq!(sorted(close_targets(&w, 10, 1)), vec![11, 12, 13, 41]);
    }

    #[test]
    fn parents_come_before_children() {
        let w = world();
        let t = close_targets(&w, 10, 1);
        let pos = |pid| t.iter().position(|&x| x == pid).unwrap();
        assert!(pos(12) < pos(13));
    }

    #[test]
    fn server_roots_are_orphaned_jcode_processes() {
        assert_eq!(server_roots(&world()), vec![20]);
    }

    #[test]
    fn jcode_names() {
        assert!(is_jcode_name("jcode.exe") && is_jcode_name("JCODE-PLUS.EXE") && is_jcode_name("jcode"));
        assert!(!is_jcode_name("cargo.exe") && !is_jcode_name("jcodex.dll"));
    }

    #[cfg(windows)]
    #[test]
    fn snapshot_sees_this_process() {
        let me = std::process::id();
        let snap = sys::snapshot();
        let mine = snap.iter().find(|p| p.pid == me).expect("own process in snapshot");
        assert!(mine.created > 0 && mine.created <= now_filetime());
    }
}
