//! Keeping the layout in step with the terminals (as the app's directory
//! reconciliation does): ended terminals leave their panes, helpers join
//! the item of the terminal that started them, and automatically named
//! items follow their first terminal's folder.
use super::model::*;
use std::collections::{HashMap, HashSet};

/// A terminal as reconciliation sees it.
#[derive(Clone)]
pub struct Seen {
    pub identity: Identity,
    pub live: bool,
    /// The address on the same core of the terminal that started it.
    pub parent: Option<String>,
    /// Where it works now (absolute), if known.
    pub cwd: Option<String>,
    /// The pane it was started for (`layout.create`), as its label says:
    /// placed by that call, never as a helper.
    pub pane: Option<String>,
    /// Started by the app or for a pane: its helpers here may join it.
    pub app: bool,
}

/// Every terminal known here.
pub struct World<'a> {
    /// This core's id.
    pub here: &'a str,
    /// This core's home folder.
    pub home: &'a str,
    pub terminals: Vec<Seen>,
}

impl World<'_> {
    /// Whether a pane may keep showing `identity`: a live terminal of this core.
    fn keeps(&self, identity: &Identity, by_id: &HashMap<&Identity, &Seen>) -> bool {
        identity.core_id == self.here && by_id.get(identity).is_some_and(|s| s.live)
    }
}

/// Takes out the panes and closes of terminals on another core (a layout
/// shows this core's terminals only); how many panes went.
pub fn only_here(doc: &mut Document, closing: &mut Vec<Identity>, here: &str) -> usize {
    let before = doc.identities().len();
    prune(doc, |i| i.core_id == here);
    closing.retain(|i| i.core_id == here);
    before - doc.identities().len()
}

/// Brings `doc` in step with `world`; `new_id` makes pane and branch ids.
/// Whether it changed.
pub fn reconcile(doc: &mut Document, closing: &[Identity], world: &World, new_id: &mut dyn FnMut() -> String) -> bool {
    let before = doc.clone();
    let by_id: HashMap<&Identity, &Seen> = world.terminals.iter().map(|s| (&s.identity, s)).collect();
    prune(doc, |i| world.keeps(i, &by_id));
    join_helpers(doc, closing, world, new_id);
    name_items(doc, world, &by_id);
    doc.assign_colors();
    *doc != before
}

/// Only takes out ended terminals: what is always possible, also where a
/// helper or a name no longer fits. Whether it changed `doc`.
pub fn take_out_ended(doc: &mut Document, world: &World) -> bool {
    let before = doc.clone();
    let by_id: HashMap<&Identity, &Seen> = world.terminals.iter().map(|s| (&s.identity, s)).collect();
    prune(doc, |i| world.keeps(i, &by_id));
    *doc != before
}

/// Removes panes whose terminal is gone. The others keep their weights;
/// a branch left with one child becomes it, emptied items go.
pub(super) fn prune(doc: &mut Document, keeps: impl Fn(&Identity) -> bool) {
    fn node(n: &Node, keeps: &dyn Fn(&Identity) -> bool) -> Option<Node> {
        if let Some(t) = &n.terminal {
            return keeps(t).then(|| n.clone());
        }
        let kept: Vec<(Node, f64)> =
            n.children.iter().zip(&n.weights).filter_map(|(c, w)| node(c, keeps).map(|c| (c, *w))).collect();
        match kept.len() {
            0 => None,
            1 => kept.into_iter().next().map(|(c, _)| c),
            _ => {
                let mut next = n.clone();
                (next.children, next.weights) = kept.into_iter().unzip();
                Some(next)
            }
        }
    }
    doc.items.retain_mut(|item| match node(&item.root, &keeps) {
        None => false,
        Some(root) => {
            if root != item.root {
                item.root = root;
                item.generation = item.generation.saturating_add(1);
                item.fix_zoom();
            }
            true
        }
    });
}

/// Live terminals in the background whose ancestor (on their core) shows in
/// an item join it: as one more equal pane of a horizontal row, or beside
/// its tree, never past an item's pane or depth bounds or the list's nodes.
fn join_helpers(doc: &mut Document, closing: &[Identity], world: &World, new_id: &mut dyn FnMut() -> String) {
    let by_address = by_address(&world.terminals);
    let mut order: Vec<&Seen> = world.terminals.iter().filter(|s| s.live).collect();
    order.sort_by_key(|s| s.identity.address.clone());
    // None is met twice: what joins below need not be added.
    let placed: HashSet<Identity> = doc.identities().into_iter().cloned().collect();
    for seen in order {
        if placed.contains(&seen.identity) || closing.contains(&seen.identity) {
            continue;
        }
        join(doc, &by_address, seen, new_id);
    }
}

pub(super) fn by_address(terminals: &[Seen]) -> HashMap<&str, &Seen> {
    terminals.iter().map(|s| (s.identity.address.as_str(), s)).collect()
}

/// Adds `seen` (in the background) to the item of the terminal that started
/// it, if there is one and it has room. Whether it did.
pub(super) fn join(
    doc: &mut Document,
    by_address: &HashMap<&str, &Seen>,
    seen: &Seen,
    new_id: &mut dyn FnMut() -> String,
) -> bool {
    if seen.pane.is_some() {
        return false;
    }
    let mut visited = HashSet::new();
    let mut ancestor = seen.parent.as_deref();
    let mut home = None;
    // A helper joins only below something the app started (any
    // terminal may be placed by hand).
    let mut rooted = seen.app;
    while let Some(address) = ancestor {
        if !visited.insert(address) {
            break;
        }
        let Some(parent) = by_address.get(address) else { break };
        rooted |= parent.app;
        if home.is_none() {
            home = doc.items.iter().position(|i| i.root.identities().contains(&&parent.identity));
        }
        if home.is_some() && rooted {
            break;
        }
        ancestor = parent.parent.as_deref();
    }
    let Some(i) = home.filter(|_| rooted) else { return false };
    let nodes = doc.nodes();
    let item = &mut doc.items[i];
    let row = item.root.axis == Some(Axis::Horizontal);
    if nodes + if row { 1 } else { 2 } > NODES_MAX
        || item.root.identities().len() >= PANES_PER_ITEM
        || !(row || depth(&item.root) < DEPTH_MAX)
    {
        return false;
    }
    let leaf = Node::leaf(new_id(), seen.identity.clone());
    if row {
        let share = item.root.weights.iter().sum::<f64>() / item.root.weights.len() as f64;
        item.root.children.push(leaf);
        item.root.weights.push(share);
    } else {
        let old = std::mem::replace(&mut item.root, leaf.clone());
        item.root = Node {
            id: new_id(),
            terminal: None,
            axis: Some(Axis::Horizontal),
            children: vec![old, leaf],
            weights: vec![1.0, 1.0],
            adoption: None,
            display_name: None,
        };
    }
    item.generation = item.generation.saturating_add(1);
    true
}

fn depth(n: &Node) -> usize {
    1 + n.children.iter().map(depth).max().unwrap_or(0)
}

/// Items named automatically take the folder of their first terminal.
fn name_items(doc: &mut Document, world: &World, by_id: &HashMap<&Identity, &Seen>) {
    for item in doc.items.iter_mut().filter(|i| i.automatic_name) {
        let first = item.root.identities().first().copied().and_then(|t| by_id.get(t));
        if let Some(path) = first.and_then(|s| s.cwd.as_deref()) {
            item.name = folder_name(path, world.home);
        }
    }
}

fn first_64(s: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).take(NAME_MAX).collect()
}

/// A folder's name for an item: `~` for home, else its last part.
pub fn folder_name(path: &str, home: &str) -> String {
    let trim = |s: &str| s.trim_matches(['/', '\\']).to_string();
    let clean = trim(path);
    if path.is_empty() || crate::platform::same_folder(&clean, &trim(home)) {
        return "~".into();
    }
    if clean.is_empty() {
        return path.chars().take(1).collect();
    }
    clean.split(['/', '\\']).next_back().map(first_64).unwrap_or_else(|| "~".into())
}
