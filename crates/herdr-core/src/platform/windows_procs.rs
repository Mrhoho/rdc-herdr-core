//! Windows: processes through a ToolHelp snapshot. A pseudo console has no
//! process groups: a walk's "group" is the program in front and everything
//! it started. A kept walk holds while its agent runs with the same start
//! time; a walk that found none is trusted for a few rounds.

use crate::agents::{Found, Proc, Procs, SETTLE_ROUNDS, Watch};
use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::Threading::*;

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
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
        if h.is_null() {
            return None;
        }
        let h = OwnedHandle::from_raw_handle(h as RawHandle);
        let (mut created, mut exited, mut kernel, mut user) = (zeroed(), zeroed(), zeroed(), zeroed());
        if GetProcessTimes(h.as_raw_handle() as HANDLE, &mut created, &mut exited, &mut kernel, &mut user) == 0 {
            return None;
        }
        let mut code = 0u32;
        if GetExitCodeProcess(h.as_raw_handle() as HANDLE, &mut code) == 0 || code != STILL_ACTIVE as u32 {
            return None;
        }
        let created: FILETIME = created;
        Some((created.dwHighDateTime as u64) << 32 | created.dwLowDateTime as u64)
    }
}

impl Procs for AgentProcs {
    fn stat(&mut self, pid: i32) -> Option<Proc> {
        // The first process a walk reads is its root (the program in front).
        if self.root == 0 {
            self.root = pid;
        }
        // Processes another user runs can't be opened for their times.
        Some(Proc { pgid: self.root, mine: true, start: started(pid)? })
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
        self.kept.insert(id, found.map(|f| (f.pid, f.start)));
    }

    fn forget(&mut self, id: u32) {
        self.root = 0;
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
}
