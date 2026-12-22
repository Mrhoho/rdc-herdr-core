//! Reading the layout of older cores: Spaces of tabs, in `layout.json` or,
//! older still, in the app's own document. Every tab becomes an item with its
//! id, tree, zoom and generation as they were. The app shows a core that still
//! has Spaces by the same rules (`testdata/item-conversion.json`), so the list
//! stays the same when that core is updated.
use super::model::*;
use serde::Deserialize;
use serde_json::Value;

/// Converted names longer than this together (UTF-8) take their short form.
const NAMES_BYTES_MAX: usize = 16 * 1024;

#[derive(Deserialize)]
pub struct Tab {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub generation: u64,
    pub root: Node,
    #[serde(default)]
    pub zoom: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub automatic_name: Option<bool>,
    #[serde(default)]
    pub color_index: Option<usize>,
}

/// `layout.json`.
#[derive(Deserialize, Default)]
pub struct OldLayout {
    pub version: u64,
    pub spaces: Vec<Space>,
    #[serde(default)]
    pub closing: Vec<Identity>,
    /// Changed by a layout call; until then it follows the app's document.
    #[serde(default)]
    owned: bool,
    /// The version of the app's document last read.
    #[serde(default)]
    followed: u64,
}

/// The parts of the app's document a layout keeps.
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

impl OldLayout {
    /// The items and unfinished closes, after reading the app's document (at
    /// `version`) one last time if the layout still follows it. A document it
    /// cannot take leaves it as it is.
    pub fn convert(self, core_id: &str, app: &Value, version: u64) -> Result<(Document, Vec<Identity>), Error> {
        if !self.owned && version != self.followed {
            if app.is_null() {
                return Ok(Default::default());
            }
            if let Some(read) = read_app(core_id, app) {
                return Ok(read);
            }
        }
        Ok((items(self.spaces)?, self.closing))
    }
}

fn read_app(core_id: &str, value: &Value) -> Option<(Document, Vec<Identity>)> {
    let app = AppDocument::deserialize(value).ok()?;
    if app.schema_version != 1 || app.core_id != core_id {
        return None;
    }
    // An orphaned close found its terminal already replaced: nothing to end.
    let unfinished = |t: &AppTombstone| t.phase == "killing" || t.phase == "removing";
    let closing = app.tombstones.into_iter().filter(unfinished).map(|t| t.identity).collect();
    Some((items(app.spaces).ok()?, closing))
}

/// The list Spaces of tabs become, all of it or nothing.
///
/// Names the user gave are kept: `Space · tab` when both have one; a tab
/// without one in a named Space takes the Space's, with its place from the
/// second on. A tab with neither is named automatically. If the names
/// together are too long, a tab with a name keeps only that, and of the tabs
/// without one only a Space's first takes the Space's.
pub fn items(spaces: Vec<Space>) -> Result<Document, Error> {
    if spaces.iter().any(|s| s.tabs.is_empty() || !name_ok(&s.name) || s.tabs.iter().any(|t| !name_ok(&t.name))) {
        return Err(Error::Invalid);
    }
    let mut names = names(&spaces, false);
    if names.iter().map(|(name, _)| name.len()).sum::<usize>() > NAMES_BYTES_MAX {
        names = self::names(&spaces, true);
    }
    let mut names = names.into_iter();
    let mut doc = Document::default();
    for space in spaces {
        let mut first = Some((space.id, space.color_index));
        for tab in space.tabs {
            let (name, automatic_name) = names.next().expect("a name for each tab");
            let (was_space, color_index) = first.take().map_or((None, None), |(id, color)| (Some(id), color));
            doc.items.push(Item {
                id: tab.id,
                name,
                automatic_name,
                color_index,
                generation: tab.generation,
                root: tab.root,
                zoom: tab.zoom,
                was_space,
            });
        }
    }
    fix_ids(&mut doc)?;
    // Its rules first: a color out of range is not one to count.
    doc.validate()?;
    doc.assign_colors();
    Ok(doc)
}

/// Each tab's name as an item, and whether the core may change it.
fn names(spaces: &[Space], short: bool) -> Vec<(String, bool)> {
    let of = |space: &Space, i: usize, tab: &Tab| -> (String, bool) {
        if space.automatic_name == Some(true) || space.name.is_empty() {
            return match (tab.name.is_empty(), i) {
                (false, _) => (tab.name.clone(), false),
                (true, 0) => (space.name.clone(), true),
                (true, _) => (String::new(), true),
            };
        }
        if tab.name.is_empty() {
            return match i {
                0 => (space.name.clone(), false),
                _ if short => (String::new(), true),
                _ => (fitting(&space.name, " ", &(i + 1).to_string()), false),
            };
        }
        let alone = short || tab.name == space.name;
        (if alone { tab.name.clone() } else { fitting(&space.name, " · ", &tab.name) }, false)
    };
    spaces.iter().flat_map(|s| s.tabs.iter().enumerate().map(move |(i, t)| of(s, i, t))).collect()
}

/// `head` cut so that `tail`, which tells the item from its siblings, stays
/// whole within the most a name may have; with no room for any of it, `tail` alone.
fn fitting(head: &str, separator: &str, tail: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    let count = |s: &str| s.graphemes(true).count();
    match NAME_MAX.saturating_sub(count(separator) + count(tail)) {
        0 => tail.into(),
        room => head.graphemes(true).take(room).chain([separator, tail]).collect(),
    }
}

fn fix_ids(doc: &mut Document) -> Result<(), Error> {
    fn node(n: &mut Node) -> Result<(), Error> {
        fix_id(&mut n.id)?;
        n.children.iter_mut().try_for_each(node)
    }
    for item in &mut doc.items {
        fix_id(&mut item.id)?;
        [&mut item.zoom, &mut item.was_space].into_iter().flatten().try_for_each(|id| fix_id(id))?;
        node(&mut item.root)?;
    }
    Ok(())
}
