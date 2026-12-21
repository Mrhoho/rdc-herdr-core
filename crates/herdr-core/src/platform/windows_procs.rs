//! Windows: processes through a ToolHelp snapshot. A pseudo console has no
//! process groups: a walk's "group" is the program in front and everything
//! it started. A kept walk holds while its agent runs with the same start
//! time; a walk that found none is trusted for a few rounds. Windows keeps a
//! parent's pid in its children after the parent ends, and reuses pids: a
//! "child" started before its parent is another process's, and not walked.

use crate::agents::{Found, Proc, Procs, SETTLE_ROUNDS, Watch};
use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;

/// One snapshot of (parent, pid, exe name), taken at most once a round.
struct Snapshot {
    at: Instant,
    procs: Vec<(u32, u32, String)>,
}

#[derive(Default)]
pub struct AgentProcs {
    /// The walk under way: its root stands in for a group.
    root: i32,
    snapshot: Option<Snapshot>,
    /// Terminal → the agent its last walk found (pid, start), or none.
    kept: HashMap<u32, Option<(i32, u64)>>,
    /// The walk under way: the start time of each process it read.
    starts: HashMap<i32, u64>,
}

impl AgentProcs {
    fn snapshot(&mut self) -> &[(u32, u32, String)] {
        if self.snapshot.as_ref().is_none_or(|s| s.at.elapsed() >= Duration::from_millis(250)) {
            self.snapshot = Some(Snapshot { at: Instant::now(), procs: unsafe { processes() } });
        }
        &self.snapshot.as_ref().unwrap().procs
    }
}

unsafe fn processes() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let snap = OwnedHandle::from_raw_handle(snap as RawHandle);
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap.as_raw_handle() as HANDLE, &mut entry);
        while ok != 0 && out.len() < 65536 {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            out.push((entry.th32ParentProcessID, entry.th32ProcessID, name));
            ok = Process32NextW(snap.as_raw_handle() as HANDLE, &mut entry);
        }
    }
    out
}

/// A process's creation time (100 ns since 1601), if it is still there to ask.
fn started(pid: i32) -> Option<u64> {
    super::process_started(pid as u32)
}

impl Procs for AgentProcs {
    fn stat(&mut self, pid: i32) -> Option<Proc> {
        // The first process a walk reads is its root (the program in front).
        if self.root == 0 {
            self.root = pid;
        }
        // Processes another user runs can't be opened for their times.
        let start = started(pid)?;
        let parent = self.snapshot().iter().find(|(_, p, _)| *p == pid as u32).map(|(pp, _, _)| *pp as i32);
        if pid != self.root && parent.and_then(|pp| self.starts.get(&pp)).is_some_and(|before| start < *before) {
            return None;
        }
        self.starts.insert(pid, start);
        Some(Proc { pgid: self.root, mine: true, start })
    }

    fn names(&mut self, pid: i32) -> [String; 2] {
        let name = self.snapshot().iter().find(|(_, p, _)| *p == pid as u32).map(|(_, _, n)| n.clone());
        [name.unwrap_or_default(), String::new()]
    }

    fn argv(&mut self, pid: i32) -> Vec<String> {
        crate::foreground::about(pid).map(|f| f.argv.into_iter().take(8).collect()).unwrap_or_default()
    }

    fn children(&mut self, pid: i32, out: &mut Vec<i32>) {
        let kids: Vec<i32> = self
            .snapshot()
            .iter()
            .filter(|(pp, p, _)| *pp == pid as u32 && *p != pid as u32)
            .map(|(_, p, _)| *p as i32)
            .take(64)
            .collect();
        out.extend(kids);
    }
}

impl Watch for AgentProcs {
    fn holds(&mut self, id: u32, _found: Option<&Found>, since: u64) -> bool {
        match self.kept.get(&id) {
            Some(Some((pid, start))) => started(*pid) == Some(*start),
            Some(None) => since < SETTLE_ROUNDS,
            None => false,
        }
    }

    fn walked(&mut self, id: u32, _group: i32, found: Option<&Found>) {
        self.root = 0;
        self.starts.clear();
        self.kept.insert(id, found.map(|f| (f.pid, f.start)));
    }

    fn forget(&mut self, id: u32) {
        self.root = 0;
        self.starts.clear();
        self.kept.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walk_names_an_agent_the_program_in_front_started() {
        // A program named like an agent, started by this test: the walk from
        // us finds it among our children, and the kept answer holds until it ends.
        let dir = std::env::temp_dir().join(format!("ns-procs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("claude.exe");
        let ping = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap().join(r"System32\PING.EXE");
        std::fs::copy(ping, &fake).unwrap();
        let mut child = std::process::Command::new(&fake).args(["-n", "30", "127.0.0.1"]).spawn().unwrap();
        let me = std::process::id() as i32;
        let mut detector = crate::agents::Detector::new(AgentProcs::default());
        let found = detector.walk(1, me).expect("the agent");
        assert_eq!((found.key, found.pid), ("claude", child.id() as i32));
        detector.round(&[1]);
        assert_eq!(detector.ask(1, me, false), Some(Some(found)));
        child.kill().unwrap();
        child.wait().unwrap();
        detector.round(&[1]);
        assert_eq!(detector.ask(1, me, false), None, "its agent is gone: walk again");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A ping that runs until killed, under another name when given one.
    fn waiting(dir: &std::path::Path, name: &str) -> std::process::Child {
        let ping = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap().join(r"System32\PING.EXE");
        std::fs::create_dir_all(dir).unwrap();
        let exe = dir.join(name);
        std::fs::copy(ping, &exe).unwrap();
        std::process::Command::new(&exe).args(["-n", "60", "127.0.0.1"]).spawn().unwrap()
    }

    #[test]
    fn a_child_older_than_its_parent_is_another_processs() {
        // ToolHelp says `older`'s parent is `parent`, but `older` started first:
        // the pid it names was reused. It is not walked.
        let dir = std::env::temp_dir().join(format!("ns-reuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut older = waiting(&dir, "codex.exe");
        std::thread::sleep(Duration::from_millis(100));
        let mut parent = waiting(&dir, "host.exe");
        let mut procs = AgentProcs::default();
        let table = vec![(1, parent.id(), "host.exe".into()), (parent.id(), older.id(), "codex.exe".into())];
        // Taken "later": not replaced by a real one while the walk runs.
        let later = Instant::now() + Duration::from_secs(3600);
        procs.snapshot = Some(Snapshot { at: later, procs: table });
        assert_eq!(crate::agents::walk(&mut procs, 1, parent.id() as i32), None);
        procs.walked(1, 0, None);
        // Started after it, the same child is its.
        // Another copy: the first one's file is in use while it runs.
        let mut younger = waiting(&dir.join("again"), "codex.exe");
        let table = vec![(1, parent.id(), "host.exe".into()), (parent.id(), younger.id(), "codex.exe".into())];
        procs.snapshot = Some(Snapshot { at: later, procs: table });
        let found = crate::agents::walk(&mut procs, 1, parent.id() as i32).map(|f| (f.key, f.pid));
        assert_eq!(found, Some(("codex", younger.id() as i32)));
        for child in [&mut older, &mut parent, &mut younger] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_walk_reads_at_most_64_real_processes() {
        // A chain of cmd.exe, each starting the next, an agent at its end:
        // found under a short chain, not past the limit.
        let dir = std::env::temp_dir().join(format!("ns-chain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ping = std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap().join(r"System32\PING.EXE");
        let agent = dir.join("claude.exe");
        std::fs::copy(ping, &agent).unwrap();
        for (depth, found) in [(8, true), (70, false)] {
            use std::os::windows::process::CommandExt;
            let line = format!("/c {}{} -n 60 127.0.0.1", "cmd /c ".repeat(depth - 1), agent.display());
            let mut chain = std::process::Command::new("cmd").raw_arg(&line).spawn().unwrap();
            let root = chain.id() as i32;
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut detector = crate::agents::Detector::new(AgentProcs::default());
            // The whole chain is up once its agent runs.
            while unsafe { processes() }.iter().all(|(_, _, n)| !n.eq_ignore_ascii_case("claude.exe")) {
                assert!(Instant::now() < deadline, "the chain did not start");
                std::thread::sleep(Duration::from_millis(100));
            }
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(detector.walk(1, root).is_some(), found, "{depth} deep");
            let _ = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &root.to_string()]).output();
            chain.wait().unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
