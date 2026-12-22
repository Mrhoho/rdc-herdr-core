//! Layout edits: pure transactions on a [`Document`], all or nothing.
use super::model::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One edit. Ids of new items, panes and branches come from the
/// caller, so a retried creation finds its own result instead of making a
/// second one.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    NewItem {
        item: String,
        name: String,
        pane: String,
        /// The terminal it shows (`layout.create` fills it in).
        #[serde(default)]
        identity: Identity,
    },
    Split {
        item: String,
        pane: String,
        #[serde(rename = "newPane")]
        new_pane: String,
        #[serde(default)]
        identity: Identity,
        axis: Axis,
        branch: String,
    },
    Weights {
        item: String,
        branch: String,
        values: Vec<f64>,
    },
    Swap {
        item: String,
        first: String,
        second: String,
    },
    Move {
        source: String,
        destination: String,
        pane: String,
        beside: String,
        axis: Axis,
        branch: String,
    },
    /// Takes one of several panes out into an item of its own, right after
    /// `source`.
    Detach {
        source: String,
        pane: String,
        item: String,
        name: String,
    },
    Zoom {
        item: String,
        #[serde(default)]
        pane: Option<String>,
    },
    RenamePane {
        item: String,
        pane: String,
        name: String,
    },
    ClearPaneName {
        item: String,
        pane: String,
    },
    /// Empty: named automatically again.
    RenameItem {
        item: String,
        name: String,
    },
    /// Before another (default: to the end). `order` is the whole list as
    /// the caller saw it.
    ReorderItem {
        item: String,
        #[serde(default)]
        before: Option<String>,
        order: Vec<String>,
    },
}

/// What an edit expects of an item it changes: its generation now.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Expected {
    pub id: String,
    pub generation: u64,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Edit {
    pub operation: Operation,
    #[serde(default)]
    pub expected: Vec<Expected>,
    /// New item: placed after this one (default: last).
    #[serde(default, rename = "insertAfter", skip_serializing_if = "Option::is_none")]
    pub insert_after: Option<String>,
    /// Move: before the target pane (default: after).
    #[serde(default, rename = "moveBefore", skip_serializing_if = "Option::is_none")]
    pub move_before: Option<bool>,
    /// New item: its name is the core's to change (default: when it is empty).
    #[serde(default, rename = "automaticName", skip_serializing_if = "Option::is_none")]
    pub automatic_name: Option<bool>,
    /// Split: show the new pane alone.
    #[serde(default, rename = "zoomNewPane", skip_serializing_if = "Option::is_none")]
    pub zoom_new_pane: Option<bool>,
}

/// An edit that could not be applied because the document is not what it
/// expected (a stale generation, a vanished anchor, a terminal no longer
/// placeable): read the layout again and retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict;

pub type Outcome = Result<Result<(), Conflict>, Error>;

impl Edit {
    /// The items whose generation the edit checks and bumps.
    pub fn affected_items(&self) -> HashSet<&str> {
        use Operation::*;
        match &self.operation {
            // The list's order is compared through `order` instead.
            NewItem { .. } | ReorderItem { .. } => HashSet::new(),
            Split { item, .. }
            | Weights { item, .. }
            | Swap { item, .. }
            | Zoom { item, .. }
            | RenamePane { item, .. }
            | ClearPaneName { item, .. }
            | RenameItem { item, .. } => [item.as_str()].into(),
            Detach { source, .. } => [source.as_str()].into(),
            Move { source, destination, .. } => [source.as_str(), destination.as_str()].into(),
        }
    }

    /// A creation: its new pane and the terminal it shows.
    pub fn created(&mut self) -> Option<(&str, &mut Identity)> {
        match &mut self.operation {
            Operation::NewItem { pane, identity, .. } => Some((pane, identity)),
            Operation::Split { new_pane, identity, .. } => Some((new_pane, identity)),
            _ => None,
        }
    }

    /// Whether `doc` already shows what the edit makes: a retry of one that
    /// was applied.
    pub fn done(&self, doc: &Document) -> bool {
        match &self.operation {
            Operation::NewItem { pane, identity, .. } | Operation::Split { new_pane: pane, identity, .. } => doc
                .item_with(pane)
                .and_then(|i| i.root.node(pane))
                .is_some_and(|n| n.terminal.as_ref() == Some(identity)),
            Operation::Detach { pane, item, .. } => {
                doc.item(item).is_some_and(|i| i.root.node(pane).is_some_and(Node::is_leaf))
            }
            _ => false,
        }
    }

    /// Checks every id the edit names and writes it upper case.
    pub fn fix_ids(&mut self) -> Result<(), Error> {
        use Operation::*;
        let mut ids: Vec<&mut String> = self.expected.iter_mut().map(|e| &mut e.id).collect();
        ids.extend(self.insert_after.as_mut());
        match &mut self.operation {
            NewItem { item, pane, .. } => ids.extend([item, pane]),
            Split { item, pane, new_pane, branch, .. } => ids.extend([item, pane, new_pane, branch]),
            Weights { item, branch, .. } => ids.extend([item, branch]),
            Swap { item, first, second } => ids.extend([item, first, second]),
            Move { source, destination, pane, beside, branch, .. } => {
                ids.extend([source, destination, pane, beside, branch])
            }
            Detach { source, pane, item, .. } => ids.extend([source, pane, item]),
            Zoom { item, pane } => {
                ids.push(item);
                ids.extend(pane.as_mut());
            }
            RenamePane { item, pane, .. } | ClearPaneName { item, pane } => ids.extend([item, pane]),
            RenameItem { item, .. } => ids.push(item),
            ReorderItem { item, before, order } => {
                ids.push(item);
                ids.extend(before.as_mut());
                ids.extend(order.iter_mut());
            }
        }
        ids.into_iter().try_for_each(|id| fix_id(id))
    }

    /// The edit's own rules, before it meets a document.
    pub fn validate(&self) -> Result<(), Error> {
        use Operation::*;
        let affected = self.affected_items();
        let named: HashSet<&str> = self.expected.iter().map(|e| e.id.as_str()).collect();
        if named != affected || self.expected.len() != affected.len() {
            return Err(Error::Invalid);
        }
        let op = &self.operation;
        if (self.automatic_name.is_some() || self.insert_after.is_some()) && !matches!(op, NewItem { .. })
            || self.move_before.is_some() && !matches!(op, Move { .. })
            || self.zoom_new_pane.is_some() && !matches!(op, Split { .. })
        {
            return Err(Error::Invalid);
        }
        let ok = match op {
            NewItem { name, identity, .. } => {
                identity.well_formed() && name_ok(name) && !(name.is_empty() && self.automatic_name == Some(false))
            }
            Split { identity, .. } => identity.well_formed(),
            Detach { name, .. } | RenamePane { name, .. } | RenameItem { name, .. } => name_ok(name),
            Weights { values, .. } => {
                values.len() <= PANES_PER_ITEM && values.iter().all(|v| v.is_finite() && *v > 0.0)
            }
            ReorderItem { item, before, order } => {
                let unique: HashSet<&String> = order.iter().collect();
                order.len() <= ITEMS_MAX
                    && unique.len() == order.len()
                    && order.contains(item)
                    && before.as_ref().is_none_or(|b| b != item && order.contains(b))
            }
            Swap { .. } | Move { .. } | Zoom { .. } | ClearPaneName { .. } => true,
        };
        if ok { Ok(()) } else { Err(Error::Invalid) }
    }

    /// Applies the edit to `doc` (all or nothing). New panes take a
    /// terminal from `background`, which loses it.
    pub fn apply(&self, doc: &mut Document, background: &mut Vec<Background>) -> Outcome {
        use Operation::*;
        self.validate()?;
        for e in &self.expected {
            if doc.item(&e.id).is_none_or(|i| i.generation != e.generation) {
                return Ok(Err(Conflict));
            }
        }
        let generation = self.expected.iter().map(|e| e.generation).max().unwrap_or(0);
        // A moved pane's new item never shows a generation lower than its old one.
        let generation = generation.checked_add(1).ok_or(Error::Invalid)?;
        let mut next = doc.clone();
        let mut pool = background.clone();
        let mut take = |id: &str, identity: &Identity| -> Option<Node> {
            let i = pool.iter().position(|u| &u.identity == identity)?;
            let mut node = Node::leaf(id.to_string(), identity.clone());
            node.adoption = pool.remove(i).effect;
            Some(node)
        };
        let made = |id: &String, name: &String, automatic: bool, generation: u64, root: Node| Item {
            id: id.clone(),
            name: name.clone(),
            automatic_name: automatic,
            color_index: None,
            generation,
            root,
            zoom: None,
            was_space: None,
        };
        match &self.operation {
            NewItem { item, name, pane, identity } => {
                let Some(node) = take(pane, identity) else { return Ok(Err(Conflict)) };
                let at = match &self.insert_after {
                    Some(anchor) => match next.items.iter().position(|i| &i.id == anchor) {
                        Some(i) => i + 1,
                        None => return Ok(Err(Conflict)),
                    },
                    None => next.items.len(),
                };
                let automatic = self.automatic_name.unwrap_or(name.is_empty());
                next.items.insert(at, made(item, name, automatic, 1, node));
            }
            Split { item, pane, new_pane, identity, axis, branch } => {
                let i = next.locate(item)?;
                let Some(node) = take(new_pane, identity) else { return Ok(Err(Conflict)) };
                next.items[i].root.split(pane, node, *axis, branch, false)?;
                if self.zoom_new_pane == Some(true) {
                    next.items[i].zoom = Some(new_pane.clone());
                }
            }
            Weights { item, branch, values } => {
                let i = next.locate(item)?;
                let node = next.items[i].root.node_mut(branch).ok_or(Error::Invalid)?;
                if node.is_leaf() || node.children.len() != values.len() {
                    return Err(Error::Invalid);
                }
                node.weights = values.clone();
            }
            Swap { item, first, second } => {
                let i = next.locate(item)?;
                let (a, b) = (leaf(&next.items[i], first)?, leaf(&next.items[i], second)?);
                if first == second {
                    return Err(Error::Invalid);
                }
                next.items[i].root.swap(&a, &b);
            }
            Move { source, destination, pane, beside, axis, branch } => {
                let (from, to) = (next.locate(source)?, next.locate(destination)?);
                let node = leaf(&next.items[from], pane)?;
                leaf(&next.items[to], beside)?;
                if pane == beside {
                    return Err(Error::Invalid);
                }
                let identity = node.terminal.clone().unwrap();
                let gone: HashSet<&Identity> = [&identity].into();
                let before = self.move_before.unwrap_or(false);
                if from == to {
                    next.items[from].root.remove(&gone);
                    next.items[from].root.split(beside, node, *axis, branch, before)?;
                } else {
                    next.items[to].root.split(beside, node, *axis, branch, before)?;
                    if next.items[from].root.remove(&gone) {
                        next.items.remove(from);
                    } else {
                        next.items[from].fix_zoom();
                    }
                }
            }
            Detach { source, pane, item, name } => {
                let i = next.locate(source)?;
                let node = leaf(&next.items[i], pane)?;
                let identity = node.terminal.clone().unwrap();
                // An item's only pane already has an item of its own.
                if next.items[i].root.remove(&[&identity].into()) {
                    return Err(Error::Invalid);
                }
                next.items[i].fix_zoom();
                next.items.insert(i + 1, made(item, name, name.is_empty(), generation, node));
            }
            ReorderItem { item, before, order } => {
                if !next.items.iter().map(|i| &i.id).eq(order) {
                    return Ok(Err(Conflict));
                }
                let moved = next.items.remove(next.locate(item)?);
                let at = before.as_ref().map_or(Ok(next.items.len()), |b| next.locate(b))?;
                next.items.insert(at, moved);
            }
            RenamePane { item, pane, name } => {
                let i = next.locate(item)?;
                rename(&mut next.items[i].root, pane, Some(name.clone()))?;
            }
            ClearPaneName { item, pane } => {
                let i = next.locate(item)?;
                rename(&mut next.items[i].root, pane, None)?;
            }
            RenameItem { item, name } => {
                let i = next.locate(item)?;
                next.items[i].name = name.clone();
                next.items[i].automatic_name = name.is_empty();
            }
            Zoom { item, pane } => {
                let i = next.locate(item)?;
                if let Some(pane) = pane {
                    leaf(&next.items[i], pane)?;
                }
                next.items[i].zoom = pane.clone();
            }
        }
        let affected = self.affected_items();
        for item in next.items.iter_mut().filter(|i| affected.contains(i.id.as_str())) {
            item.generation = generation;
        }
        next.assign_colors();
        next.validate()?;
        *doc = next;
        *background = pool;
        Ok(Ok(()))
    }
}

/// The pane `id` of `item`.
fn leaf(item: &Item, id: &str) -> Result<Node, Error> {
    item.root.node(id).filter(|n| n.is_leaf()).cloned().ok_or(Error::Invalid)
}

fn rename(root: &mut Node, pane: &str, name: Option<String>) -> Result<(), Error> {
    let leaf = root.node_mut(pane).filter(|n| n.is_leaf()).ok_or(Error::Invalid)?;
    leaf.display_name = name;
    Ok(())
}
