//! History in segments (`history-segments`): a frozen copy of a terminal's
//! active screen and its scrollback, read a piece at a time over the
//! connection that opened it. A viewer that attaches with the screen only
//! (a phone, over a slow path) pages history from here instead of receiving
//! all of it with every paint.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Copies one connection keeps at once; opening another ends the oldest.
const PER_CONNECTION: usize = 2;
/// Copies all connections keep at once: each holds a whole scrollback.
const ALL_CONNECTIONS: usize = 16;
static OPEN: AtomicUsize = AtomicUsize::new(0);
/// A copy not read for this long is dropped (a viewer keeps its own for
/// five minutes and closes it when done; this only catches one that never did).
const IDLE: Duration = Duration::from_secs(600);
/// A read answers at most this many bytes, with the newest of the rows asked
/// for: a relayed path takes it without a burst.
pub const SEGMENT_BYTES: usize = 24 * 1024;
/// Rows one read may ask for.
pub const SEGMENT_ROWS: u32 = 256;

/// The copies a connection has open; they end with it.
#[derive(Default)]
pub struct HistorySnapshots {
    next: u64,
    open: HashMap<String, Frozen>,
}

struct Frozen {
    screen: Arc<Mutex<ghostty_vt::Terminal>>,
    used: Instant,
}

impl Drop for Frozen {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A place for one more copy among all connections, held until it is kept.
struct Slot(bool);
impl Slot {
    fn take() -> Option<Slot> {
        let mut n = OPEN.load(Ordering::SeqCst);
        while n < ALL_CONNECTIONS {
            match OPEN.compare_exchange(n, n + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(Slot(true)),
                Err(now) => n = now,
            }
        }
        None
    }
    /// Kept by a `Frozen`, which gives it back when dropped.
    fn keep(mut self) {
        self.0 = false;
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if self.0 {
            OPEN.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl HistorySnapshots {
    fn prune(&mut self, now: Instant) {
        self.open.retain(|_, f| now.duration_since(f.used) < IDLE);
    }
    /// Makes room for one more copy on this connection.
    fn make_room(&mut self, now: Instant) {
        self.prune(now);
        while self.open.len() >= PER_CONNECTION {
            let Some(oldest) = self.open.iter().min_by_key(|(_, f)| f.used).map(|(k, _)| k.clone()) else { break };
            self.open.remove(&oldest);
        }
    }
    fn insert(&mut self, screen: ghostty_vt::Terminal, slot: Slot, now: Instant) -> String {
        self.make_room(now);
        self.next += 1;
        let id = format!("h{}", self.next);
        slot.keep();
        self.open.insert(id.clone(), Frozen { screen: Arc::new(Mutex::new(screen)), used: now });
        id
    }
    fn get(&mut self, id: &str, now: Instant) -> Option<Arc<Mutex<ghostty_vt::Terminal>>> {
        self.prune(now);
        let frozen = self.open.get_mut(id)?;
        frozen.used = now;
        Some(frozen.screen.clone())
    }
    /// Its connection went: nothing it opened is kept.
    pub fn clear(&mut self) {
        self.open.clear();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn framed<'a>(core: Ctx<'a>) -> Result<&'a Arc<crate::wire::Conn>, RpcError> {
    core.conn.ok_or_else(|| {
        RpcError::new("needs_framed", "history in segments needs a framed connection", "send hello with framed: true")
    })
}

fn gone(snapshot: &str) -> RpcError {
    RpcError::new("not_found", format!("history {snapshot} is not open"), "open it again with terminal.history.open")
}

pub(super) async fn terminal_history_open(core: Ctx<'_>, p: HistoryOpenParams) -> Result<HistoryOpened, RpcError> {
    let conn = framed(core)?;
    let id = resolve(core, &p.terminal)?;
    record(core, id)?;
    // This connection's oldest copy gives way before the count is checked.
    lock(&conn.history).make_room(Instant::now());
    let slot = Slot::take().ok_or_else(|| {
        RpcError::new("unavailable", "too many history copies are open", "close one, or try again later")
    })?;
    // Encoded under the lock, as a paint's copy is; restored and read without it.
    let bytes = {
        let st = core.lock();
        match st.screens.get(&id) {
            Some(screen) => screen.snapshot(),
            None if !st.reg.terminals.get(&id).is_some_and(|t| t.is_live()) => {
                return Err(RpcError::new(
                    "finished",
                    format!("{} has finished", crate::terminals::address(id)),
                    "read its text with terminal.read",
                ));
            }
            None => None,
        }
    };
    let bytes = bytes.ok_or_else(|| RpcError::new("unavailable", "the screen could not be copied", "try again"))?;
    let screen = blocking(move || {
        ghostty_vt::Terminal::restore(&bytes, usize::MAX)
            .ok_or_else(|| RpcError::internal("the screen's copy did not restore"))
    })
    .await?;
    let (cols, screen_rows) = screen.size();
    let rows = screen.total_rows();
    let snapshot = lock(&conn.history).insert(screen, slot, Instant::now());
    if conn.gone.load(std::sync::atomic::Ordering::SeqCst) {
        lock(&conn.history).clear();
        return Err(RpcError::new("connection_closed", "connection is closed", "open a new connection"));
    }
    Ok(HistoryOpened { snapshot, rows, cols, screen_rows })
}

pub(super) async fn terminal_history_read(core: Ctx<'_>, p: HistoryReadParams) -> Result<HistorySegment, RpcError> {
    let conn = framed(core)?;
    if p.count == 0 || p.count > SEGMENT_ROWS {
        return Err(RpcError::invalid_params(format!("count is 1 to {SEGMENT_ROWS}")));
    }
    let screen = lock(&conn.history).get(&p.snapshot, Instant::now()).ok_or_else(|| gone(&p.snapshot))?;
    blocking(move || {
        let screen = lock(&screen);
        let end = p
            .from
            .checked_add(p.count)
            .filter(|end| *end <= screen.total_rows())
            .ok_or_else(|| RpcError::invalid_params("those rows are not in the copy"))?;
        let (count, vt) = newest_within(p.count, SEGMENT_BYTES, |n| screen.segment(end - n, n));
        Ok(HistorySegment { from: end - count, count, vt: String::from_utf8_lossy(&vt).into_owned() })
    })
    .await
}

pub(super) async fn terminal_history_close(core: Ctx<'_>, p: HistorySnapshotParams) -> Result<Empty, RpcError> {
    let conn = framed(core)?;
    lock(&conn.history).open.remove(&p.snapshot);
    Ok(Empty {})
}

/// At least this many rows are answered when asked for, fitting or not: a
/// reader keeps a row of context on each side.
const MINIMUM_ROWS: u32 = 3;

/// Bytes on the wire: control characters are escaped in JSON.
fn wire_len(bytes: &[u8]) -> usize {
    bytes.len() + bytes.iter().filter(|b| **b < 0x20).count() * 5
}

/// The most of the newest `asked` rows whose segment fits `cap` bytes on
/// the wire (at least `MINIMUM_ROWS`), and that segment.
fn newest_within(asked: u32, cap: usize, segment: impl Fn(u32) -> Vec<u8>) -> (u32, Vec<u8>) {
    let whole = segment(asked);
    let least = asked.min(MINIMUM_ROWS);
    if wire_len(&whole) <= cap || asked == least {
        return (asked, whole);
    }
    let (mut fits, mut best) = (least, segment(least));
    let mut over = asked;
    while over - fits > 1 {
        let mid = fits + (over - fits) / 2;
        let bytes = segment(mid);
        if wire_len(&bytes) <= cap {
            (fits, best) = (mid, bytes);
        } else {
            over = mid;
        }
    }
    (fits, best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_keeps_the_newest_rows_that_fit() {
        let rows = |n: u32| vec![b'x'; n as usize * 100];
        assert_eq!(newest_within(10, 1_000, rows).0, 10);
        assert_eq!(newest_within(10, 999, rows).0, 9);
        assert_eq!(newest_within(10, 450, rows).0, 4);
        assert_eq!(newest_within(10, 50, rows).0, 3, "three rows even when they do not fit");
        assert_eq!(newest_within(2, 50, rows).0, 2);
        let escaped = |n: u32| vec![0x1b; n as usize * 10];
        assert_eq!(newest_within(10, 300, escaped).0, 5, "escapes count six bytes each");
    }

    #[test]
    fn a_connection_keeps_two_copies_and_drops_idle_ones() {
        let mut h = HistorySnapshots::default();
        let t0 = Instant::now();
        let slot = || Slot::take().unwrap();
        let a = h.insert(ghostty_vt::Terminal::new(10, 2, 0), slot(), t0);
        let b = h.insert(ghostty_vt::Terminal::new(10, 2, 0), slot(), t0 + Duration::from_secs(1));
        let c = h.insert(ghostty_vt::Terminal::new(10, 2, 0), slot(), t0 + Duration::from_secs(2));
        assert!(h.get(&a, t0 + Duration::from_secs(3)).is_none(), "the oldest gave way");
        assert!(h.get(&b, t0 + Duration::from_secs(3)).is_some());
        assert!(h.get(&c, t0 + IDLE + Duration::from_secs(2)).is_none(), "idle since it was opened");
    }
}
