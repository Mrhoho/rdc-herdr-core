//! The layout as this core keeps it (`items.json`).
use super::model::*;
use serde::{Deserialize, Serialize};

/// The most JSON a list may take after an edit, as the app bounds it.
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
    /// The version of the older core's layout file last taken in (`load`):
    /// another one there means such a core has run since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub converted: Option<u64>,
}

impl Layout {
    /// Whether an edit may leave `doc` so big.
    pub fn fits(doc: &Document) -> Result<(), Error> {
        let bytes = serde_json::to_vec(&doc.items).map_err(|_| Error::Invalid)?;
        if bytes.len() > BYTES_MAX { Err(Error::Capacity) } else { Ok(()) }
    }
}
