//! History in segments (`history-segments`): a frozen copy of a terminal's
//! active screen and its scrollback, read a piece at a time over the
//! connection that opened it. A viewer that attaches with the screen only
//! (a phone, over a slow path) pages history from here instead of receiving
//! all of it with every paint.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

/// Copies one connection keeps at once; opening another ends the oldest.
const PER_CONNECTION: usize = 2;
/// A copy not read for this long is dropped.
const IDLE: Duration = Duration::from_secs(120);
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

impl HistorySnapshots {
    fn prune(&mut self, now: Instant) {
        self.open.retain(|_, f| now.duration_since(f.used) < IDLE);
    }
    fn insert(&mut self, screen: ghostty_vt::Terminal, now: Instant) -> String {
        self.prune(now);
        while self.open.len() >= PER_CONNECTION {
            let Some(oldest) = self.open.iter().min_by_key(|(_, f)| f.used).map(|(k, _)| k.clone()) else { break };
            self.open.remove(&oldest);
        }
        self.next += 1;
        let id = format!("h{}", self.next);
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
    // Encoded under the lock, as a paint's copy is; restored and read without it.
    let bytes = core.lock().screens.get(&id).and_then(|s| s.snapshot());
    let bytes = bytes.ok_or_else(|| RpcError::new("unavailable", "the screen could not be copied", "try again"))?;
    let screen = blocking(move || {
        ghostty_vt::Terminal::restore(&bytes, usize::MAX)
            .ok_or_else(|| RpcError::internal("the screen's copy did not restore"))
    })
    .await?;
    let (cols, screen_rows) = screen.size();
    let rows = screen.total_rows();
    let snapshot = lock(&conn.history).insert(screen, Instant::now());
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

/// The most of the newest `asked` rows whose segment fits `cap` bytes (at
/// least one row), and that segment.
fn newest_within(asked: u32, cap: usize, segment: impl Fn(u32) -> Vec<u8>) -> (u32, Vec<u8>) {
    let whole = segment(asked);
    if whole.len() <= cap || asked == 1 {
        return (asked, whole);
    }
    let (mut fits, mut best) = (1, segment(1));
    let mut over = asked;
    while over - fits > 1 {
        let mid = fits + (over - fits) / 2;
        let bytes = segment(mid);
        if bytes.len() <= cap {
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
        assert_eq!(newest_within(10, 350, rows).0, 3);
        assert_eq!(newest_within(10, 50, rows).0, 1, "one row even when it does not fit");
    }

    #[test]
    fn a_connection_keeps_two_copies_and_drops_idle_ones() {
        let mut h = HistorySnapshots::default();
        let t0 = Instant::now();
        let a = h.insert(ghostty_vt::Terminal::new(10, 2, 0), t0);
        let b = h.insert(ghostty_vt::Terminal::new(10, 2, 0), t0 + Duration::from_secs(1));
        let c = h.insert(ghostty_vt::Terminal::new(10, 2, 0), t0 + Duration::from_secs(2));
        assert!(h.get(&a, t0 + Duration::from_secs(3)).is_none(), "the oldest gave way");
        assert!(h.get(&b, t0 + Duration::from_secs(3)).is_some());
        assert!(h.get(&c, t0 + IDLE + Duration::from_secs(2)).is_none(), "idle since it was opened");
    }
}
