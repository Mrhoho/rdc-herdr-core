//! Layout edits: pure transactions on a [`Document`], all or nothing.
use super::model::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One edit. Ids of new Spaces, tabs, panes and branches come from the
/// caller, so a retried creation finds its own result instead of making a
/// second one.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    NewSpace {
        space: String,
        name: String,
        tab: String,
        #[serde(rename = "tabName")]
        tab_name: String,
        pane: String,
        /// The terminal it shows (`layout.create` fills it in).
        #[serde(default)]
        identity: Identity,
    },
    NewTab {
        space: String,
        tab: String,
        name: String,
        pane: String,
        #[serde(default)]
        identity: Identity,
    },
    Split {
        tab: String,
        pane: String,
        #[serde(rename = "newPane")]
        new_pane: String,
        #[serde(default)]
        identity: Identity,
        axis: Axis,
        branch: String,
    },
    Weights {
        tab: String,
        branch: String,
        values: Vec<f64>,
    },
    Swap {
        tab: String,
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
    Zoom {
        tab: String,
        #[serde(default)]
        pane: Option<String>,
    },
    RenamePane {
        tab: String,
        pane: String,
        name: String,
    },
    ClearPaneName {
        tab: String,
        pane: String,
    },
    RenameTab {
        tab: String,
        name: String,
    },
    ReorderSpace {
        space: String,
        #[serde(default)]
        before: Option<String>,
        order: Vec<String>,
        #[serde(rename = "writerTab")]
        writer_tab: String,
    },
    RenameSpace {
        space: String,
        name: String,
        tabs: Vec<String>,
    },
}

/// What an edit expects of a tab it changes: its generation now. (The app
/// sends whole tabs; only the id and generation are read.)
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
    /// New tab: placed after this tab (default: last).
    #[serde(default, rename = "insertAfterTab", skip_serializing_if = "Option::is_none")]
    pub insert_after_tab: Option<String>,
    /// Move: before the target pane (default: after).
    #[serde(default, rename = "moveBefore", skip_serializing_if = "Option::is_none")]
    pub move_before: Option<bool>,
    /// New Space: named automatically (default: when its name is empty).
    #[serde(default, rename = "automaticSpaceName", skip_serializing_if = "Option::is_none")]
    pub automatic_space_name: Option<bool>,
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
    /// The tabs whose generation the edit checks and bumps.
    pub fn affected_tabs(&self) -> HashSet<&str> {
        use Operation::*;
        match &self.operation {
            NewSpace { .. } | NewTab { .. } => HashSet::new(),
            ReorderSpace { writer_tab, .. } => [writer_tab.as_str()].into(),
            RenameSpace { tabs, .. } => tabs.iter().map(String::as_str).collect(),
            RenamePane { tab, .. }
            | ClearPaneName { tab, .. }
            | RenameTab { tab, .. }
            | Split { tab, .. }
            | Weights { tab, .. }
            | Swap { tab, .. }
            | Zoom { tab, .. } => [tab.as_str()].into(),
            Move { source, destination, .. } => [source.as_str(), destination.as_str()].into(),
        }
    }

    /// A creation: its new pane and the terminal it shows.
    pub fn created(&mut self) -> Option<(&str, &mut Identity)> {
        match &mut self.operation {
            Operation::NewSpace { pane, identity, .. } | Operation::NewTab { pane, identity, .. } => {
                Some((pane, identity))
            }
            Operation::Split { new_pane, identity, .. } => Some((new_pane, identity)),
            _ => None,
        }
    }

    /// Checks every id the edit names and writes it upper case.
    pub fn fix_ids(&mut self) -> Result<(), Error> {
        use Operation::*;
        let mut ids: Vec<&mut String> = self.expected.iter_mut().map(|e| &mut e.id).collect();
        ids.extend(self.insert_after_tab.as_mut());
        match &mut self.operation {
            NewSpace { space, tab, pane, .. } => ids.extend([space, tab, pane]),
            NewTab { space, tab, pane, .. } => ids.extend([space, tab, pane]),
            Split { tab, pane, new_pane, branch, .. } => ids.extend([tab, pane, new_pane, branch]),
            Weights { tab, branch, .. } => ids.extend([tab, branch]),
            Swap { tab, first, second } => ids.extend([tab, first, second]),
            Move { source, destination, pane, beside, branch, .. } => {
                ids.extend([source, destination, pane, beside, branch])
            }
            Zoom { tab, pane } => {
                ids.push(tab);
                ids.extend(pane.as_mut());
            }
            RenamePane { tab, pane, .. } | ClearPaneName { tab, pane } => ids.extend([tab, pane]),
            RenameTab { tab, .. } => ids.push(tab),
            ReorderSpace { space, before, order, writer_tab } => {
                ids.extend([space, writer_tab]);
                ids.extend(before.as_mut());
                ids.extend(order.iter_mut());
            }
            RenameSpace { space, tabs, .. } => {
                ids.push(space);
                ids.extend(tabs.iter_mut());
            }
        }
        ids.into_iter().try_for_each(|id| fix_id(id))
    }

    /// The edit's own rules, before it meets a document.
    pub fn validate(&self) -> Result<(), Error> {
        use Operation::*;
        let affected = self.affected_tabs();
        let named: HashSet<&str> = self.expected.iter().map(|e| e.id.as_str()).collect();
        if named != affected || self.expected.len() != affected.len() {
            return Err(Error::Invalid);
        }
        if self.automatic_space_name.is_some() && !matches!(self.operation, NewSpace { .. }) {
            return Err(Error::Invalid);
        }
        if self.insert_after_tab.is_some() && !matches!(self.operation, NewTab { .. }) {
            return Err(Error::Invalid);
        }
        if self.move_before.is_some() && !matches!(self.operation, Move { .. }) {
            return Err(Error::Invalid);
        }
        if self.zoom_new_pane.is_some() && !matches!(self.operation, Split { .. }) {
            return Err(Error::Invalid);
        }
        match &self.operation {
            NewSpace { identity, .. } | NewTab { identity, .. } | Split { identity, .. } if !identity.well_formed() => {
                return Err(Error::Invalid);
            }
            ReorderSpace { space, before, order, .. } => {
                let unique: HashSet<&String> = order.iter().collect();
                if order.len() > SPACES_MAX
                    || unique.len() != order.len()
                    || !order.contains(space)
                    || before.as_ref() == Some(space)
                    || before.as_ref().is_some_and(|b| !order.contains(b))
                {
                    return Err(Error::Invalid);
                }
            }
            NewSpace { name, tab_name, .. } if !name_ok(name) || !name_ok(tab_name) => return Err(Error::Invalid),
            RenamePane { name, .. } | RenameSpace { name, .. } | RenameTab { name, .. } | NewTab { name, .. }
                if !name_ok(name) =>
            {
                return Err(Error::Invalid);
            }
            Weights { values, .. }
                if values.len() > PANES_PER_TAB || !values.iter().all(|v| v.is_finite() && *v > 0.0) =>
            {
                return Err(Error::Invalid);
            }
            _ => {}
        }
        Ok(())
    }

    /// Applies the edit to `doc` (all or nothing). New panes take a
    /// terminal from `unplaced`, which loses it.
    pub fn apply(&self, doc: &mut Document, unplaced: &mut Vec<Unplaced>) -> Outcome {
        use Operation::*;
        self.validate()?;
        for e in &self.expected {
            if doc.tab(&e.id).is_none_or(|t| t.generation != e.generation) {
                return Ok(Err(Conflict));
            }
        }
        let mut next = doc.clone();
        let mut pool = unplaced.clone();
        let mut take = |id: &str, identity: &Identity| -> Option<Node> {
            let i = pool.iter().position(|u| &u.identity == identity)?;
            let mut node = Node::leaf(id.to_string(), identity.clone());
            node.adoption = pool.remove(i).effect;
            Some(node)
        };
        match &self.operation {
            NewSpace { space, name, tab, tab_name, pane, identity } => {
                let Some(node) = take(pane, identity) else { return Ok(Err(Conflict)) };
                next.spaces.push(Space {
                    id: space.clone(),
                    name: name.clone(),
                    tabs: vec![Tab { id: tab.clone(), name: tab_name.clone(), generation: 1, root: node, zoom: None }],
                    automatic_name: Some(self.automatic_space_name.unwrap_or(name.is_empty())),
                    color_index: None,
                });
            }
            NewTab { space, tab, name, pane, identity } => {
                let Some(s) = next.spaces.iter().position(|x| &x.id == space) else { return Ok(Err(Conflict)) };
                let Some(node) = take(pane, identity) else { return Ok(Err(Conflict)) };
                let at = match &self.insert_after_tab {
                    Some(anchor) => match next.spaces[s].tabs.iter().position(|t| &t.id == anchor) {
                        Some(i) => i + 1,
                        None => return Ok(Err(Conflict)),
                    },
                    None => next.spaces[s].tabs.len(),
                };
                next.spaces[s]
                    .tabs
                    .insert(at, Tab { id: tab.clone(), name: name.clone(), generation: 1, root: node, zoom: None });
            }
            Split { tab, pane, new_pane, identity, axis, branch } => {
                let (s, t) = next.locate(tab)?;
                let Some(node) = take(new_pane, identity) else { return Ok(Err(Conflict)) };
                next.spaces[s].tabs[t].root.split(pane, node, *axis, branch, false)?;
                if self.zoom_new_pane == Some(true) {
                    next.spaces[s].tabs[t].zoom = Some(new_pane.clone());
                }
            }
            Weights { tab, branch, values } => {
                let (s, t) = next.locate(tab)?;
                let node = next.spaces[s].tabs[t].root.node_mut(branch).ok_or(Error::Invalid)?;
                if node.is_leaf() || node.children.len() != values.len() {
                    return Err(Error::Invalid);
                }
                node.weights = values.clone();
            }
            Swap { tab, first, second } => {
                let (s, t) = next.locate(tab)?;
                let root = &next.spaces[s].tabs[t].root;
                let (Some(a), Some(b)) = (root.node(first), root.node(second)) else { return Err(Error::Invalid) };
                if first == second || !a.is_leaf() || !b.is_leaf() {
                    return Err(Error::Invalid);
                }
                let (a, b) = (a.clone(), b.clone());
                next.spaces[s].tabs[t].root.swap(&a, &b);
            }
            Move { source, destination, pane, beside, axis, branch } => {
                let (s, t) = next.locate(source)?;
                let (ds, dt) = next.locate(destination)?;
                let node =
                    next.spaces[s].tabs[t].root.node(pane).filter(|n| n.is_leaf()).cloned().ok_or(Error::Invalid)?;
                if pane == beside || !next.spaces[ds].tabs[dt].root.node(beside).is_some_and(Node::is_leaf) {
                    return Err(Error::Invalid);
                }
                let identity = node.terminal.clone().unwrap();
                let gone: HashSet<&Identity> = [&identity].into();
                let before = self.move_before.unwrap_or(false);
                if source == destination {
                    next.spaces[s].tabs[t].root.remove(&gone);
                    next.spaces[s].tabs[t].root.split(beside, node, *axis, branch, before)?;
                } else {
                    next.spaces[ds].tabs[dt].root.split(beside, node, *axis, branch, before)?;
                    if next.spaces[s].tabs[t].root.remove(&gone) {
                        next.spaces[s].tabs.remove(t);
                    } else if next.spaces[s].tabs[t].zoom.as_ref() == Some(pane) {
                        next.spaces[s].tabs[t].zoom = None;
                    }
                    if next.spaces[s].tabs.is_empty() {
                        next.spaces.remove(s);
                    }
                }
            }
            ReorderSpace { space, before, order, .. } => {
                let ids: Vec<&String> = next.spaces.iter().map(|s| &s.id).collect();
                if ids.len() != order.len() || ids.iter().zip(order).any(|(a, b)| *a != b) {
                    return Ok(Err(Conflict));
                }
                let Some(i) = next.spaces.iter().position(|s| &s.id == space) else { return Ok(Err(Conflict)) };
                let moved = next.spaces.remove(i);
                let at = before
                    .as_ref()
                    .and_then(|b| next.spaces.iter().position(|s| &s.id == b))
                    .unwrap_or(next.spaces.len());
                next.spaces.insert(at, moved);
            }
            RenameSpace { space, name, tabs } => {
                let Some(s) = next.spaces.iter().position(|x| &x.id == space) else { return Ok(Err(Conflict)) };
                let have: HashSet<&String> = next.spaces[s].tabs.iter().map(|t| &t.id).collect();
                let want: HashSet<&String> = tabs.iter().collect();
                if have != want || want.len() != tabs.len() {
                    return Ok(Err(Conflict));
                }
                next.spaces[s].name = name.clone();
                next.spaces[s].automatic_name = Some(name.is_empty());
            }
            RenamePane { tab, pane, name } => {
                let (s, t) = next.locate(tab)?;
                rename(&mut next.spaces[s].tabs[t].root, pane, Some(name.clone()))?;
            }
            ClearPaneName { tab, pane } => {
                let (s, t) = next.locate(tab)?;
                rename(&mut next.spaces[s].tabs[t].root, pane, None)?;
            }
            RenameTab { tab, name } => {
                let (s, t) = next.locate(tab)?;
                next.spaces[s].tabs[t].name = name.clone();
            }
            Zoom { tab, pane } => {
                let (s, t) = next.locate(tab)?;
                if pane.as_ref().is_some_and(|p| !next.spaces[s].tabs[t].root.node(p).is_some_and(Node::is_leaf)) {
                    return Err(Error::Invalid);
                }
                next.spaces[s].tabs[t].zoom = pane.clone();
            }
        }
        let generation = self.expected.iter().map(|e| e.generation).max().unwrap_or(0);
        let generation = generation.checked_add(1).ok_or(Error::Invalid)?;
        let affected = self.affected_tabs();
        for space in &mut next.spaces {
            for tab in &mut space.tabs {
                if affected.contains(tab.id.as_str()) {
                    // A moved pane's new tab never shows a generation lower than its old one.
                    tab.generation = generation;
                }
            }
        }
        next.assign_colors();
        next.validate()?;
        *doc = next;
        *unplaced = pool;
        Ok(Ok(()))
    }
}

fn rename(root: &mut Node, pane: &str, name: Option<String>) -> Result<(), Error> {
    if name.as_deref().is_some_and(|n| !name_ok(n)) {
        return Err(Error::Invalid);
    }
    let leaf = root.node_mut(pane).filter(|n| n.is_leaf()).ok_or(Error::Invalid)?;
    leaf.display_name = name;
    Ok(())
}
