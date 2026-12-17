//! Linux: processes through /proc. Without process events for an
//! unprivileged user, a kept walk is checked each round instead: the agent
//! found by one read of its `stat` (kept open, so a gone process fails the
//! read and a reused pid is never mistaken for it); a group with none is
//! walked again once settled.

use crate::agents::{Found, Proc, Procs, SETTLE_ROUNDS, Watch};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::time::{Duration, Instant};

/// How a terminal's last walk is checked.
enum Kept {
    /// The agent's `stat` and what it said then: (pgid, start, name).
    Agent(File, Proc, String),
    /// No agent.
    Nothing,
}

/// One read of /proc's (ppid, pid) pairs, for kernels without
/// `/proc/<pid>/task/<tid>/children`: at most every 5 s, 4096 entries.
struct Scan {
    at: Instant,
    pairs: Vec<(i32, i32)>,
}

pub struct AgentProcs {
    kept: HashMap<u32, Kept>,
    /// The kernel lists children (`/proc/<pid>/task/<tid>/children`); else `/proc` is scanned.
    children_files: bool,
    scan: Option<Scan>,
}

impl Default for AgentProcs {
    fn default() -> Self {
        let me = std::process::id();
        let children_files = std::path::Path::new(&format!("/proc/{me}/task/{me}/children")).exists();
        AgentProcs { kept: HashMap::new(), children_files, scan: None }
    }
}

/// `/proc/<pid>/stat`: (pgid, start, name). The name can hold spaces and
/// parentheses: the fields start after the last `)`.
fn parse_stat(text: &str) -> Option<(i32, u64, i32, String)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text.get(open + 1..close)?.to_string();
    let fields: Vec<&str> = text.get(close + 2..)?.split(' ').collect();
    // fields[0] is field 3 (state): ppid is 4, pgrp 5, starttime 22.
    Some((fields.get(2)?.parse().ok()?, fields.get(19)?.parse().ok()?, fields.get(1)?.parse().ok()?, name))
}

fn read_stat(pid: i32) -> Option<(i32, u64, i32, String)> {
    parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

impl AgentProcs {
    fn scanned_children(&mut self, pid: i32, out: &mut Vec<i32>) {
        if self.scan.as_ref().is_none_or(|s| s.at.elapsed() >= Duration::from_secs(5)) {
            let mut pairs = Vec::new();
            if let Ok(dir) = std::fs::read_dir("/proc") {
                for entry in dir.flatten().take(4096) {
                    let Some(p) = entry.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
                    if let Some((_, _, ppid, _)) = read_stat(p) {
                        pairs.push((ppid, p));
                    }
                }
            }
            self.scan = Some(Scan { at: Instant::now(), pairs });
        }
        let pairs = self.scan.as_ref().map_or(&[][..], |s| &s.pairs);
        out.extend(pairs.iter().filter(|(pp, _)| *pp == pid).map(|(_, p)| *p).take(64));
    }
}

impl Procs for AgentProcs {
    fn stat(&mut self, pid: i32) -> Option<Proc> {
        let (pgid, start, _, _) = read_stat(pid)?;
        let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        Some(Proc { pgid, mine: uid == unsafe { libc::geteuid() }, start })
    }

    fn names(&mut self, pid: i32) -> [String; 2] {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim_end().to_string();
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).map(|p| p.display().to_string()).unwrap_or_default();
        [comm, exe]
    }

    fn argv(&mut self, pid: i32) -> Vec<String> {
        // The leading words only: a command line can be megabytes.
        let mut raw = Vec::new();
        if let Ok(file) = File::open(format!("/proc/{pid}/cmdline")) {
            let _ = std::io::Read::read_to_end(&mut std::io::Read::take(file, 16 << 10), &mut raw);
        }
        raw.split(|b| *b == 0)
            .filter(|a| !a.is_empty())
            .take(8)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect()
    }

    fn children(&mut self, pid: i32, out: &mut Vec<i32>) {
        if !self.children_files {
            return self.scanned_children(pid, out);
        }
        // A process gone meanwhile has none.
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
        let before = out.len();
        for task in tasks.flatten() {
            if let Ok(text) = std::fs::read_to_string(task.path().join("children")) {
                out.extend(text.split_whitespace().filter_map(|p| p.parse::<i32>().ok()));
            }
        }
        out.truncate(before + 64);
    }
}

impl Watch for AgentProcs {
    fn holds(&mut self, id: u32, _found: Option<&Found>, since: u64) -> bool {
        let Some(kept) = self.kept.get(&id) else { return false };
        match kept {
            Kept::Agent(file, then, name) => {
                let mut buf = [0u8; 512];
                let Ok(n) = file.read_at(&mut buf, 0) else { return false };
                parse_stat(&String::from_utf8_lossy(&buf[..n]))
                    .is_some_and(|(pgid, start, _, now)| pgid == then.pgid && start == then.start && now == *name)
            }
            Kept::Nothing => since < SETTLE_ROUNDS,
        }
    }

    fn walked(&mut self, id: u32, _group: i32, found: Option<&Found>) {
        let kept = match found {
            Some(f) => {
                let Ok(file) = File::open(format!("/proc/{}/stat", f.pid)) else { return };
                let mut buf = [0u8; 512];
                let Some((pgid, start, _, name)) =
                    file.read_at(&mut buf, 0).ok().and_then(|n| parse_stat(&String::from_utf8_lossy(&buf[..n])))
                else {
                    return;
                };
                // Read after the walk: a process gone or reused meanwhile is walked again next round.
                if start != f.start {
                    return;
                }
                Kept::Agent(file, Proc { pgid, mine: true, start }, name)
            }
            None => Kept::Nothing,
        };
        self.kept.insert(id, kept);
    }

    fn forget(&mut self, id: u32) {
        self.kept.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_fields_come_after_the_last_parenthesis() {
        let line = "42 (a) b (c)) S 7 40 40 34816 40 4194560 1 0 0 0 0 0 0 0 20 0 1 0 8373473104 1 2";
        assert_eq!(parse_stat(line), Some((40, 8373473104, 7, "a) b (c)".into())));
        assert_eq!(parse_stat("42 (x) S 1"), None);
    }

    #[test]
    fn children_are_listed_by_the_kernel_or_by_a_scan_and_a_gone_process_has_none() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let (me, pid) = (std::process::id() as i32, child.id() as i32);
        for files in [AgentProcs::default().children_files, false] {
            let mut procs = AgentProcs { children_files: files, ..AgentProcs::default() };
            let mut out = Vec::new();
            procs.children(me, &mut out);
            assert!(out.contains(&pid), "files {files}: {out:?}");
            assert_eq!(procs.scan.is_some(), !files, "a scan only without the kernel's lists");
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let mut procs = AgentProcs::default();
        let mut out = Vec::new();
        procs.children(pid, &mut out);
        assert!(out.is_empty() && procs.scan.is_none(), "gone: nothing, and no scan");
    }

    #[test]
    fn a_group_without_an_agent_is_walked_again_once_settled() {
        let mut procs = AgentProcs::default();
        procs.walked(1, 1, None);
        assert!(procs.holds(1, None, SETTLE_ROUNDS - 1));
        assert!(!procs.holds(1, None, SETTLE_ROUNDS));
    }

    #[test]
    fn a_kept_agent_fails_its_check_once_it_is_gone() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        let mut procs = AgentProcs::default();
        let start = procs.stat(pid).unwrap().start;
        let found = Found { key: "claude", pid, start };
        procs.walked(1, pid, Some(&found));
        assert!(procs.holds(1, Some(&found), 1));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!procs.holds(1, Some(&found), 1));
    }
}
