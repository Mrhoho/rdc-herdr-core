//! The layout at startup. Whatever the files hold, the core starts, no
//! program is touched, and every live terminal ends up in an item or in the
//! background. `layout.json` (an older core's) is only ever read: such a core
//! put back finds its layout as it left it.
use super::convert::OldLayout;
use super::model::*;
use super::reconcile::{only_here, prune};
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

/// A live terminal started for the layout, as its labels say: what a list is
/// made from again when no file can be read.
pub struct Labelled {
    pub identity: Identity,
    /// The pane it was started for, if the label names one.
    pub pane: Option<String>,
}

enum Found<T> {
    Missing,
    Bad,
    Read(T),
}

/// What an older core left: its file's version, and the list it becomes.
struct Old {
    version: Option<u64>,
    list: Option<(Document, Vec<Identity>)>,
}

/// `app`: the app's layout document and its version, for cores so old that
/// the app kept the layout. `labelled`: oldest first.
pub fn load(state: &Path, core_id: &str, app: (&Value, u64), labelled: &[Labelled]) -> Layout {
    let read = match read::<Layout>(&state.join(FILE)) {
        Found::Read(l) if l.doc.validate().is_err() => Found::Bad,
        found => found,
    };
    let old = read_old(state, core_id, app);
    let (mut layout, changed) = match (read, old) {
        // An older core has run since: what it added comes in too.
        (Found::Read(mut l), Old { version: Some(v), list }) if l.converted != Some(v) => {
            if let Some((doc, closing)) = list {
                add(&mut l, doc, closing);
                log(format_args!("layout_merged items={}", l.doc.items.len()));
            }
            l.converted = Some(v);
            l.version = l.version.max(v).saturating_add(1);
            (l, true)
        }
        (Found::Read(l), _) => (l, false),
        (Found::Missing, Old { version, list: Some((doc, closing)) }) => {
            let found = version.is_some() || doc != Document::default() || !closing.is_empty();
            if found {
                log(format_args!("layout_converted items={}", doc.items.len()));
            }
            (Layout { version: version.unwrap_or(0) + u64::from(found), doc, closing, converted: version }, found)
        }
        (Found::Missing, Old { version, list: None }) => (rebuilt(labelled, version, "old_unreadable"), true),
        (Found::Bad, Old { version, .. }) => {
            let layout = rebuilt(labelled, version, "unreadable");
            // The bad file keeps a name of its own; it is replaced only then,
            // so a stop at any point finds one of the two under `FILE`.
            if set_aside(state).is_err() {
                log(format_args!("layout_set_aside_failed"));
                return layout;
            }
            (layout, true)
        }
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
    layout
}

fn log(line: std::fmt::Arguments) {
    let _ = writeln!(io::stderr(), "core: {line}");
}

fn read<T: DeserializeOwned>(path: &Path) -> Found<T> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_or(Found::Bad, Found::Read),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Found::Missing,
        Err(_) => Found::Bad,
    }
}

fn read_old(state: &Path, core_id: &str, (app, app_version): (&Value, u64)) -> Old {
    let (version, old) = match read::<OldLayout>(&state.join(OLD_FILE)) {
        Found::Missing => (None, OldLayout::default()),
        Found::Bad => return Old { version: None, list: None },
        Found::Read(old) => (Some(old.version), old),
    };
    Old { version, list: old.convert(core_id, app, app_version).ok() }
}

fn set_aside(state: &Path) -> io::Result<()> {
    let (from, to) = (state.join(FILE), state.join(BAD_FILE));
    let _ = std::fs::remove_file(&to);
    // A second name needs no room on a full disk.
    std::fs::hard_link(&from, &to).or_else(|_| std::fs::copy(&from, &to).map(|_| ()))
}

/// Each labelled terminal in an item of its own; splits, names and the order
/// are lost. Helpers join again when the layout is next reconciled.
fn rebuilt(labelled: &[Labelled], old_version: Option<u64>, reason: &str) -> Layout {
    let mut layout =
        Layout { version: old_version.unwrap_or(0).saturating_add(1), converted: old_version, ..Default::default() };
    for t in labelled {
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
fn add(layout: &mut Layout, mut doc: Document, closing: Vec<Identity>) {
    // Closed here, but that core shows it again: in use, not to be ended.
    layout.closing.retain(|t| !doc.identities().contains(&t));
    let known: HashSet<Identity> = layout.doc.identities().into_iter().chain(&layout.closing).cloned().collect();
    prune(&mut doc, |t| !known.contains(t));
    let mut ids: HashSet<String> = layout.doc.items.iter().filter_map(|i| i.was_space.clone()).collect();
    for mut item in doc.items {
        item.was_space = item.was_space.filter(|id| ids.insert(id.clone()));
        let shown: Vec<Identity> = item.root.identities().into_iter().cloned().collect();
        // Panes that joined an item it already has (its ids are taken) stand alone.
        if !push(&mut layout.doc, item) {
            shown.iter().for_each(|t| alone(&mut layout.doc, t, None));
        }
    }
    layout.doc.assign_colors();
    layout.closing.extend(closing.into_iter().filter(|t| !known.contains(t)));
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;
