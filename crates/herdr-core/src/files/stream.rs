//! `file.stream`: a file's bytes on a channel, as fast as its reader takes them.

use super::disk::{CALL, DISK, PLACE, touch, touch_for};
use super::list::modified_ms;
use super::place::{given, io, reach};
use crate::api::{FileStreamParams, FileStreamResult};
use crate::platform;
use crate::rpc::RpcError;
use crate::runtime::Core;
use crate::wire::{Conn, FEED, WINDOW};
use std::fs::{File, Metadata};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

/// Streams one connection has open, and all of them.
const PER_CONNECTION: usize = 4;
const ALL: usize = 32;
/// Credit a stream may start with.
const LARGEST_WINDOW: usize = 4 << 20;
/// A file whose content is not on this machine yet: how long one read of it
/// may take while the system fetches it.
const FETCH: Duration = Duration::from_secs(60);
/// The most of a file that has content but says it is empty (as in /proc).
const UNSIZED: u64 = 8 << 20;

static OPEN: AtomicUsize = AtomicUsize::new(0);

/// A stream's place among its connection's and all of them.
struct Place(Arc<Conn>);

impl Place {
    fn take(conn: &Arc<Conn>) -> Result<Place, RpcError> {
        // Counted first, so its drop is right either way.
        let (here, all) = (conn.files.fetch_add(1, Ordering::SeqCst), OPEN.fetch_add(1, Ordering::SeqCst));
        let place = Place(conn.clone());
        if here >= PER_CONNECTION || all >= ALL {
            return Err(RpcError::new("busy", "too many files are being streamed", "close one of them first"));
        }
        Ok(place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.files.fetch_sub(1, Ordering::SeqCst);
        OPEN.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The file and how far it was read; closed off the event loop.
struct Source {
    file: Option<File>,
    path: PathBuf,
    at: u64,
    to: u64,
    /// It said how long it is; else it is read to its end.
    sized: bool,
    stamp: String,
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            DISK.close(file);
        }
    }
}

/// Which file it is and which version of it.
fn stamp(file: &File, facts: &Metadata) -> std::io::Result<String> {
    let modified = facts.modified()?;
    let ns = match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    };
    Ok(format!("{}-{:x}-{ns:x}", platform::file_id(file)?, facts.len()))
}

struct Opened {
    source: Source,
    size: Option<u64>,
    modified_ms: Option<u64>,
    offline: bool,
}

fn open(path: PathBuf, from: u64, to: Option<u64>, expected: Option<&str>) -> Result<Opened, RpcError> {
    let not_regular = || RpcError::new("not_regular", "it is not a regular file", "");
    let there = platform::os_path(&path);
    // Opening some devices already does something.
    if !touch(&path, || std::fs::metadata(&there)).map_err(|e| io(&e))?.is_file() {
        return Err(not_regular());
    }
    let opened = touch(&path, || platform::open_at_once(&there).and_then(|f| Ok((f.metadata()?, f))));
    let (facts, file) = opened.map_err(|e| io(&e))?;
    if !facts.is_file() {
        return Err(not_regular()); // it became something else in between
    }
    let stamp = stamp(&file, &facts).map_err(|e| io(&e))?;
    if expected.is_some_and(|expected| expected != stamp) {
        return Err(RpcError::new(
            "changed",
            "the file is no longer the one with that stamp",
            "start again without it",
        ));
    }
    let sized = facts.len() > 0 || platform::read_at(&file, &mut [0], 0).map_err(|e| io(&e))? == 0;
    let end = if sized { facts.len() } else { UNSIZED };
    if from > end || to.is_some_and(|to| to < from) {
        return Err(RpcError::invalid_params("from and to are not in the file"));
    }
    Ok(Opened {
        source: Source { file: Some(file), path, at: from, to: to.unwrap_or(end).min(end), sized, stamp },
        size: sized.then_some(facts.len()),
        modified_ms: modified_ms(&facts),
        offline: platform::is_offline(&facts),
    })
}

impl Source {
    /// The next bytes, and why it ends there if it does.
    fn read(&mut self) -> (Vec<u8>, Option<&'static str>) {
        let Some(file) = &self.file else { return (Vec::new(), Some("io")) };
        let mut bytes = vec![0; (self.to - self.at).min(FEED as u64) as usize];
        let (mut n, mut end) = (0, None);
        while n < bytes.len() {
            match platform::read_at(file, &mut bytes[n..], self.at + n as u64) {
                Ok(0) => {
                    // Some files say they are longer than they are (as in /sys).
                    end = Some(self.version(file));
                    break;
                }
                Ok(more) => n += more,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => {
                    end = Some("io");
                    break;
                }
            }
        }
        bytes.truncate(n);
        self.at += n as u64;
        if end.is_none() && self.at == self.to {
            end = Some(if !self.sized && self.to == UNSIZED { "limit" } else { self.version(file) });
        }
        (bytes, end)
    }

    /// `done` if it is still the version it was when it opened.
    fn version(&self, file: &File) -> &'static str {
        match file.metadata().and_then(|facts| stamp(file, &facts)) {
            _ if !self.sized => "done",
            Ok(now) if now == self.stamp => "done",
            Ok(_) => "changed",
            Err(_) => "io",
        }
    }
}

pub async fn stream(
    core: &Arc<Core>,
    conn: Option<&Arc<Conn>>,
    p: FileStreamParams,
    from_afar: bool,
) -> Result<FileStreamResult, RpcError> {
    let Some(conn) = conn else {
        return Err(RpcError::new(
            "needs_framed",
            "a file streams on a framed connection",
            "send hello with framed: true first",
        ));
    };
    conn.admit(&core.lock())?;
    let place = Place::take(conn)?;
    let path = given(&p.path, p.path_raw.as_deref())?;
    let opened = DISK
        .run(PLACE, CALL, move || {
            let base = PathBuf::from(crate::exec::folder(p.cwd.as_deref(), from_afar));
            open(reach(&base, &path)?, p.from, p.to, p.stamp.as_deref())
        })
        .await?;
    let window = p.window.map_or(WINDOW, |w| (w as usize).min(LARGEST_WINDOW));
    let (channel, room) = (conn.new_channel(), Arc::new(Notify::new()));
    {
        let st = core.lock();
        conn.admit(&st)?;
        conn.with(|out| out.open_fed(channel, window, room.clone()));
    }
    let result = FileStreamResult {
        channel,
        size: opened.size,
        modified_ms: opened.modified_ms,
        stamp: opened.source.stamp.clone(),
    };
    let limit = if opened.offline { FETCH } else { CALL };
    tokio::spawn(feed(place, channel, room, opened.source, limit));
    Ok(result)
}

/// Reads ahead of the reader by two reads at most, until the file or the
/// channel ends. `room` rings when the channel's queue runs low, and when the
/// channel is gone: whoever closed it, the file and what was queued go at once.
async fn feed(place: Place, channel: u32, room: Arc<Notify>, mut source: Source, limit: Duration) {
    let conn = &place.0;
    let mut sent = 0;
    let mut end = None;
    while end.is_none() {
        loop {
            {
                let out = conn.outbox();
                if !out.has_stream(channel) {
                    return;
                }
                if out.queued(channel) < FEED {
                    break;
                }
            }
            room.notified().await;
        }
        let read = DISK.run(limit, limit, move || {
            let path = source.path.clone();
            let read = touch_for(&path, limit, || Ok(source.read())).map_err(|e| io(&e))?;
            Ok((source, read))
        });
        let bytes = tokio::select! {
            read = read => match read {
                Ok((back, (bytes, ends))) => {
                    (source, end) = (back, ends);
                    bytes
                }
                Err(e) => {
                    let end = if e.kind == "io" { "io" } else { "timed_out" };
                    return finish(conn, channel, end, sent, &room).await;
                }
            },
            () = gone(conn, channel, &room) => return,
        };
        sent += bytes.len() as u64;
        conn.with(|out| {
            out.data(channel, &bytes);
        });
    }
    drop(source);
    finish(conn, channel, end.unwrap_or("done"), sent, &room).await;
}

/// Returns once the channel is over.
async fn gone(conn: &Conn, channel: u32, room: &Notify) {
    while conn.outbox().has_stream(channel) {
        room.notified().await;
    }
}

/// Its end goes out after its last bytes; its place is free once it did.
async fn finish(conn: &Conn, channel: u32, reason: &str, bytes: u64, room: &Notify) {
    let reason = serde_json::json!({"reason": reason, "bytes": bytes}).to_string();
    conn.with(|out| {
        if out.has_stream(channel) {
            out.finish(channel, reason.as_bytes());
        }
    });
    gone(conn, channel, room).await;
}
