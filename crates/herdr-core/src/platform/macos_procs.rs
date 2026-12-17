//! macOS: processes through libproc, kept walks checked by kernel events.
//! Every group member a walk visits is watched (`EVFILT_PROC`) before its
//! children are read; the agent found only for exec and exit, since agents
//! fork all the time. One thread blocks in `kevent` and notes, per terminal,
//! what changed, so a round with no change makes no system call (polling
//! `kevent` each round would wake the core each round).
//!
//! Only the agent's exec or exit, or the leader's exec, walks again at once.
//! Other members' forks and execs (a build's compilers) walk again once the
//! last walk has settled, and their exits not at all: a process leaving can
//! neither start an agent nor end the one found. Without the reader (it
//! ended) or a watch (registration failed), a kept walk is trusted only
//! until it has settled.

use crate::agents::{Found, Proc, Procs, SETTLE_ROUNDS, Watch};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// A watch's `udata`: the terminal in the low 32 bits, and what the process is to its walk.
const LEADER: usize = 1 << 32;
const AGENT: usize = 1 << 33;

/// What a terminal's watched processes did since the last round.
#[derive(Clone, Copy, Default)]
struct Changed {
    /// The agent exec'd or exited, or the leader exec'd: walk again now.
    hard: bool,
    /// Other members forked or exec'd: walk again once settled.
    settle: bool,
}

/// The reader's state. It closes the queue itself only when told to stop.
const RUNNING: u8 = 0;
const STOPPING: u8 = 1;
const ENDED: u8 = 2;

#[derive(Default)]
struct Shared {
    pending: AtomicBool,
    state: AtomicU8,
    changed: Mutex<HashMap<u32, Changed>>,
}

/// The kqueue and its reader thread, which ends when this is dropped.
struct Queue {
    fd: i32,
    shared: Arc<Shared>,
}

/// `EVFILT_USER` ident that tells the reader to stop.
const STOP: usize = 1;

impl Queue {
    fn new() -> Option<Queue> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return None;
        }
        let stop = event(STOP, libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0, 0);
        if unsafe { libc::kevent(fd, &stop, 1, std::ptr::null_mut(), 0, std::ptr::null()) } != 0 {
            unsafe { libc::close(fd) };
            return None;
        }
        let shared = Arc::new(Shared::default());
        let reader = shared.clone();
        let spawned = std::thread::Builder::new().name("agent-watch".into()).spawn(move || read(fd, &reader));
        if spawned.is_err() {
            unsafe { libc::close(fd) };
            return None;
        }
        Some(Queue { fd, shared })
    }

    fn reading(&self) -> bool {
        self.shared.state.load(Ordering::Acquire) == RUNNING
    }

    /// Applies `changes`; false when one failed for a process still there.
    fn change(&self, changes: &[libc::kevent]) -> bool {
        if changes.is_empty() {
            return true;
        }
        // EV_RECEIPT: each change answers for itself, and no pending event is taken.
        let mut out = vec![event(0, 0, 0, 0, 0); changes.len()];
        let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let n = unsafe {
            libc::kevent(self.fd, changes.as_ptr(), changes.len() as i32, out.as_mut_ptr(), out.len() as i32, &zero)
        };
        // A process gone meanwhile (ESRCH, or ENOENT when unwatching) is no failure.
        n >= 0
            && out[..n as usize]
                .iter()
                .all(|e| e.flags & libc::EV_ERROR == 0 || matches!(e.data as i32, 0 | libc::ESRCH | libc::ENOENT))
    }

    /// Watches `pid` for terminal `id`'s walk; `role` is `LEADER`, `AGENT` or 0.
    fn watch(&self, pid: i32, id: u32, role: usize) -> bool {
        let mut notes = libc::NOTE_EXEC | libc::NOTE_EXIT;
        if role != AGENT {
            notes |= libc::NOTE_FORK;
        }
        let mut e = event(pid as usize, libc::EVFILT_PROC, libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT, notes, id);
        e.udata = (id as usize | role) as *mut libc::c_void;
        self.change(&[e])
    }

    fn unwatch(&self, pids: &[i32]) {
        let changes: Vec<_> = pids
            .iter()
            .map(|p| event(*p as usize, libc::EVFILT_PROC, libc::EV_DELETE | libc::EV_RECEIPT, 0, 0))
            .collect();
        self.change(&changes);
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let told = self.shared.state.compare_exchange(RUNNING, STOPPING, Ordering::AcqRel, Ordering::Acquire);
        if told.is_ok() {
            // The reader closes the queue once it has seen this.
            let stop = event(STOP, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0);
            unsafe { libc::kevent(self.fd, &stop, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        } else {
            unsafe { libc::close(self.fd) }; // The reader ended on its own and left it.
        }
    }
}

fn event(ident: usize, filter: i16, flags: u16, fflags: u32, id: u32) -> libc::kevent {
    libc::kevent { ident, filter, flags, fflags, data: 0, udata: id as usize as *mut libc::c_void }
}

/// What one event means for its terminal's walk.
fn changed(udata: usize, fflags: u32) -> Changed {
    let exec = fflags & libc::NOTE_EXEC != 0;
    let exit = fflags & libc::NOTE_EXIT != 0;
    Changed {
        hard: (udata & AGENT != 0 && (exec || exit)) || (udata & LEADER != 0 && exec),
        settle: exec || fflags & libc::NOTE_FORK != 0,
    }
}

fn read(fd: i32, shared: &Shared) {
    let mut buf = [event(0, 0, 0, 0, 0); 64];
    loop {
        let n = unsafe { libc::kevent(fd, std::ptr::null(), 0, buf.as_mut_ptr(), buf.len() as i32, std::ptr::null()) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let mut pending = shared.changed.lock().unwrap_or_else(|e| e.into_inner());
        let mut any = false;
        for e in &buf[..n as usize] {
            if e.filter == libc::EVFILT_USER {
                drop(pending);
                unsafe { libc::close(fd) };
                return;
            }
            let now = changed(e.udata as usize, e.fflags);
            if now.hard || now.settle {
                let c = pending.entry(e.udata as usize as u32).or_default();
                c.hard |= now.hard;
                c.settle |= now.settle;
                any = true;
            }
        }
        drop(pending);
        if any {
            shared.pending.store(true, Ordering::Release);
        }
    }
    eprintln!("core: agent_watch_ended");
    // Told to stop meanwhile: the queue is ours to close after all.
    if shared.state.compare_exchange(RUNNING, ENDED, Ordering::AcqRel, Ordering::Acquire).is_err() {
        unsafe { libc::close(fd) };
    }
}

/// A terminal's last walk as watched.
#[derive(Default)]
struct Watched {
    pids: Vec<i32>,
    /// A member could not be watched: trusted only until settled.
    unwatched: bool,
}

/// Processes through libproc; a terminal's watched members and changes.
pub struct AgentProcs {
    queue: Option<Queue>,
    me: u32,
    watched: HashMap<u32, Watched>,
    changed: HashMap<u32, Changed>,
}

impl Default for AgentProcs {
    fn default() -> Self {
        let queue = Queue::new();
        if queue.is_none() {
            eprintln!("core: agent_watch_unavailable");
        }
        AgentProcs { queue, me: unsafe { libc::geteuid() }, watched: HashMap::new(), changed: HashMap::new() }
    }
}

impl AgentProcs {
    fn watch(&mut self, id: u32, pid: i32, role: usize) {
        let Some(q) = &self.queue else { return };
        let ok = q.watch(pid, id, role);
        let w = self.watched.entry(id).or_default();
        if !w.pids.contains(&pid) {
            w.pids.push(pid);
        }
        w.unwatched |= !ok;
    }
}

impl Procs for AgentProcs {
    fn stat(&mut self, pid: i32) -> Option<Proc> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        if unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) } != size {
            return None;
        }
        Some(Proc {
            pgid: info.pbi_pgid as i32,
            mine: info.pbi_uid == self.me,
            start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        })
    }

    fn names(&mut self, pid: i32) -> [String; 2] {
        let mut name = [0u8; 256];
        let n = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
        let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let p = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        [
            String::from_utf8_lossy(&name[..n.max(0) as usize]).into_owned(),
            String::from_utf8_lossy(&path[..p.max(0) as usize]).into_owned(),
        ]
    }

    fn argv(&mut self, pid: i32) -> Vec<String> {
        crate::foreground::procargs_head(pid, 8)
    }

    fn children(&mut self, pid: i32, out: &mut Vec<i32>) {
        let mut buf = [0i32; 64];
        // Unlike proc_pidinfo, this returns a pid count, not bytes.
        let n = unsafe { libc::proc_listchildpids(pid, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf) as i32) };
        out.extend(buf.iter().take(n.clamp(0, 64) as usize).filter(|p| **p > 0));
    }

    fn visiting(&mut self, id: u32, pid: i32) {
        // A walk visits its leader first.
        let leader = self.watched.get(&id).is_none_or(|w| w.pids.is_empty());
        self.watch(id, pid, if leader { LEADER } else { 0 });
    }

    fn found(&mut self, id: u32, pid: i32) {
        self.watch(id, pid, AGENT);
    }
}

impl Watch for AgentProcs {
    fn round(&mut self) {
        let Some(q) = &self.queue else { return };
        if !q.shared.pending.swap(false, Ordering::Acquire) {
            return;
        }
        let mut changed = q.shared.changed.lock().unwrap_or_else(|e| e.into_inner());
        // A late event for a walk already forgotten is dropped.
        for (id, c) in changed.drain().filter(|(id, _)| self.watched.contains_key(id)) {
            let mine = self.changed.entry(id).or_default();
            mine.hard |= c.hard;
            mine.settle |= c.settle;
        }
    }

    fn holds(&mut self, id: u32, _found: Option<&Found>, since: u64) -> bool {
        let watched = self.queue.as_ref().is_some_and(Queue::reading)
            && self.watched.get(&id).is_some_and(|w| !w.unwatched && !w.pids.is_empty());
        if !watched {
            return since < SETTLE_ROUNDS;
        }
        let c = self.changed.get(&id).copied().unwrap_or_default();
        !c.hard && (!c.settle || since < SETTLE_ROUNDS)
    }

    fn forget(&mut self, id: u32) {
        self.changed.remove(&id);
        if let (Some(q), Some(w)) = (&self.queue, self.watched.remove(&id)) {
            q.unwatch(&w.pids);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::Detector;
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn only_the_agent_and_the_leaders_exec_walk_again_at_once() {
        let (exec, exit, fork) = (libc::NOTE_EXEC, libc::NOTE_EXIT, libc::NOTE_FORK);
        let hard = |udata, flags| changed(udata, flags).hard;
        let settle = |udata, flags| changed(udata, flags).settle;
        assert!(hard(AGENT | 7, exec) && hard(AGENT | 7, exit) && hard(LEADER | 7, exec));
        assert!(!hard(LEADER | 7, exit) && !hard(7, exec) && !hard(7, exit) && !hard(LEADER | 7, fork));
        assert!(settle(7, exec) && settle(7, fork) && settle(LEADER | 7, fork));
        assert!(!settle(7, exit) && !hard(7, exit), "a member leaving changes nothing");
    }

    /// A scratch dir with `claude`, a link to sleep: a process the OS names claude.
    struct Bin(std::path::PathBuf);
    impl Bin {
        fn new() -> Bin {
            let dir = std::env::temp_dir().join(format!("hc-agents-{}", crate::platform::random_hex()));
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink("/bin/sleep", dir.join("claude")).unwrap();
            Bin(dir)
        }
        fn claude(&self) -> String {
            self.0.join("claude").display().to_string()
        }
    }
    impl Drop for Bin {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `sh -c script` as the leader of its own process group, killed with
    /// the group when dropped (also when a test fails).
    struct Group(Child);
    impl Group {
        fn leader(&self) -> i32 {
            self.0.id() as i32
        }
    }
    impl Drop for Group {
        fn drop(&mut self) {
            unsafe { libc::killpg(self.leader(), libc::SIGKILL) };
            let _ = self.0.wait();
        }
    }

    fn group(script: &str) -> Group {
        Group(Command::new("/bin/sh").args(["-c", script]).stdin(Stdio::piped()).process_group(0).spawn().unwrap())
    }

    /// Rounds 50 ms apart until `ok` (at most 5 s): how many it took.
    fn rounds(d: &mut Detector<AgentProcs>, group: i32, mut ok: impl FnMut(Option<Found>) -> bool) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(5);
        for n in 1.. {
            std::thread::sleep(Duration::from_millis(50));
            d.round(&[1]);
            if ok(d.detect(1, group, false)) {
                return n;
            }
            assert!(Instant::now() < deadline, "not within 5 s");
        }
        unreachable!()
    }

    #[test]
    fn a_kept_walk_holds_until_its_leader_execs_an_agent() {
        let bin = Bin::new();
        let mut child = group(&format!("read go; exec {} 30", bin.claude()));
        let leader = child.leader();
        let mut d = Detector::new(AgentProcs::default());
        // Nothing changes: walked once, also long past settling (without events it would walk every 4 rounds).
        for _ in 0..3 * SETTLE_ROUNDS {
            std::thread::sleep(Duration::from_millis(20));
            d.round(&[1]);
            assert_eq!(d.detect(1, leader, false), None);
        }
        assert_eq!(d.walks, 1);
        child.0.stdin.take().unwrap().write_all(b"go\n").unwrap();
        let took = rounds(&mut d, leader, |f| f.is_some_and(|f| f.key == "claude" && f.pid == leader));
        assert!(took < SETTLE_ROUNDS, "seen by its own event, not by settling: {took} rounds");
    }

    #[test]
    fn the_agent_ending_under_its_wrapper_is_seen_at_once() {
        let bin = Bin::new();
        let child = group(&format!("{} 0.5; read never", bin.claude()));
        let leader = child.leader();
        let mut d = Detector::new(AgentProcs::default());
        rounds(&mut d, leader, |f| f.is_some_and(|f| f.key == "claude"));
        let walks = d.walks;
        // Its exit is the event; the wrapper stays in front.
        let took = rounds(&mut d, leader, |f| f.is_none());
        assert!(d.walks == walks + 1, "{took} rounds, {} walks", d.walks);
    }

    #[test]
    fn a_busy_group_is_walked_only_once_settled() {
        // A build's churn, no agent: processes forked, exec'd and gone all the time.
        let child = group("while :; do /usr/bin/true; /bin/sleep 0.01; done");
        let leader = child.leader();
        let mut d = Detector::new(AgentProcs::default());
        let rounds = 4 * SETTLE_ROUNDS;
        for _ in 0..rounds {
            std::thread::sleep(Duration::from_millis(50));
            d.round(&[1]);
            assert_eq!(d.detect(1, leader, false), None);
        }
        // Every round had changes: walked every SETTLE_ROUNDS, not each round.
        assert!(d.walks <= 1 + rounds / SETTLE_ROUNDS, "{} walks in {rounds} rounds", d.walks);
    }

    #[test]
    fn without_its_reader_or_a_watch_a_kept_walk_only_holds_until_settled() {
        let child = group("read never");
        let leader = child.leader();
        let mut d = Detector::new(AgentProcs::default());
        for _ in 0..2 {
            d.round(&[1]);
            d.detect(1, leader, false);
        }
        assert_eq!(d.walks, 1);
        assert!(d.watch().holds(1, None, SETTLE_ROUNDS));
        let shared = d.watch().queue.as_ref().unwrap().shared.clone();
        shared.state.store(ENDED, Ordering::Release);
        assert!(d.watch().holds(1, None, SETTLE_ROUNDS - 1), "the reader ended");
        assert!(!d.watch().holds(1, None, SETTLE_ROUNDS));
        shared.state.store(RUNNING, Ordering::Release);
        d.watch().watched.get_mut(&1).unwrap().unwatched = true;
        assert!(!d.watch().holds(1, None, SETTLE_ROUNDS), "a member could not be watched");
        assert!(!d.watch().holds(2, None, SETTLE_ROUNDS), "nothing watched for it");
    }
}
