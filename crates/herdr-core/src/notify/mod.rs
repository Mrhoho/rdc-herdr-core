//! Nearshell: agent notifications kept by the core. One task, off the
//! output path, takes the core's own terminal events (status, foreground,
//! title, lifecycle) as any subscriber does, reads each terminal's agent
//! activity (`facts`), turns changes into transitions (`reducer`) and keeps
//! bounded records with their read state and mutes (`journal`) in
//! `<state>/notifications.json`: written atomically, outside every lock, at
//! most once a second, and only when records, reads or mutes changed (never
//! for activity alone). Clients read with `notify.read`, mark read and mute
//! with `notify.apply`, and hear `notify` (the latest revision only) on a
//! `notify.subscribe` channel.
//!
//! Its log lines carry fixed codes and counts only: never a title, folder,
//! path, argv or output.

pub mod facts;
pub mod journal;
pub mod reducer;
#[cfg(test)]
mod tests;

use crate::runtime::Core;
use crate::wire::Conn;
use facts::{Activity, Facts};
use journal::{Journal, Loaded};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, watch};

/// Events queued for the notifier before it counts as behind (and reads every terminal again).
const FEED: usize = 1024;
/// Activities it keeps at most.
const MAX_ACTIVITIES: usize = 512;
const SAVE_EVERY: Duration = Duration::from_secs(1);
const RETIRE_EVERY: Duration = Duration::from_secs(60);
/// A change of activity or of the list alone is told at most this often;
/// records, reads and mutes are told at once.
const ACTIVITY_EVERY: Duration = Duration::from_secs(1);
/// `notify.subscribe` channels one connection may hold.
const SUBS_PER_CONN: usize = 1;

/// The event kinds the notifier reads.
pub const KINDS: &[&str] = &["status", "foreground", "title", "created", "restarted", "finished", "lost", "removed"];

/// Where a client is: the records' epoch and revision, and which activity
/// and which list of terminals it saw.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Mark {
    pub epoch: String,
    pub revision: u64,
    pub activity: u64,
    pub list: u64,
}

/// The terminal events after which a list shows something else (`listed`).
/// A program's folder is counted where it is sampled: its other foreground
/// changes move no list.
pub(crate) const LIST_KINDS: &[&str] = &["created", "restarted", "lost", "finished", "removed", "labels", "project"];

struct Sub {
    conn: Weak<Conn>,
    channel: u32,
    sent: Option<Mark>,
}

/// The notifier's shared side, on `Core`.
pub struct Hub {
    pub(crate) journal: Mutex<Journal>,
    /// The activities now, by target.
    activities: Mutex<Vec<Activity>>,
    activity: AtomicU64,
    /// Counts the changes of what `layout.get` gives with `terminals`.
    list: AtomicU64,
    feed: Mutex<Option<mpsc::Receiver<Value>>>,
    pub(crate) feed_tx: mpsc::Sender<Value>,
    pub(crate) behind: Arc<AtomicBool>,
    /// Something changed outside the task (a call, a lost event): look again.
    pub(crate) due: Notify,
    /// The revision `notifications.json` holds.
    persisted: watch::Sender<u64>,
    /// The last write failed.
    save_failed: AtomicBool,
    write: Mutex<()>,
    closed: AtomicBool,
    path: std::path::PathBuf,
    subs: Mutex<Vec<Sub>>,
    /// One watch connection per device: its id and how to end it.
    watches: Mutex<HashMap<String, (u64, Arc<Notify>)>>,
    next_watch: AtomicU64,
    /// Events the notifier took in (the output path must add none).
    pub events: AtomicU64,
    loaded: Mutex<Option<Loaded>>,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Hub {
    /// Loads `<state>/notifications.json`; an unreadable one is set aside
    /// (`.invalid`) and the records start over under a new epoch.
    pub fn load(state: &std::path::Path) -> Hub {
        let path = state.join("notifications.json");
        let bytes = match std::fs::read(&path) {
            Ok(b) if b.len() <= 16 << 20 => Some(b),
            Ok(_) => Some(Vec::new()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => Some(Vec::new()),
        };
        let (journal, loaded) = Journal::load(bytes.as_deref());
        if loaded == Loaded::Invalid {
            let _ = std::fs::rename(&path, path.with_extension("json.invalid"));
        }
        let (feed_tx, feed) = mpsc::channel(FEED);
        Hub {
            journal: Mutex::new(journal),
            activities: Mutex::new(Vec::new()),
            activity: AtomicU64::new(0),
            list: AtomicU64::new(0),
            feed: Mutex::new(Some(feed)),
            feed_tx,
            behind: Arc::default(),
            due: Notify::new(),
            persisted: watch::Sender::new(0),
            save_failed: AtomicBool::new(false),
            write: Mutex::new(()),
            closed: AtomicBool::new(false),
            path,
            subs: Mutex::new(Vec::new()),
            watches: Mutex::new(HashMap::new()),
            next_watch: AtomicU64::new(1),
            events: AtomicU64::new(0),
            loaded: Mutex::new(Some(loaded)),
        }
    }

    pub fn mark(&self) -> Mark {
        let j = guard(&self.journal);
        Mark {
            epoch: j.saved.epoch.clone(),
            revision: j.saved.revision,
            activity: self.activity.load(Ordering::SeqCst),
            list: self.list.load(Ordering::SeqCst),
        }
    }

    /// The layout or a terminal's entry in the list changed (the caller
    /// holds the state's lock): subscribers hear of it, as of activity.
    pub(crate) fn listed(&self) {
        self.list.fetch_add(1, Ordering::SeqCst);
        self.due.notify_one();
    }

    pub fn activities(&self) -> Vec<Activity> {
        guard(&self.activities).clone()
    }

    /// Writes the records now (the caller is off the event loop): the final
    /// write at a clean stop freezes the records first, so what the file
    /// holds is all any client could have seen under this epoch.
    pub fn save_now(&self, clean: bool) -> std::io::Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let _writing = guard(&self.write);
        let (file, revision) = {
            let mut j = guard(&self.journal);
            if clean {
                j.freeze();
            }
            (j.file(clean), j.saved.revision)
        };
        let result = write_file(&self.path, &file);
        if result.is_ok() {
            self.persisted.send_replace(revision);
            if clean {
                self.closed.store(true, Ordering::SeqCst);
            }
        }
        result
    }

    /// Waits until the file holds `revision` (a call's changes).
    pub async fn saved(&self, revision: u64) -> Result<(), crate::rpc::RpcError> {
        self.due.notify_one();
        let mut rx = self.persisted.subscribe();
        let done = tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|r| *r >= revision)).await;
        match done {
            Ok(Ok(_)) => Ok(()),
            _ => Err(crate::rpc::RpcError::new(
                "unavailable",
                "cannot save notifications; the change may already have been applied",
                "read them again before retrying",
            )),
        }
    }

    /// A new subscriber on `conn`'s new `channel`, opened here: it hears the
    /// next change. False: the connection holds its subscriptions already.
    /// All under the subscribers' lock (then the outbox's, as `push` takes
    /// them), so a push meanwhile never sees the subscriber without its
    /// channel, and channels closed or connections gone count no more.
    pub fn subscribe(&self, conn: &Arc<Conn>, channel: u32, mark: Mark) -> bool {
        let mut subs = guard(&self.subs);
        subs.retain(|sub| {
            let Some(c) = sub.conn.upgrade() else { return false };
            let mut open = false;
            c.with(|out| open = out.has_stream(sub.channel));
            open && !c.gone.load(Ordering::SeqCst)
        });
        let held = subs.iter().filter(|s| std::ptr::eq(s.conn.as_ptr(), Arc::as_ptr(conn))).count();
        if held >= SUBS_PER_CONN {
            return false;
        }
        conn.with(|out| out.open(channel));
        subs.push(Sub { conn: Arc::downgrade(conn), channel, sent: Some(mark) });
        true
    }

    /// A device's new watch connection: its previous one ends. Returns its
    /// id and the signal that ends it.
    pub fn watch(&self, device: &str) -> (u64, Arc<Notify>) {
        let id = self.next_watch.fetch_add(1, Ordering::SeqCst);
        let end = Arc::new(Notify::new());
        if let Some((_, old)) = guard(&self.watches).insert(device.into(), (id, end.clone())) {
            old.notify_one();
            log("watch_replaced", &[]);
        }
        (id, end)
    }

    /// A watch connection ended.
    pub fn unwatch(&self, device: &str, id: u64) {
        let mut watches = guard(&self.watches);
        if watches.get(device).is_some_and(|(at, _)| *at == id) {
            watches.remove(device);
        }
    }

    /// Sends the latest mark to every subscriber whose queue is empty;
    /// true while one still waits for its queue (its writer says when it
    /// drained: `due`).
    fn push(&self, mark: &Mark) -> bool {
        let line = format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "method": "notify", "params": {"epoch": mark.epoch, "revision": mark.revision, "activity": mark.activity, "list": mark.list}})
        );
        let mut waiting = false;
        guard(&self.subs).retain_mut(|sub| {
            let Some(conn) = sub.conn.upgrade() else { return false };
            if conn.gone.load(Ordering::SeqCst) {
                return false;
            }
            let mut keep = true;
            conn.with(|out| {
                if !out.has_stream(sub.channel) {
                    keep = false;
                } else if sub.sent.as_ref() != Some(mark) {
                    if out.queued(sub.channel) == 0 {
                        out.data(sub.channel, line.as_bytes());
                        sub.sent = Some(mark.clone());
                    } else {
                        out.signal_drain(sub.channel);
                        waiting = true;
                    }
                }
            });
            keep && !conn.gone.load(Ordering::SeqCst)
        });
        waiting
    }
}

/// tmp (created 0600), fsync, rename: the file is never readable by others,
/// not even for a moment.
fn write_file(path: &std::path::Path, file: &journal::Saved) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(file).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(&tmp)?;
    out.write_all(&bytes)?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&tmp, path)
}

/// One log field: a count or a fixed code.
pub enum F {
    N(u64),
    C(&'static str),
}

#[cfg(test)]
pub(crate) static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `core: notify event=<code> key=<count|code>…`: fixed codes and counts only.
pub fn log(event: &'static str, fields: &[(&'static str, F)]) {
    let mut line = format!("core: notify event={event}");
    for (key, value) in fields {
        match value {
            F::N(n) => line.push_str(&format!(" {key}={n}")),
            F::C(c) => line.push_str(&format!(" {key}={c}")),
        }
    }
    #[cfg(test)]
    guard(&LOGGED).push(line.clone());
    let _ = writeln!(std::io::stderr(), "{line}");
}

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { TABLE[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Standard base64 with padding, canonical only (it encodes back to itself).
pub fn unbase64(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    for chunk in text.as_bytes().chunks(4) {
        let pad = chunk.iter().rev().take_while(|c| **c == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= if i < 4 - pad { value(*c)? } else { 0 } << (18 - 6 * i);
        }
        out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
    }
    (base64(&out) == text).then_some(out)
}

/// A random version-4 UUID, lower case.
pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    crate::platform::random_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// 36 characters, lower-case hex in 8-4-4-4-12 groups.
pub fn valid_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

fn valid_text(text: &str, limit: usize, empty: bool) -> bool {
    (empty || !text.is_empty()) && text.len() <= limit && facts::text(text) == text
}

pub fn valid_activity(a: &Activity) -> bool {
    unbase64(&a.target).is_some_and(|t| t.len() == 32)
        && valid_text(&a.terminal, 128, false)
        && crate::agents::CATALOG.iter().any(|(key, _)| *key == a.agent)
        && valid_text(&a.title, 128, false)
        && valid_text(&a.project, 128, true)
        && valid_text(&a.instance, 128, false)
        && matches!(a.status.as_str(), "blocked" | "working" | "idle" | "done" | "error" | "unknown")
}

/// The terminal facts the notifier keeps: from its own events.
struct Terminals {
    core: String,
    facts: BTreeMap<u32, Facts>,
    /// Activities by target, and each terminal's target.
    values: BTreeMap<String, Activity>,
    targets: HashMap<u32, String>,
}

/// What an event did to the activities.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    None,
    /// Only a title: no transition can come of it, so it waits for the
    /// next turn to tell activity (at most once a second).
    Title,
    Other,
}

/// A terminal here by its address: past `t9` they are not decimal (`t10`
/// is the tenth, `t1b` the twentieth, `t20` the fortieth).
fn terminal_id(address: &str) -> Option<u32> {
    crate::terminals::parse_id(address)
}

impl Terminals {
    /// Every terminal's facts: only the fields they need are copied under
    /// the core lock; the rest is built after it is let go.
    fn snapshot(core: &Core) -> Terminals {
        let copied: Vec<facts::Copied> = core.lock().reg.terminals.values().map(facts::Copied::of).collect();
        let facts = copied.iter().map(|c| (c.id, Facts::copied(c))).collect();
        let mut terminals =
            Terminals { core: core.info.id.clone(), facts, values: BTreeMap::new(), targets: HashMap::new() };
        let ids: Vec<u32> = terminals.facts.keys().copied().collect();
        for id in ids {
            terminals.update(id);
        }
        terminals
    }

    /// Terminal `id`'s activity as its facts say now; true if it changed.
    fn update(&mut self, id: u32) -> bool {
        let address = crate::terminals::address(id);
        let now = self.facts.get(&id).and_then(|f| f.activity(&self.core, &address));
        let target = now.as_ref().map(|a| a.target.clone()).or_else(|| self.targets.get(&id).cloned());
        let Some(target) = target else { return false };
        if self.values.get(&target) == now.as_ref() {
            return false;
        }
        match now {
            Some(a) if self.values.contains_key(&target) || self.values.len() < MAX_ACTIVITIES => {
                self.targets.insert(id, target.clone());
                self.values.insert(target, a);
            }
            Some(_) => return false,
            None => {
                self.targets.remove(&id);
                self.values.remove(&target);
            }
        }
        true
    }

    /// One event: whether it changed an activity, and how. A program that
    /// reported with its agent out of sight is told to `reducer` here: no
    /// activity changes for it to see.
    fn take(&mut self, core: &Core, event: &Value, reducer: &mut reducer::Reducer) -> Change {
        let changed = |yes: bool, how: Change| if yes { how } else { Change::None };
        let Some(id) = event["terminal"].as_str().and_then(terminal_id) else { return Change::None };
        let data = &event["data"];
        let kind = event["type"].as_str().unwrap_or_default();
        if matches!(kind, "created" | "restarted") {
            self.facts.insert(id, Facts::of(data));
        } else if kind == "removed" {
            self.facts.remove(&id);
        } else {
            let facts = match self.facts.entry(id) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let Some(c) = core.lock().reg.terminals.get(&id).map(facts::Copied::of) else {
                        return Change::None;
                    };
                    e.insert(Facts::copied(&c))
                }
            };
            match kind {
                "status" => {
                    if facts.report(data) {
                        reducer.forget(&facts.target(&self.core, &crate::terminals::address(id)));
                    }
                }
                "foreground" => facts.foreground(data),
                "title" => {
                    facts.title = data["title"].as_str().unwrap_or_default().into();
                    return changed(self.update(id), Change::Title);
                }
                "finished" | "lost" => facts.agent = None,
                _ => return Change::None,
            }
        }
        changed(self.update(id), Change::Other)
    }

    fn list(&self) -> Vec<Activity> {
        self.values.values().cloned().collect()
    }
}

impl Core {
    /// The notifier: runs for the core's life.
    pub async fn watch_notify(self: Arc<Self>) {
        let hub = &self.notify;
        let Some(mut rx) = guard(&hub.feed).take() else { return };
        if let Some(loaded) = guard(&hub.loaded).take() {
            let result = match loaded {
                Loaded::New => "new",
                Loaded::Clean => "clean",
                Loaded::Unclean => "unclean",
                Loaded::Invalid => "invalid",
            };
            let records = guard(&hub.journal).saved.records.len() as u64;
            log("load", &[("result", F::C(result)), ("records", F::N(records))]);
        }
        let mut terminals = {
            let mut st = self.lock();
            let filter = crate::events::Filter { here_only: true, ..Default::default() };
            let sink = crate::events::Sink::Notify { tx: hub.feed_tx.clone(), behind: hub.behind.clone() };
            self.subscribe(&mut st, filter, sink);
            drop(st);
            Terminals::snapshot(&self)
        };
        let mut reducer = reducer::Reducer::default();
        let clock = tokio::time::Instant::now();
        let mono = move || clock.elapsed().as_millis() as u64;
        self.reduce(&mut reducer, &terminals, true, mono());
        let mut last_save: Option<tokio::time::Instant> = None;
        let mut saving: Option<tokio::task::JoinHandle<std::io::Result<()>>> = None;
        let mut retire = tokio::time::interval(RETIRE_EVERY);
        retire.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut published = hub.mark();
        let mut push_waiting = false;
        // When a change of activity was last told, and whether one waits for its turn.
        let mut activity_told: Option<tokio::time::Instant> = None;
        let mut activity_held = false;
        // A title changed and is not in the activities yet.
        let mut titles_waiting = false;
        loop {
            let now = tokio::time::Instant::now();
            let delivery = guard(&hub.journal).next_delivery().map(|due| clock + Duration::from_millis(due));
            let dirty = guard(&hub.journal).saved.revision != *hub.persisted.borrow()
                || hub.save_failed.load(Ordering::SeqCst)
                || last_save.is_none();
            let save_at = (dirty && saving.is_none()).then(|| last_save.map_or(now, |at| at + SAVE_EVERY));
            let activity_at =
                (activity_held || titles_waiting).then(|| activity_told.map_or(now, |at| at + ACTIVITY_EVERY));
            let far = now + Duration::from_secs(3600);
            tokio::select! {
                event = rx.recv() => {
                    let Some(event) = event else { return };
                    let mut events = vec![event];
                    while let Ok(more) = rx.try_recv() {
                        events.push(more);
                    }
                    for event in &events {
                        hub.events.fetch_add(1, Ordering::Relaxed);
                        match terminals.take(&self, event, &mut reducer) {
                            Change::None => {}
                            Change::Title => titles_waiting = true,
                            // Each other change on its own: a turn may start and end in one batch.
                            Change::Other => {
                                self.reduce(&mut reducer, &terminals, false, mono());
                                titles_waiting = false;
                            }
                        }
                    }
                }
                () = hub.due.notified() => {}
                () = tokio::time::sleep_until(delivery.unwrap_or(far)), if delivery.is_some() => {
                    let ready = guard(&hub.journal).deliver_due(crate::runtime::now_ms(), mono());
                    if ready > 0 {
                        log("ready", &[("records", F::N(ready as u64))]);
                    }
                }
                () = tokio::time::sleep_until(save_at.unwrap_or(far)), if save_at.is_some() => {
                    let hub = self.clone();
                    last_save = Some(tokio::time::Instant::now());
                    saving = Some(tokio::task::spawn_blocking(move || hub.notify.save_now(false)));
                }
                done = async { saving.as_mut().expect("saving").await }, if saving.is_some() => {
                    saving = None;
                    let failed = !matches!(done, Ok(Ok(())));
                    if failed && !hub.save_failed.load(Ordering::SeqCst) {
                        log("save_failed", &[]);
                    }
                    hub.save_failed.store(failed, Ordering::SeqCst);
                }
                _ = retire.tick() => {
                    let terminals: Vec<(String, u64)> =
                        self.lock().reg.terminals.values().map(|t| (t.address.clone(), t.created_ms)).collect();
                    let live: HashSet<String> =
                        terminals.iter().map(|(address, created)| base64(&facts::target(&self.info.id, address, *created))).collect();
                    let mut journal = guard(&hub.journal);
                    let retired = journal.retire(&live);
                    journal.expire(crate::runtime::now_ms());
                    drop(journal);
                    if retired > 0 {
                        log("retired", &[("count", F::N(retired as u64))]);
                    }
                }
                () = tokio::time::sleep_until(activity_at.unwrap_or(far)), if activity_at.is_some() => {}
            }
            if hub.behind.swap(false, Ordering::SeqCst) {
                while rx.try_recv().is_ok() {}
                terminals = Terminals::snapshot(&self);
                self.reduce(&mut reducer, &terminals, true, mono());
                titles_waiting = false;
                log("resync", &[]);
            }
            // Records, reads and mutes are told at once; activity alone at
            // most once a second (a title that keeps changing): titles that
            // changed meanwhile go into the activities when it is due.
            let now = tokio::time::Instant::now();
            let activity_due = activity_told.is_none_or(|at| now >= at + ACTIVITY_EVERY);
            if titles_waiting && activity_due {
                self.reduce(&mut reducer, &terminals, false, mono());
                titles_waiting = false;
            }
            let mark = hub.mark();
            let records_moved = mark.epoch != published.epoch || mark.revision != published.revision;
            // The list as activity: it can change as often.
            let activity_moved = mark.activity != published.activity || mark.list != published.list;
            if records_moved || (activity_moved && activity_due) {
                if activity_moved {
                    activity_told = Some(now);
                }
                activity_held = false;
                published = mark;
                push_waiting = hub.push(&published);
            } else {
                activity_held |= activity_moved;
                if push_waiting {
                    push_waiting = hub.push(&published);
                }
            }
        }
    }

    /// Every activity now into the reducer and the records.
    fn reduce(&self, reducer: &mut reducer::Reducer, terminals: &Terminals, baseline: bool, mono: u64) {
        let hub = &self.notify;
        let update = reducer.apply(terminals.list(), baseline, &mut new_uuid);
        let changed = {
            let mut activities = guard(&hub.activities);
            if *activities != update.activities {
                *activities = update.activities.clone();
                true
            } else {
                false
            }
        };
        if changed {
            hub.activity.fetch_add(1, Ordering::SeqCst);
        }
        let (records, new) = guard(&hub.journal).apply(&update, crate::runtime::now_ms(), mono);
        if !records.is_empty() {
            log("recorded", &[("records", F::N(records.len() as u64)), ("new", F::N(new as u64))]);
        }
    }
}
