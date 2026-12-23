//! File calls that may block: a network drive that went away, or a system
//! asking someone for permission, holds a call for as long as it likes. They
//! run on a few threads of their own, never on the event loop and never among
//! the runtime's blocking threads (which a stopping core waits for), so such
//! a call costs its own request and one of `AT_ONCE` places until it returns.

use crate::rpc::RpcError;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Semaphore, oneshot};

const AT_ONCE: usize = 8;
/// A thread with nothing to do ends after this long.
const IDLE: Duration = Duration::from_secs(10);
/// How long a request waits for a place, and then for its call.
pub const PLACE: Duration = Duration::from_secs(2);
pub const CALL: Duration = Duration::from_secs(10);

pub static DISK: Disk = Disk::new();

type Job = Box<dyn FnOnce() + Send>;

pub struct Disk {
    places: Semaphore,
    work: Mutex<Work>,
    more: Condvar,
}

struct Work {
    jobs: VecDeque<Job>,
    threads: usize,
    idle: usize,
}

pub fn timed_out() -> RpcError {
    RpcError::new(
        "timed_out",
        "the file system did not answer in time",
        "its drive may be unreachable, or the system may be asking for permission on that machine",
    )
}

impl Disk {
    pub const fn new() -> Disk {
        Disk {
            places: Semaphore::const_new(AT_ONCE),
            work: Mutex::new(Work { jobs: VecDeque::new(), threads: 0, idle: 0 }),
            more: Condvar::new(),
        }
    }

    /// Runs `call` off the event loop: `busy` when no place comes free within
    /// `place`, `timed_out` when it takes over `limit`. A call given up on keeps
    /// its place until it returns; what it returns is dropped on its thread.
    pub async fn run<T: Send + 'static>(
        &'static self,
        place: Duration,
        limit: Duration,
        call: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
    ) -> Result<T, RpcError> {
        let Ok(Ok(held)) = tokio::time::timeout(place, self.places.acquire()).await else {
            return Err(RpcError::new("busy", "too many file calls are waiting for a drive", "try again in a moment"));
        };
        let (tx, rx) = oneshot::channel();
        self.submit(Box::new(move || {
            let _held = held;
            let _ = tx.send(catch_unwind(AssertUnwindSafe(call)));
        }));
        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(Ok(result))) => result,
            Ok(_) => Err(RpcError::new("io", "the file call failed", "")),
            Err(_) => Err(timed_out()),
        }
    }

    /// `look` at each item in turn, within `limit` for all: None for those not
    /// reached. An error only when none could be started.
    pub async fn each<I: Send + 'static, T: Send + 'static>(
        &'static self,
        limit: Duration,
        items: Vec<I>,
        look: impl Fn(&I) -> T + Send + 'static,
    ) -> Result<Vec<Option<T>>, RpcError> {
        let n = items.len();
        let seen = Arc::new(Mutex::new(Vec::with_capacity(n)));
        let into = Arc::downgrade(&seen);
        let ran = self
            .run(PLACE, limit, move || {
                for item in &items {
                    let one = look(item);
                    let Some(into) = into.upgrade() else { break }; // given up on
                    into.lock().unwrap_or_else(|p| p.into_inner()).push(Some(one));
                }
                Ok(())
            })
            .await;
        if let Err(e) = ran
            && e.kind == "busy"
        {
            return Err(e);
        }
        let mut seen = std::mem::take(&mut *seen.lock().unwrap_or_else(|p| p.into_inner()));
        seen.resize_with(n, || None);
        Ok(seen)
    }

    /// Closing a file can block as well.
    pub fn close(&'static self, file: std::fs::File) {
        self.submit(Box::new(move || drop(file)));
    }

    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn submit(&'static self, job: Job) {
        let mut work = self.work();
        work.jobs.push_back(job);
        if work.idle < work.jobs.len() && work.threads < AT_ONCE {
            match std::thread::Builder::new().name("files".into()).spawn(|| self.serve()) {
                Ok(_) => work.threads += 1,
                // Nobody would ever take it: its caller hears it failed.
                Err(_) if work.threads == 0 => work.jobs.clear(),
                Err(_) => {}
            }
        }
        drop(work);
        self.more.notify_one();
    }

    fn serve(&'static self) {
        let mut work = self.work();
        loop {
            if let Some(job) = work.jobs.pop_front() {
                drop(work);
                job();
                work = self.work();
                continue;
            }
            work.idle += 1;
            let (back, waited) = self.more.wait_timeout(work, IDLE).unwrap_or_else(|p| p.into_inner());
            work = back;
            work.idle -= 1;
            if waited.timed_out() && work.jobs.is_empty() {
                work.threads -= 1;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const SHORT: Duration = Duration::from_millis(50);

    /// A call that hangs until the returned sender is dropped.
    fn hang() -> (mpsc::Sender<()>, impl FnOnce() -> Result<(), RpcError> + Send) {
        let (free, held) = mpsc::channel::<()>();
        (free, move || {
            let _ = held.recv();
            Ok(())
        })
    }

    #[tokio::test]
    async fn calls_that_hang_hold_their_places_only_until_they_return() {
        static DISK: Disk = Disk::new();
        let mut free = Vec::new();
        for _ in 0..AT_ONCE - 1 {
            let (hold, call) = hang();
            free.push(hold);
            assert_eq!(DISK.run(PLACE, SHORT, call).await.unwrap_err().kind, "timed_out");
        }
        assert_eq!(DISK.run(PLACE, CALL, || Ok(7)).await.unwrap(), 7, "the others go on");
        let (hold, call) = hang();
        free.push(hold);
        assert_eq!(DISK.run(PLACE, SHORT, call).await.unwrap_err().kind, "timed_out");
        assert_eq!(DISK.run(SHORT, CALL, || Ok(7)).await.unwrap_err().kind, "busy");
        assert_eq!(DISK.each(SHORT, vec![1], |i| *i).await.unwrap_err().kind, "busy");
        drop(free);
        assert_eq!(DISK.run(PLACE, CALL, || Ok(7)).await.unwrap(), 7, "their places are back");
        assert!(DISK.work().threads <= AT_ONCE);
    }

    #[tokio::test]
    async fn a_look_that_hangs_leaves_the_ones_before_it() {
        static DISK: Disk = Disk::new();
        let (_free, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let look = move |i: &i32| {
            if *i == 3 {
                let _ = held.lock().unwrap().recv();
            }
            *i
        };
        let seen = DISK.each(SHORT, vec![1, 2, 3, 4], look).await.unwrap();
        assert_eq!(seen, [Some(1), Some(2), None, None]);
        assert_eq!(DISK.run(PLACE, CALL, || -> Result<(), RpcError> { panic!("x") }).await.unwrap_err().kind, "io");
        assert_eq!(DISK.run(PLACE, CALL, || Ok(7)).await.unwrap(), 7, "a panic costs nothing else");
    }
}
