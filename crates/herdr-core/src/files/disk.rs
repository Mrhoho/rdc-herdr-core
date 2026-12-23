//! File calls that may block: a network drive that went away, or a system
//! asking someone for permission, holds a call for as long as it likes. They
//! run on a few threads of their own, never on the event loop and never among
//! the runtime's blocking threads (which a stopping core waits for), so such
//! a call costs its own request and one place until it returns. What people wait
//! for, what is only told beside it and what a screen asks by itself have
//! places of their own, and a path that hangs one call is not tried by others.

use crate::rpc::RpcError;
use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, oneshot};

/// A thread with nothing to do ends after this long.
const IDLE: Duration = Duration::from_secs(10);
/// How long a request waits for a place, and then for its call.
pub const PLACE: Duration = Duration::from_secs(2);
pub const CALL: Duration = Duration::from_secs(10);

/// Folders and files someone opens.
pub static DISK: Disk = Disk::new(8);
/// Sizes, times and where links lead, which a list does without.
pub static FACTS: Disk = Disk::new(4);
/// `file.resolve`, which clients call as screens change.
pub static LOOKUPS: Disk = Disk::new(4);

type Job = Box<dyn FnOnce() + Send>;

pub struct Disk {
    most: usize,
    /// Starts a thread that serves it; tests make it fail.
    start: fn(&'static Disk) -> io::Result<()>,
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
    /// At most `most` calls at once.
    pub const fn new(most: usize) -> Disk {
        Disk::with(most, |disk| std::thread::Builder::new().name("files".into()).spawn(|| disk.serve()).map(drop))
    }

    const fn with(most: usize, start: fn(&'static Disk) -> io::Result<()>) -> Disk {
        Disk {
            most,
            start,
            places: Semaphore::const_new(most),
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
        place: Duration,
        limit: Duration,
        items: Vec<I>,
        look: impl Fn(&I) -> T + Send + 'static,
    ) -> Result<Vec<Option<T>>, RpcError> {
        let n = items.len();
        let seen = Arc::new(Mutex::new(Vec::with_capacity(n)));
        let into = Arc::downgrade(&seen);
        let ran = self
            .run(place, limit, move || {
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
        let mut never = VecDeque::new();
        if work.idle < work.jobs.len() && work.threads < self.most {
            match (self.start)(self) {
                Ok(()) => work.threads += 1,
                // Nobody would ever take them: their callers hear they failed.
                Err(_) if work.threads == 0 => never = std::mem::take(&mut work.jobs),
                Err(_) => {}
            }
        }
        drop(work);
        drop(never); // a job that is dropped may submit one that closes its file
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

/// Calls to the system on a path, by the thread that makes each.
/// With when to take it for stuck.
static LOOKS: Mutex<Vec<(ThreadId, PathBuf, Instant)>> = Mutex::new(Vec::new());
/// One that takes this long may never return.
pub const STUCK: Duration = Duration::from_millis(500);

struct Look(ThreadId);

impl Drop for Look {
    fn drop(&mut self) {
        LOOKS.lock().unwrap_or_else(|p| p.into_inner()).retain(|(thread, ..)| *thread != self.0);
    }
}

/// `call`, which asks the system about `path`. While one is stuck on `path` or
/// above it, others fail at once instead of hanging a thread each.
pub fn touch<T>(path: &Path, call: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let looks = LOOKS.lock().unwrap_or_else(|p| p.into_inner());
    if looks.iter().any(|(_, at, stuck)| path.starts_with(at) && *stuck <= Instant::now()) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    drop(looks);
    going_on(path, STUCK, call)
}

/// `call` on what is open at `path` already: others see it as stuck after
/// `long`, but none that is stuck elsewhere ends it. Neither this nor `touch`
/// may run inside the other.
pub fn going_on<T>(path: &Path, long: Duration, call: impl FnOnce() -> T) -> T {
    let look = Look(std::thread::current().id());
    LOOKS.lock().unwrap_or_else(|p| p.into_inner()).push((look.0, path.into(), Instant::now() + long));
    call()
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
        const AT_ONCE: usize = 3;
        static DISK: Disk = Disk::new(AT_ONCE);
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
        assert_eq!(DISK.each(SHORT, SHORT, vec![1], |i| *i).await.unwrap_err().kind, "busy");
        drop(free);
        assert_eq!(DISK.run(PLACE, CALL, || Ok(7)).await.unwrap(), 7, "their places are back");
        assert!(DISK.work().threads <= AT_ONCE);
    }

    #[tokio::test]
    async fn a_look_that_hangs_leaves_the_ones_before_it() {
        static DISK: Disk = Disk::new(8);
        let (_free, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let look = move |i: &i32| {
            if *i == 3 {
                let _ = held.lock().unwrap().recv();
            }
            *i
        };
        let seen = DISK.each(PLACE, SHORT, vec![1, 2, 3, 4], look).await.unwrap();
        assert_eq!(seen, [Some(1), Some(2), None, None]);
        assert_eq!(DISK.run(PLACE, CALL, || -> Result<(), RpcError> { panic!("x") }).await.unwrap_err().kind, "io");
        assert_eq!(DISK.run(PLACE, CALL, || Ok(7)).await.unwrap(), 7, "a panic costs nothing else");
    }

    /// As a stream's file does: closing it is a job too.
    struct Closes(&'static Disk);
    impl Drop for Closes {
        fn drop(&mut self) {
            self.0.submit(Box::new(|| {}));
        }
    }

    #[tokio::test]
    async fn a_core_that_can_start_no_thread_says_so_and_goes_on() {
        static DISK: Disk = Disk::with(2, |_| Err(io::ErrorKind::WouldBlock.into()));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let file = Closes(&DISK);
            let ran = runtime.block_on(DISK.run(PLACE, CALL, move || {
                drop(file);
                Ok(())
            }));
            let _ = tx.send(ran.unwrap_err().kind);
        });
        assert_eq!(rx.recv_timeout(CALL).expect("it locked itself out"), "io");
        assert!(DISK.work().jobs.is_empty());
    }

    #[test]
    fn a_path_that_hangs_one_call_is_not_tried_again_until_it_returns() {
        let (free, held) = mpsc::channel::<()>();
        let stuck = Path::new("/no such/drive");
        let hung = std::thread::spawn(move || {
            touch(stuck, || {
                let _ = held.recv();
                Ok(())
            })
        });
        std::thread::sleep(STUCK + Duration::from_millis(100));
        for path in ["/no such/drive", "/no such/drive/below/it"] {
            let refused = touch(Path::new(path), || -> io::Result<()> { panic!("tried") });
            assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::TimedOut);
        }
        touch(Path::new("/no such/drive 2"), || Ok(())).unwrap();
        touch(Path::new("/no such"), || Ok(())).unwrap();
        // What was open below it before goes on.
        assert_eq!(going_on(Path::new("/no such/drive/file"), CALL, || 1), 1);
        drop(free);
        hung.join().unwrap().unwrap();
        touch(stuck, || Ok(())).unwrap();
    }
}
