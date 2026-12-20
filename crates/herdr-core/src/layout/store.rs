//! The layout as this core keeps it (`layout.json`), and how it follows the
//! app's own layout document until the core's layout calls take over.
use super::model::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The app's layout document among the core's opaque documents.
pub const APP_DOCUMENT: &str = "nearshell.layout";
/// The most JSON a layout may take, as the app bounds its own document.
pub const BYTES_MAX: usize = 208 * 1024;

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
pub struct Layout {
    /// Bumped by every change: what `layout` events and `layout.get` report.
    pub version: u64,
    #[serde(flatten)]
    pub doc: Document,
    /// Terminals taken out of the layout whose end is not yet confirmed:
    /// never placeable again, ended when their core can be reached.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closing: Vec<Identity>,
    /// A layout call changed it here. Until then the layout follows the
    /// app's document, re-read whenever that document changes.
    #[serde(default)]
    pub owned: bool,
    /// The version of the app's document last read.
    #[serde(default)]
    pub followed: u64,
}

/// Why the app's document was not taken; the layout stays as it was.
#[derive(Debug, PartialEq, Eq)]
pub enum FollowError {
    /// Not a version-1 document of this core.
    Incompatible,
    /// It breaks the layout's rules.
    Invalid,
}

/// The parts of the app's document the layout keeps.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppDocument {
    schema_version: u64,
    #[serde(rename = "coreID")]
    core_id: String,
    #[serde(default)]
    spaces: Vec<Space>,
    #[serde(default)]
    tombstones: Vec<AppTombstone>,
}

#[derive(Deserialize)]
struct AppTombstone {
    identity: Identity,
    phase: String,
}

impl Layout {
    /// Takes the app's document at `version` (`value` null: none) when the
    /// layout still follows it and has not read that version. Whether it
    /// changed the layout.
    pub fn follow(&mut self, core_id: &str, value: &Value, version: u64) -> Result<bool, FollowError> {
        if self.owned || version == self.followed {
            return Ok(false);
        }
        self.followed = version;
        let (doc, closing) = if value.is_null() { (Document::default(), vec![]) } else { read_app(core_id, value)? };
        if doc == self.doc && closing == self.closing {
            return Ok(false);
        }
        self.doc = doc;
        self.closing = closing;
        self.version += 1;
        Ok(true)
    }

    /// Takes out what shows another core's terminals (a guard on what was
    /// read, not a migration: this core's layout shows only its own), said
    /// in one line. Whether anything went.
    pub fn keep_here(&mut self, core_id: &str) -> bool {
        keep_here(&mut self.doc, &mut self.closing, core_id)
    }

    /// Whether `doc` fits in a layout file.
    pub fn fits(doc: &Document) -> Result<(), Error> {
        let bytes = serde_json::to_vec(doc).map_err(|_| Error::Invalid)?;
        if bytes.len() > BYTES_MAX { Err(Error::Capacity) } else { Ok(()) }
    }
}

/// Whether the app's document `value` is one the layout can take.
pub fn check_app(core_id: &str, value: &Value) -> Result<(), FollowError> {
    read_app(core_id, value).map(|_| ())
}

fn read_app(core_id: &str, value: &Value) -> Result<(Document, Vec<Identity>), FollowError> {
    let app = AppDocument::deserialize(value).map_err(|_| FollowError::Incompatible)?;
    if app.schema_version != 1 || app.core_id != core_id {
        return Err(FollowError::Incompatible);
    }
    let mut doc = Document { spaces: app.spaces };
    fix_ids(&mut doc).map_err(|_| FollowError::Invalid)?;
    doc.validate().map_err(|_| FollowError::Invalid)?;
    // An orphaned close found its terminal already replaced: nothing to end.
    let mut closing = app
        .tombstones
        .into_iter()
        .filter(|t| t.phase == "killing" || t.phase == "removing")
        .map(|t| t.identity)
        .collect();
    keep_here(&mut doc, &mut closing, core_id);
    Ok((doc, closing))
}

fn keep_here(doc: &mut Document, closing: &mut Vec<Identity>, core_id: &str) -> bool {
    let taken = super::reconcile::only_here(doc, closing, core_id);
    if taken > 0 {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "core: panes of another core taken out of the layout: {taken}");
    }
    taken > 0
}

fn fix_ids(doc: &mut Document) -> Result<(), Error> {
    fn node(n: &mut Node) -> Result<(), Error> {
        fix_id(&mut n.id)?;
        n.children.iter_mut().try_for_each(node)
    }
    for space in &mut doc.spaces {
        fix_id(&mut space.id)?;
        for tab in &mut space.tabs {
            fix_id(&mut tab.id)?;
            if let Some(zoom) = &mut tab.zoom {
                fix_id(zoom)?;
            }
            node(&mut tab.root)?;
        }
    }
    Ok(())
}
