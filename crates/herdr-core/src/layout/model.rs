//! The layout document: Spaces of tabs, each tab a split tree whose leaves
//! are terminals. A port of Nearshell's Swift layout model
//! (`TerminalCoreDocument`, `TerminalCoreLayoutEdit`, `TerminalSpacePresentation`
//! in the Nearshell app): the JSON shape and every edit rule are the same, so
//! a document the app wrote reads here unchanged.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const NAME_MAX: usize = 64;
pub const PANES_PER_TAB: usize = 16;
pub const DEPTH_MAX: usize = 8;
pub const NODES_MAX: usize = 256;
pub const SPACES_MAX: usize = 256;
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

#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Tab {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Bumped by every change to this tab: the compare-and-set token of edits.
    pub generation: u64,
    pub root: Node,
    /// A leaf shown alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Space {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub tabs: Vec<Tab>,
    /// Named after its first terminal's folder, not by the user.
    #[serde(default, rename = "automaticName", skip_serializing_if = "Option::is_none")]
    pub automatic_name: Option<bool>,
    #[serde(default, rename = "colorIndex", skip_serializing_if = "Option::is_none")]
    pub color_index: Option<usize>,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug, Default)]
pub struct Document {
    pub spaces: Vec<Space>,
}

/// A terminal that may be placed: running and in no tab. `effect` is the
/// presentation note the new leaf carries.
#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
pub struct Unplaced {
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

impl Document {
    /// The Space showing the terminal at `address` on `core_id`.
    pub fn space_of(&self, core_id: &str, address: &str) -> Option<&str> {
        self.spaces.iter().find(|s| s.tabs.iter().any(|t| t.root.shows(core_id, address))).map(|s| s.id.as_str())
    }

    pub fn identities(&self) -> Vec<&Identity> {
        self.spaces.iter().flat_map(|s| s.tabs.iter().flat_map(|t| t.root.identities())).collect()
    }

    pub fn tab(&self, id: &str) -> Option<&Tab> {
        self.spaces.iter().flat_map(|s| &s.tabs).find(|t| t.id == id)
    }

    pub(super) fn locate(&self, tab: &str) -> Result<(usize, usize), Error> {
        for (s, space) in self.spaces.iter().enumerate() {
            if let Some(t) = space.tabs.iter().position(|t| t.id == tab) {
                return Ok((s, t));
            }
        }
        Err(Error::Invalid)
    }

    /// The document's rules (as the Swift original checks them).
    pub fn validate(&self) -> Result<(), Error> {
        if self.spaces.len() > SPACES_MAX {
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
        for space in &self.spaces {
            if !id_ok(&space.id) || !ids.insert(space.id.as_str()) {
                return Err(Error::Invalid);
            }
            if !name_ok(&space.name) || space.color_index.is_some_and(|c| c >= COLORS) || space.tabs.is_empty() {
                return Err(Error::Invalid);
            }
            for tab in &space.tabs {
                if !id_ok(&tab.id) || !ids.insert(tab.id.as_str()) {
                    return Err(Error::Invalid);
                }
                let mut panes = 0;
                let mut leaves = HashSet::new();
                walk(&tab.root, 1, &mut nodes, &mut panes, &mut leaves, &mut ids, &mut terminals)?;
                if !name_ok(&tab.name)
                    || tab.generation == 0
                    || panes > PANES_PER_TAB
                    || tab.zoom.as_deref().is_some_and(|z| !leaves.contains(z))
                {
                    return Err(Error::Invalid);
                }
            }
        }
        Ok(())
    }

    /// Gives every Space but `~` a color, the least used first.
    pub fn assign_colors(&mut self) {
        for s in &mut self.spaces {
            if s.name == "~" {
                s.color_index = None;
            }
        }
        let mut counts = [0usize; COLORS];
        for s in &self.spaces {
            if let Some(c) = s.color_index.filter(|c| *c < COLORS) {
                counts[c] += 1;
            }
        }
        for s in &mut self.spaces {
            if s.name != "~" && s.color_index.is_none() {
                let c = (0..COLORS).min_by_key(|i| counts[*i]).unwrap();
                s.color_index = Some(c);
                counts[c] += 1;
            }
        }
    }

    /// Removes the panes showing `gone`: emptied tabs and Spaces go, other
    /// touched tabs get a new generation and lose a zoom on a removed pane.
    /// It reports the tabs that changed or went.
    pub fn close(&mut self, gone: &HashSet<&Identity>) -> Result<Vec<String>, Error> {
        let mut touched = vec![];
        for s in (0..self.spaces.len()).rev() {
            for t in (0..self.spaces[s].tabs.len()).rev() {
                let tab = &mut self.spaces[s].tabs[t];
                if !tab.root.identities().iter().any(|i| gone.contains(i)) {
                    continue;
                }
                touched.push(tab.id.clone());
                if tab.root.remove(gone) {
                    self.spaces[s].tabs.remove(t);
                } else {
                    tab.generation = tab.generation.checked_add(1).ok_or(Error::Invalid)?;
                    if let Some(z) = &tab.zoom
                        && !tab.root.node(z).is_some_and(Node::is_leaf)
                    {
                        tab.zoom = None;
                    }
                }
            }
            if self.spaces[s].tabs.is_empty() {
                self.spaces.remove(s);
            }
        }
        Ok(touched)
    }
}
