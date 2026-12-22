//! The layout document: a list of items, each a split tree whose leaves are
//! panes showing terminals. Nearshell's apps call an item a terminal; here
//! `terminal` already names a running program. The app has the same model in
//! Swift (`TerminalCoreItemLayout`, `TerminalCoreItemEdit`): the JSON shape
//! and every edit rule are the same, checked on shared cases.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const NAME_MAX: usize = 64;
pub const PANES_PER_ITEM: usize = 16;
pub const DEPTH_MAX: usize = 8;
pub const NODES_MAX: usize = 256;
pub const ITEMS_MAX: usize = 256;
pub const COLORS: usize = 6;

/// A terminal as the layout names it: the core that runs it (this core's
/// id, or a machine's) and that core's `tN` address, plus its creation time
/// so a reused address is never mistaken for the old terminal.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Eq, Hash, Debug, PartialOrd, Ord, Default)]
pub struct Identity {
    #[serde(rename = "coreID")]
    pub core_id: String,
    pub address: String,
    #[serde(rename = "createdMs")]
    pub created_ms: u64,
}

impl Identity {
    pub fn well_formed(&self) -> bool {
        let core = !self.core_id.is_empty()
            && self.core_id.len() <= 128
            && self.core_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let a = self.address.as_bytes();
        let addr = a.len() > 1
            && a.len() <= 16
            && a[0] == b't'
            && a[1] != b'0'
            && a[1..].iter().all(|b| b"0123456789bcdfghjkmnpqrstvwxyz".contains(b));
        core && addr
    }
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// How a pane came to be placed, for presentation only.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Adoption {
    Late,
    Unclassified,
}

/// A leaf (a terminal, no axis, children or weights) or a branch (an axis,
/// two or more children, one positive weight each; weights are relative).
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Node {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub axis: Option<Axis>,
    #[serde(default)]
    pub children: Vec<Node>,
    #[serde(default)]
    pub weights: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<Adoption>,
    /// Null inherits the terminal's own name; empty clears a user name.
    #[serde(default, rename = "displayName", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// One entry of the list: one or more panes.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Item {
    pub id: String,
    /// Empty until the core names it after its first terminal's folder.
    pub name: String,
    /// Named by the core, not by the user.
    #[serde(default, rename = "automaticName", skip_serializing_if = "std::ops::Not::not")]
    pub automatic_name: bool,
    #[serde(default, rename = "colorIndex", skip_serializing_if = "Option::is_none")]
    pub color_index: Option<usize>,
    /// Bumped by every change to its tree, zoom or the user's names: the
    /// compare-and-set token of edits.
    pub generation: u64,
    pub root: Node,
    /// A leaf shown alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<String>,
    /// The Space whose first tab this was (`convert`): an app finds by it
    /// what it remembered under that id.
    #[serde(default, rename = "wasSpace", skip_serializing_if = "Option::is_none")]
    pub was_space: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug, Default)]
pub struct Document {
    pub items: Vec<Item>,
}

/// A terminal that may be placed: running and in no item. `effect` is the
/// presentation note the new leaf carries.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Background {
    pub identity: Identity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<Adoption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The edit or document breaks a rule.
    Invalid,
    /// A bound (depth, nodes, panes, names) would be exceeded.
    Capacity,
}

/// Checks that `id` is a UUID and writes it upper case, as the app writes
/// them: the app decodes ids as UUIDs, so any other text would make the
/// whole document unreadable there.
pub fn fix_id(id: &mut str) -> Result<(), Error> {
    if !id_ok(&id.to_ascii_uppercase()) {
        return Err(Error::Invalid);
    }
    id.make_ascii_uppercase();
    Ok(())
}

fn id_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'A'..=b'F').contains(c),
        })
}

/// Names are counted as the app counts them: in user-perceived characters.
pub fn name_ok(s: &str) -> bool {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).nth(NAME_MAX).is_none()
}

impl Node {
    pub fn leaf(id: String, terminal: Identity) -> Node {
        Node {
            id,
            terminal: Some(terminal),
            axis: None,
            children: vec![],
            weights: vec![],
            adoption: None,
            display_name: None,
        }
    }

    fn branch(id: String, axis: Axis, children: Vec<Node>, weights: Vec<f64>) -> Node {
        Node { id, terminal: None, axis: Some(axis), children, weights, adoption: None, display_name: None }
    }

    pub fn is_leaf(&self) -> bool {
        self.terminal.is_some()
    }

    /// Whether a pane under this one shows the terminal at `address` on `core_id`.
    pub fn shows(&self, core_id: &str, address: &str) -> bool {
        match &self.terminal {
            Some(t) => t.core_id == core_id && t.address == address,
            None => self.children.iter().any(|c| c.shows(core_id, address)),
        }
    }

    pub fn identities(&self) -> Vec<&Identity> {
        match &self.terminal {
            Some(t) => vec![t],
            None => self.children.iter().flat_map(|c| c.identities()).collect(),
        }
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.node(id))
    }

    pub(super) fn node_mut(&mut self, id: &str) -> Option<&mut Node> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter_mut().find_map(|c| c.node_mut(id))
    }

    /// Puts `node` beside leaf `pane`: inside a parent on the same axis it
    /// takes half of the pane's weight, otherwise the pane is wrapped in a
    /// new branch `[pane, node]` weighted `[1, 1]`.
    pub(super) fn split(
        &mut self,
        pane: &str,
        node: Node,
        axis: Axis,
        branch: &str,
        before: bool,
    ) -> Result<(), Error> {
        if self.id == pane {
            if !self.is_leaf() {
                return Err(Error::Invalid);
            }
            let old = std::mem::replace(self, Node::branch(String::new(), axis, vec![], vec![]));
            *self = Node::branch(
                branch.to_string(),
                axis,
                if before { vec![node, old] } else { vec![old, node] },
                vec![1.0, 1.0],
            );
            return Ok(());
        }
        if self.axis == Some(axis)
            && let Some(i) = self.children.iter().position(|c| c.id == pane && c.is_leaf())
        {
            let share = self.weights[i] / 2.0;
            self.weights[i] = share;
            let at = i + usize::from(!before);
            self.children.insert(at, node);
            self.weights.insert(at, share);
            return Ok(());
        }
        let i = self.children.iter().position(|c| c.node(pane).is_some()).ok_or(Error::Invalid)?;
        self.children[i].split(pane, node, axis, branch, before)
    }

    /// Removes the leaves showing `gone`; the removed weight goes to the
    /// previous sibling, and a branch left with one child becomes that
    /// child. True when nothing is left of this node.
    pub fn remove(&mut self, gone: &HashSet<&Identity>) -> bool {
        if let Some(t) = &self.terminal {
            return gone.contains(t);
        }
        for i in (0..self.children.len()).rev() {
            if self.children[i].remove(gone) {
                self.children.remove(i);
                let mut share = self.weights.remove(i);
                if !self.weights.is_empty() {
                    let neighbor = i.saturating_sub(1);
                    if !(self.weights[neighbor] + share).is_finite() {
                        let scale = share.max(self.weights.iter().cloned().fold(f64::MIN, f64::max));
                        for w in &mut self.weights {
                            *w = (*w / scale).max(f64::MIN_POSITIVE);
                        }
                        share /= scale;
                    }
                    self.weights[neighbor] += share;
                }
            }
        }
        if self.children.len() == 1 {
            let survivor = self.children.remove(0);
            *self = survivor;
        }
        self.terminal.is_none() && self.children.is_empty()
    }

    /// Exchanges the subtrees `a` and `b` in one walk.
    pub(super) fn swap(&mut self, a: &Node, b: &Node) {
        if self.id == a.id {
            *self = b.clone();
            return;
        }
        if self.id == b.id {
            *self = a.clone();
            return;
        }
        for c in &mut self.children {
            c.swap(a, b);
        }
    }
}

impl Item {
    /// Drops a zoom on a pane that is no longer here.
    pub(super) fn fix_zoom(&mut self) {
        if self.zoom.as_ref().is_some_and(|z| !self.root.node(z).is_some_and(Node::is_leaf)) {
            self.zoom = None;
        }
    }
}

impl Document {
    /// The item showing the terminal at `address` on `core_id`.
    pub fn item_of(&self, core_id: &str, address: &str) -> Option<&str> {
        self.items.iter().find(|i| i.root.shows(core_id, address)).map(|i| i.id.as_str())
    }

    pub fn identities(&self) -> Vec<&Identity> {
        self.items.iter().flat_map(|i| i.root.identities()).collect()
    }

    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    /// The item pane (or branch) `id` is in.
    pub fn item_with(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.root.node(id).is_some())
    }

    pub(super) fn locate(&self, id: &str) -> Result<usize, Error> {
        self.items.iter().position(|i| i.id == id).ok_or(Error::Invalid)
    }

    pub(super) fn nodes(&self) -> usize {
        fn count(n: &Node) -> usize {
            1 + n.children.iter().map(count).sum::<usize>()
        }
        self.items.iter().map(|i| count(&i.root)).sum()
    }

    /// The document's rules (as the Swift original checks them).
    pub fn validate(&self) -> Result<(), Error> {
        if self.items.len() > ITEMS_MAX {
            return Err(Error::Capacity);
        }
        let mut ids: HashSet<&str> = HashSet::new();
        let mut terminals = HashSet::new();
        let mut nodes = 0usize;
        fn walk<'a>(
            n: &'a Node,
            depth: usize,
            nodes: &mut usize,
            panes: &mut usize,
            leaves: &mut HashSet<&'a str>,
            ids: &mut HashSet<&'a str>,
            terminals: &mut HashSet<&'a Identity>,
        ) -> Result<(), Error> {
            *nodes += 1;
            if !id_ok(&n.id) || !ids.insert(&n.id) {
                return Err(Error::Invalid);
            }
            if depth > DEPTH_MAX || *nodes > NODES_MAX {
                return Err(Error::Capacity);
            }
            match &n.terminal {
                Some(t) => {
                    if !n.display_name.as_deref().is_none_or(name_ok) {
                        return Err(Error::Invalid);
                    }
                    if n.axis.is_some() || !n.children.is_empty() || !n.weights.is_empty() {
                        return Err(Error::Invalid);
                    }
                    if !t.well_formed() || !terminals.insert(t) {
                        return Err(Error::Invalid);
                    }
                    *panes += 1;
                    leaves.insert(&n.id);
                }
                None => {
                    if n.axis.is_none()
                        || n.children.len() < 2
                        || n.weights.len() != n.children.len()
                        || !n.weights.iter().all(|w| w.is_finite() && *w > 0.0)
                    {
                        return Err(Error::Invalid);
                    }
                    for c in &n.children {
                        walk(c, depth + 1, nodes, panes, leaves, ids, terminals)?;
                    }
                }
            }
            Ok(())
        }
        for item in &self.items {
            for id in std::iter::once(&item.id).chain(&item.was_space) {
                if !id_ok(id) || !ids.insert(id.as_str()) {
                    return Err(Error::Invalid);
                }
            }
            if !name_ok(&item.name)
                || (item.name.is_empty() && !item.automatic_name)
                || item.color_index.is_some_and(|c| c >= COLORS)
                || item.generation == 0
            {
                return Err(Error::Invalid);
            }
            let mut panes = 0;
            let mut leaves = HashSet::new();
            walk(&item.root, 1, &mut nodes, &mut panes, &mut leaves, &mut ids, &mut terminals)?;
            if panes > PANES_PER_ITEM || item.zoom.as_deref().is_some_and(|z| !leaves.contains(z)) {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    /// Gives every item but `~` a color, the least used first.
    pub fn assign_colors(&mut self) {
        for item in &mut self.items {
            if item.name == "~" {
                item.color_index = None;
            }
        }
        let mut counts = [0usize; COLORS];
        for item in &self.items {
            if let Some(c) = item.color_index.filter(|c| *c < COLORS) {
                counts[c] += 1;
            }
        }
        for item in &mut self.items {
            if item.name != "~" && item.color_index.is_none() {
                let c = (0..COLORS).min_by_key(|i| counts[*i]).unwrap();
                item.color_index = Some(c);
                counts[c] += 1;
            }
        }
    }

    /// Removes the panes showing `gone`: emptied items go, other touched
    /// items get a new generation and lose a zoom on a removed pane.
    pub fn close(&mut self, gone: &HashSet<&Identity>) -> Result<(), Error> {
        for i in (0..self.items.len()).rev() {
            let item = &mut self.items[i];
            if !item.root.identities().iter().any(|t| gone.contains(t)) {
                continue;
            }
            if item.root.remove(gone) {
                self.items.remove(i);
            } else {
                item.generation = item.generation.checked_add(1).ok_or(Error::Invalid)?;
                item.fix_zoom();
            }
        }
        Ok(())
    }
}
