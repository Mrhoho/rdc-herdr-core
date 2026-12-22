//! Windows: processes through a ToolHelp snapshot. A pseudo console has no
//! process groups: a walk's "group" is the program in front and everything
//! it started. A kept walk holds while its agent runs with the same start
//! time. Windows keeps a parent's pid in its children after the parent ends,
//! and reuses pids: a "child" started before its parent is another process's,
//! and not walked.
//!
//! A snapshot lists every process on the machine (milliseconds, whatever the
//! terminals do), so a round takes one at most, and an idle terminal must not
//! ask for one often. A walk that found no agent is done again within
//! `SETTLE_ROUNDS` once the terminal's job gained or lost a process, or when
//! that is not known. While its job stays the same only a program that left
//! the job (`CREATE_BREAKAWAY_FROM_JOB`, an administrator's) can be new: the
//! walk is then done again ever more rarely, up to `QUIET_ROUNDS` apart, but
//! within `SETTLE_ROUNDS` once the terminal printed something: a program that
//! draws is not idle, and an agent draws as it starts.
//! These walks fall on the same rounds in every terminal, and share the
//! snapshot. A shell alone in its job is not walked at all (`at_prompt`).

use crate::agents::{Found, Proc, Procs, SETTLE_ROUNDS, Watch};
use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;

/// The longest a walk that found none is kept in a terminal whose job stays
/// the same (16 s). A power of two, as `SETTLE_ROUNDS`: rounds coincide.
const QUIET_ROUNDS: u64 = 32;

/// What the holder says of a terminal's job.
struct Members {
    now: Option<u64>,
    /// The round it last changed.
    changed: u64,
    /// When the terminal last printed, and the round that told it.
    output: Option<Instant>,
    printed: u64,
    seen: u64,
}

#[derive(Default)]
pub struct AgentProcs {
    /// The walk under way: its root stands in for a group.
    root: i32,
    /// This round's (parent, pid, exe name) of every process, once asked for.
    snapshot: Option<Vec<(u32, u32, String)>>,
    /// Terminal → the agent its last walk found (pid, start), or the round
    /// of a walk that found none.
    kept: HashMap<u32, Result<(i32, u64), u64>>,
    /// The walk under way: the start time of each process it read.
    starts: HashMap<i32, u64>,
    members: HashMap<u32, Members>,
    round: u64,
    /// Snapshots taken so far.
    snapshots: u64,
}

impl AgentProcs {
    fn snapshot(&mut self) -> &[(u32, u32, String)] {
        self.snapshot.get_or_insert_with(|| {
            self.snapshots += 1;
            unsafe { processes() }
        })
    }

    /// Whether terminal `id`'s walk of round `walked`, which found none, is due again.
    fn due(&self, id: u32, walked: u64) -> bool {
        let every = match self.members.get(&id) {
            Some(m) if m.now.is_some() && m.printed <= walked => {
                let quiet = (self.round - m.changed).clamp(SETTLE_ROUNDS, QUIET_ROUNDS);
                1 << quiet.ilog2() // rounded down to a power of two
            }
            _ => SETTLE_ROUNDS,
        };
        self.round.is_multiple_of(every)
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
    fn members(&mut self, id: u32, now: Option<u64>, output: Option<Instant>) {
        let round = self.round + 1; // told before the round
        let m = self.members.entry(id).or_insert(Members { now, changed: round, output, printed: 0, seen: round });
        if m.now != now {
            (m.now, m.changed) = (now, round);
        }
        if m.output != output {
            (m.output, m.printed) = (output, round);
        }
        m.seen = round;
    }

    fn round(&mut self) {
        self.round += 1;
        self.snapshot = None;
        self.members.retain(|_, m| m.seen == self.round);
    }

    fn holds(&mut self, id: u32, _found: Option<&Found>, _since: u64) -> bool {
        match self.kept.get(&id) {
            Some(Ok((pid, start))) => started(*pid) == Some(*start),
            Some(Err(walked)) => !self.due(id, *walked),
            None => false,
        }
    }

    fn walked(&mut self, id: u32, _group: i32, found: Option<&Found>) {
        self.root = 0;
        self.starts.clear();
        self.kept.insert(id, found.map(|f| (f.pid, f.start)).ok_or(self.round));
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
    use crate::agents::Detector;
    use std::time::Duration;

    /// Rounds over `terms` (all with the program `front` in front), each
    /// terminal's holder saying what `members` gives for (terminal, round),
    /// and the terminal printing in each round `prints` names.
    /// Returns the rounds that took a snapshot, and how many each terminal walked.
    fn rounds(
        terms: u32,
        rounds: u64,
        front: i32,
        members: impl Fn(u32, u64) -> Option<u64>,
        prints: impl Fn(u32, u64) -> bool,
    ) -> (Vec<u64>, HashMap<u32, Vec<u64>>) {
        let mut d = Detector::new(AgentProcs::default());
        let (mut taken, mut walked) = (Vec::new(), HashMap::<u32, Vec<u64>>::new());
        let ids: Vec<u32> = (1..=terms).collect();
        let (start, mut output) = (Instant::now(), HashMap::new());
        for round in 1..=rounds {
            // Terminal n starts at round n: their first walks do not coincide.
            let live = &ids[..ids.len().min(round as usize)];
            for &id in live {
                if prints(id, round) {
                    output.insert(id, start + Duration::from_millis(500 * round));
                }
                d.members(id, members(id, round), output.get(&id).copied());
            }
            d.round(live);
            let before = d.watch().snapshots;
            for &id in live {
                if d.ask(id, front, false).is_none() {
                    assert_eq!(d.walk(id, front), None);
                    walked.entry(id).or_default().push(round);
                }
            }
            match d.watch().snapshots - before {
                0 => {}
                1 => taken.push(round),
                n => panic!("{n} snapshots in round {round}"),
            }
        }
        (taken, walked)
    }

    fn silent(_: u32, _: u64) -> bool {
        false
    }

    /// A program that is no agent and starts nothing, to have in front.
    struct Idle(std::process::Child, std::path::PathBuf);
    impl Idle {
        fn new(name: &str) -> Idle {
            let dir = std::env::temp_dir().join(format!("ns-idle-{name}-{}", std::process::id()));
            Idle(waiting(&dir, "idle.exe"), dir)
        }
        fn pid(&self) -> i32 {
            self.0.id() as i32
        }
    }
    impl Drop for Idle {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    #[test]
    fn idle_terminals_share_a_rare_snapshot_however_many_they_are() {
        let idle = Idle::new("share");
        let quiet = |id: u32, _| Some(id as u64);
        // Ten minutes of rounds.
        let (one, _) = rounds(1, 1200, idle.pid(), quiet, silent);
        let (many, walked) = rounds(12, 1200, idle.pid(), quiet, silent);
        // Past the start, one each QUIET_ROUNDS, and the same ones for all.
        let settled = |taken: &[u64]| taken.iter().copied().filter(|r| *r > 100).collect::<Vec<_>>();
        let expected: Vec<u64> = (101..=1200u64).filter(|r| r.is_multiple_of(QUIET_ROUNDS)).collect();
        assert_eq!(settled(&one), expected);
        assert_eq!(settled(&many), expected, "no more for 12 terminals than for one");
        assert!(walked.values().all(|w| settled(w) == expected), "{walked:?}");
        // While they start: each one's first walk, and the shared ones between.
        assert!(many.len() - expected.len() <= 12 + 100 / SETTLE_ROUNDS as usize, "{many:?}");
    }

    #[test]
    fn a_change_in_a_terminals_job_is_walked_as_soon_as_ever() {
        let idle = Idle::new("change");
        // Quiet for long, then a process joins terminal 1's job at `at`:
        // walked within SETTLE_ROUNDS, terminal 2 is not.
        for at in (700..700 + QUIET_ROUNDS).step_by(5) {
            let (_, walked) = rounds(2, 740, idle.pid(), |id, round| Some((id == 1 && round >= at) as u64), silent);
            let next = walked[&1].iter().find(|r| **r >= at).unwrap();
            assert!(next - at < SETTLE_ROUNDS, "changed at {at}, walked at {next}");
            assert!(walked[&2].iter().all(|r| *r < 100 || r.is_multiple_of(QUIET_ROUNDS)), "{walked:?}");
        }
    }

    #[test]
    fn a_job_that_is_not_known_or_keeps_changing_is_walked_as_before_by_shared_snapshots() {
        let idle = Idle::new("unknown");
        for members in [|_: u32, _: u64| None, |_: u32, round: u64| Some(round)] {
            let (taken, walked) = rounds(6, 400, idle.pid(), members, silent);
            for walks in walked.values() {
                assert!(walks.windows(2).all(|w| w[1] - w[0] <= SETTLE_ROUNDS), "{walks:?}");
            }
            assert!(taken.iter().all(|r| *r < 10 || r.is_multiple_of(SETTLE_ROUNDS)), "{taken:?}");
        }
    }

    #[test]
    fn a_program_that_left_the_job_waits_no_longer_than_the_job_was_quiet() {
        let idle = Idle::new("left");
        let (_, walked) = rounds(1, 400, idle.pid(), |_, _| Some(1), silent);
        for w in walked[&1].windows(2) {
            // Started right after walk w[0], in a job unchanged since round 1.
            assert!(w[1] - w[0] <= (w[1] - 1).clamp(SETTLE_ROUNDS, QUIET_ROUNDS), "{w:?}");
        }
    }

    #[test]
    fn output_is_walked_as_soon_as_a_change_in_the_job() {
        let idle = Idle::new("output");
        // The job never changes: an agent that left it is told by its drawing.
        for at in (700..700 + QUIET_ROUNDS).step_by(5) {
            let (_, walked) = rounds(2, 740, idle.pid(), |_, _| Some(1), |id, round| id == 1 && round == at);
            let next = walked[&1].iter().find(|r| **r >= at).unwrap();
            assert!(next - at < SETTLE_ROUNDS, "printed at {at}, walked at {next}");
            assert!(walked[&2].iter().all(|r| *r < 100 || r.is_multiple_of(QUIET_ROUNDS)), "{walked:?}");
        }
    }

    #[test]
    fn output_adds_one_walk_and_a_steady_one_no_more_than_a_changing_job() {
        let idle = Idle::new("steady");
        let settled = |every: u64, terms: u32| {
            let prints = |id: u32, round: u64| (round + id as u64).is_multiple_of(every);
            let (taken, _) = rounds(terms, 1300, idle.pid(), |_, _| Some(1), prints);
            taken.into_iter().filter(|r| *r > 100).count() as u64
        };
        // Ten minutes of rounds. Once a minute: one more snapshot each time.
        let quiet = 1200 / QUIET_ROUNDS;
        assert!(settled(120, 1) <= quiet + 1 + 1200 / 120);
        // Every round, in one terminal or many: one each SETTLE_ROUNDS.
        assert_eq!(settled(1, 1), 1200 / SETTLE_ROUNDS);
        assert_eq!(settled(1, 6), 1200 / SETTLE_ROUNDS);
    }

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
        procs.snapshot = Some(table);
        assert_eq!(crate::agents::walk(&mut procs, 1, parent.id() as i32), None);
        procs.walked(1, 0, None);
        // Started after it, the same child is its.
        // Another copy: the first one's file is in use while it runs.
        let mut younger = waiting(&dir.join("again"), "codex.exe");
        let table = vec![(1, parent.id(), "host.exe".into()), (parent.id(), younger.id(), "codex.exe".into())];
        procs.snapshot = Some(table);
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
