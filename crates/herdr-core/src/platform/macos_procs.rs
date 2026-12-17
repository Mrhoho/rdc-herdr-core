//! macOS: processes through libproc, kept walks checked by kernel events.
//! Every group member a walk visits is watched (`EVFILT_PROC`) before its
//! children are read; the agent found only for exec and exit, since agents
//! fork all the time. One thread blocks in `kevent` and marks the terminals
//! whose processes changed, so a round with no change makes no system call
//! (polling `kevent` each round would wake the core each round).

use crate::agents::{Found, Proc, Procs, SETTLE_ROUNDS, Watch};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// What happened to a terminal's watched processes since the last round.
#[derive(Clone, Copy, Default)]
struct Changed {
    /// An exec or an exit: walk again now.
    hard: bool,
    /// Only forks: walk again once the last walk has settled.
    forked: bool,
}

#[derive(Default)]
struct Shared {
    pending: AtomicBool,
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

    fn change(&self, changes: &[libc::kevent]) {
        if changes.is_empty() {
            return;
        }
        // EV_RECEIPT: each change answers for itself (a gone process is not an error here).
        let mut out = vec![event(0, 0, 0, 0, 0); changes.len()];
        let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe {
            libc::kevent(self.fd, changes.as_ptr(), changes.len() as i32, out.as_mut_ptr(), out.len() as i32, &zero)
        };
    }

    fn watch(&self, pid: i32, id: u32, forks: bool) {
        let mut notes = libc::NOTE_EXEC | libc::NOTE_EXIT;
        if forks {
            notes |= libc::NOTE_FORK;
        }
        self.change(&[event(
            pid as usize,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT,
            notes,
            id,
        )]);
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
        // The reader closes the queue once it has seen this.
        let stop = event(STOP, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0);
        unsafe { libc::kevent(self.fd, &stop, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    }
}

fn event(ident: usize, filter: i16, flags: u16, fflags: u32, id: u32) -> libc::kevent {
    libc::kevent { ident, filter, flags, fflags, data: 0, udata: id as usize as *mut libc::c_void }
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
        let mut changed = shared.changed.lock().unwrap_or_else(|e| e.into_inner());
        for e in &buf[..n as usize] {
            if e.filter == libc::EVFILT_USER {
                drop(changed);
                unsafe { libc::close(fd) };
                return;
            }
            let c = changed.entry(e.udata as usize as u32).or_default();
            if e.fflags & (libc::NOTE_EXEC | libc::NOTE_EXIT) != 0 {
                c.hard = true;
            } else {
                c.forked = true;
            }
        }
        drop(changed);
        shared.pending.store(true, Ordering::Release);
    }
    eprintln!("core: agent_watch_ended");
}

/// Processes through libproc; a terminal's watched members and changes.
pub struct AgentProcs {
    queue: Option<Queue>,
    me: u32,
    watched: HashMap<u32, Vec<i32>>,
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
        let mut argv = crate::foreground::procargs(pid).map(|(argv, _)| argv).unwrap_or_default();
        argv.truncate(8);
        argv
    }

    fn children(&mut self, pid: i32, out: &mut Vec<i32>) {
        let mut buf = [0i32; 64];
        // Unlike proc_pidinfo, this returns a pid count, not bytes.
        let n = unsafe { libc::proc_listchildpids(pid, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf) as i32) };
        out.extend(buf.iter().take(n.clamp(0, 64) as usize).filter(|p| **p > 0));
    }

    fn visiting(&mut self, id: u32, pid: i32) {
        if let Some(q) = &self.queue {
            q.watch(pid, id, true);
            self.watched.entry(id).or_default().push(pid);
        }
    }

    fn found(&mut self, id: u32, pid: i32) {
        if let Some(q) = &self.queue {
            q.watch(pid, id, false);
        }
    }
}

impl Watch for AgentProcs {
    fn round(&mut self) {
        let Some(q) = &self.queue else { return };
        if q.shared.pending.swap(false, Ordering::Acquire) {
            let mut changed = q.shared.changed.lock().unwrap_or_else(|e| e.into_inner());
            // A late event for a walk already forgotten is dropped.
            for (id, c) in changed.drain().filter(|(id, _)| self.watched.contains_key(id)) {
                let mine = self.changed.entry(id).or_default();
                mine.hard |= c.hard;
                mine.forked |= c.forked;
            }
        }
    }

    fn holds(&mut self, id: u32, _found: Option<&Found>, since: u64) -> bool {
        if self.queue.is_none() {
            return since < SETTLE_ROUNDS;
        }
        let c = self.changed.get(&id).copied().unwrap_or_default();
        !c.hard && (!c.forked || since < SETTLE_ROUNDS)
    }

    fn forget(&mut self, id: u32) {
        self.changed.remove(&id);
        if let (Some(q), Some(pids)) = (&self.queue, self.watched.remove(&id)) {
            q.unwatch(&pids);
        }
    }
}
