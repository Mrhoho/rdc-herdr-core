//! The layout at startup. Whatever the files hold, the core starts, no
//! program is touched, and every live terminal ends up in an item or in the
//! background. `layout.json` (an older core's) is only ever read: such a core
//! put back finds its layout as it left it.
//!
//! A file that cannot be read just now is not a damaged one: nothing is
//! written until it can be, and no other list is made up meanwhile: clients
//! would take its items for the real ones, and forget what they keep of those.
use super::convert::OldLayout;
use super::model::*;
use super::reconcile::{Seen, by_address, join, only_here, prune};
use super::store::Layout;
use crate::paths::write_atomic;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::Path;

pub const FILE: &str = "items.json";
const OLD_FILE: &str = "layout.json";
const BAD_FILE: &str = "items.json.bad";
/// Where a bad file goes when something that cannot be removed has that name.
const BAD_FILE_TOO: &str = "items.json.bad.2";

/// How often a start reads a file that cannot be read just now, and how long
/// it waits between (ms).
const TRIES: u32 = 5;
const WAIT: u64 = 100;

enum Found<T> {
    Missing,
    /// It is there, but the system does not give it (now).
    Unread(io::ErrorKind),
    Bad,
    Read(T),
}

/// What an older core left: its file's version, and the list it becomes.
struct Old {
    version: Option<u64>,
    list: Option<(Document, Vec<Identity>)>,
    unread: Option<io::ErrorKind>,
}

/// `app`: the app's layout document and its version, for cores so old that
/// the app kept the layout. `terminals`: oldest first. None: a file cannot be
/// read just now, and `attempt` is to be called again later.
pub fn load(state: &Path, core_id: &str, app: (&Value, u64), terminals: &[Seen]) -> Option<Layout> {
    let mut tries = 1;
    let why = loop {
        match attempt(state, core_id, app, terminals) {
            Ok(layout) => return Some(layout),
            Err(_) if tries < TRIES => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(WAIT));
            }
            Err(why) => break why,
        }
    };
    log(format_args!("layout_unread error={why:?}"));
    None
}

/// As `load`, once; an error where a file cannot be read just now, with
/// nothing written.
pub fn attempt(state: &Path, core_id: &str, app: (&Value, u64), terminals: &[Seen]) -> Result<Layout, io::ErrorKind> {
    let read = match read::<Layout>(&state.join(FILE)) {
        Found::Unread(why) => return Err(why),
        Found::Read(l) if l.doc.validate().is_err() => Found::Bad,
        found => found,
    };
    let old = read_old(state, core_id, app);
    // Beside a good list, an older core's file can wait for the next start.
    if let (Some(why), false) = (old.unread, matches!(read, Found::Read(_))) {
        return Err(why);
    }
    let (mut layout, changed) = match (read, old) {
        // An older core has run since: what it added comes in too.
        (Found::Read(mut l), Old { version: Some(v), list, .. }) if l.converted != Some(v) => {
            if let Some((doc, closing)) = list {
                add(&mut l, doc, closing, terminals);
                log(format_args!("layout_merged items={}", l.doc.items.len()));
            }
            l.converted = Some(v);
            l.version = l.version.max(v).saturating_add(1);
            (l, true)
        }
        (Found::Read(l), _) => (l, false),
        (Found::Missing, Old { version, list: Some((doc, closing)), .. }) => {
            let found = version.is_some() || doc != Document::default() || !closing.is_empty();
            if found {
                log(format_args!("layout_converted items={}", doc.items.len()));
            }
            let version_now = version.unwrap_or(0).saturating_add(u64::from(found));
            (Layout { version: version_now, doc, closing, converted: version }, found)
        }
        (Found::Missing, Old { version, .. }) => (rebuilt(terminals, version, Vec::new(), "old_unreadable"), true),
        (Found::Bad, Old { version, list, .. }) => {
            // The bad file keeps a name of its own; it is replaced only then,
            // so a stop at any point finds one of the two under `FILE`.
            set_aside(state).map_err(|e| e.kind())?;
            let closing = list.map(|(_, closing)| closing).unwrap_or_default();
            (rebuilt(terminals, version, closing, "unreadable"), true)
        }
        (Found::Unread(why), _) => return Err(why),
    };
    // This core's layout shows only its own terminals.
    let foreign = only_here(&mut layout.doc, &mut layout.closing, core_id);
    if foreign > 0 {
        log(format_args!("layout_foreign_panes count={foreign}"));
    }
    if changed || foreign > 0 {
        let bytes = serde_json::to_vec(&layout).expect("layout serializes");
        // Kept in memory then; the next change or start writes it.
        if let Err(e) = write_atomic(&state.join(FILE), &bytes) {
            log(format_args!("layout_save_failed error={:?}", e.kind()));
        }
    }
    Ok(layout)
}

fn log(line: std::fmt::Arguments) {
    let _ = writeln!(io::stderr(), "core: {line}");
}

fn read<T: DeserializeOwned>(path: &Path) -> Found<T> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_or(Found::Bad, Found::Read),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Found::Missing,
        // A folder in its place never becomes readable.
        Err(_) if path.is_dir() => Found::Bad,
        Err(e) => Found::Unread(e.kind()),
    }
}

fn read_old(state: &Path, core_id: &str, (app, app_version): (&Value, u64)) -> Old {
    let (version, old) = match read::<OldLayout>(&state.join(OLD_FILE)) {
        Found::Missing => (None, OldLayout::default()),
        Found::Bad => return Old { version: None, list: None, unread: None },
        Found::Unread(why) => return Old { version: None, list: None, unread: Some(why) },
        Found::Read(old) => (Some(old.version), old),
    };
    Old { version, list: old.convert(core_id, app, app_version).ok(), unread: None }
}

fn set_aside(state: &Path) -> io::Result<()> {
    let from = state.join(FILE);
    let to = |name: &str| {
        let to = state.join(name);
        let _ = std::fs::remove_file(&to);
        if from.is_dir() {
            return std::fs::rename(&from, &to);
        }
        // A second name needs no room on a full disk.
        std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ()))
    };
    to(BAD_FILE).or_else(|_| to(BAD_FILE_TOO))
}

/// Each terminal started for the layout in an item of its own, but those that
/// were closing; splits, names and the order are lost. Helpers join again
/// when the layout is next reconciled.
fn rebuilt(terminals: &[Seen], old_version: Option<u64>, closing: Vec<Identity>, reason: &str) -> Layout {
    let version = old_version.unwrap_or(0).saturating_add(1);
    let mut layout = Layout { version, converted: old_version, closing, ..Default::default() };
    for t in terminals.iter().filter(|t| t.live && t.app && !layout.closing.contains(&t.identity)) {
        alone(&mut layout.doc, &t.identity, t.pane.as_deref());
    }
    layout.doc.assign_colors();
    log(format_args!("layout_rebuilt reason={reason} items={}", layout.doc.items.len()));
    layout
}

/// Adds an item showing just `identity`, if the list has room.
fn alone(doc: &mut Document, identity: &Identity, pane: Option<&str>) {
    let pane = pane.map(String::from).and_then(|mut id| fix_id(&mut id).ok().map(|()| id));
    // A pane id another terminal has too names only the first.
    for id in pane.into_iter().chain([made_id("pane", identity)]) {
        let item = Item {
            id: made_id("item", identity),
            name: String::new(),
            automatic_name: true,
            color_index: None,
            generation: 1,
            root: Node::leaf(id, identity.clone()),
            zoom: None,
            was_space: None,
        };
        if push(doc, item) {
            return;
        }
    }
}

fn push(doc: &mut Document, item: Item) -> bool {
    doc.items.push(item);
    let ok = doc.validate().is_ok();
    if !ok {
        doc.items.pop();
    }
    ok
}

/// An id that is the same each time for one terminal (a UUID of version 8).
fn made_id(kind: &str, identity: &Identity) -> String {
    use sha2::Digest;
    let of = format!("{kind} {} {} {}", identity.core_id, identity.address, identity.created_ms);
    let mut b = [0; 16];
    b.copy_from_slice(&sha2::Sha256::digest(of.as_bytes())[..16]);
    (b[6], b[8]) = (b[6] & 0x0f | 0x80, b[8] & 0x3f | 0x80);
    let hex: String = b.iter().map(|b| format!("{b:02X}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Adds what `layout` does not have yet; what it has stays as it is.
fn add(layout: &mut Layout, mut doc: Document, closing: Vec<Identity>, terminals: &[Seen]) {
    // Closed here, but that core shows it again: in use, not to be ended.
    layout.closing.retain(|t| !doc.identities().contains(&t));
    let known: HashSet<Identity> = layout.doc.identities().into_iter().chain(&layout.closing).cloned().collect();
    prune(&mut doc, |t| !known.contains(t));
    let mut ids: HashSet<String> = layout.doc.items.iter().filter_map(|i| i.was_space.clone()).collect();
    let mut left: Vec<Identity> = Vec::new();
    for mut item in doc.items {
        item.was_space = item.was_space.filter(|id| ids.insert(id.clone()));
        let shown: Vec<Identity> = item.root.identities().into_iter().cloned().collect();
        // Panes added to an item it already has: its ids are taken.
        if !push(&mut layout.doc, item) {
            left.extend(shown);
        }
    }
    // Each goes beside the terminal that started it, as it would have here,
    // else stands alone: shown there, it is shown here too.
    let by_address = by_address(terminals);
    left.sort_by_key(|t| t.created_ms);
    for t in left {
        let mut kinds = ["pane", "branch"].into_iter();
        let mut new_id = || made_id(kinds.next().unwrap_or_default(), &t);
        let mut joined = layout.doc.clone();
        let seen = by_address.get(t.address.as_str()).filter(|s| s.identity == t);
        if seen.is_some_and(|s| join(&mut joined, &by_address, s, &mut new_id)) && joined.validate().is_ok() {
            layout.doc = joined;
        } else {
            alone(&mut layout.doc, &t, None);
        }
    }
    layout.doc.assign_colors();
    layout.closing.extend(closing.into_iter().filter(|t| !known.contains(t)));
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;
