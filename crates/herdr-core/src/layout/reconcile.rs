//! Keeping the layout in step with the terminals (as the app's directory
//! reconciliation does): ended terminals leave their panes, helpers join
//! the tab of the terminal that started them, and automatically named
//! Spaces follow their first terminal's folder.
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
    /// Started for a pane (`layout.create`): placed by that call, never as a helper.
    pub pane: bool,
    /// Started by the app or for a pane: its helpers here may join it.
    pub app: bool,
}

/// Every terminal known here, and what is known of the machines.
pub struct World<'a> {
    /// This core's id.
    pub here: &'a str,
    /// This core's home folder.
    pub home: &'a str,
    pub terminals: Vec<Seen>,
    /// Machines (ids) this core has added.
    pub machines: HashSet<&'a str>,
    /// Machines whose terminals are all known here now.
    pub settled: HashSet<&'a str>,
    /// Terminals just started on a machine that may not be known here yet.
    pub fresh: HashSet<&'a Identity>,
}

impl World<'_> {
    /// Whether a pane may keep showing `identity`. A machine's terminal
    /// leaves only once that machine's terminals are all known and it is
    /// not among them (or ended), or when the machine was forgotten.
    fn keeps(&self, identity: &Identity, by_id: &HashMap<&Identity, &Seen>) -> bool {
        let live = by_id.get(identity).is_some_and(|s| s.live);
        if identity.core_id == self.here {
            return live;
        }
        if !self.machines.contains(identity.core_id.as_str()) {
            return false;
        }
        live || self.fresh.contains(identity) || !self.settled.contains(identity.core_id.as_str())
    }
}

/// Brings `doc` in step with `world`; `new_id` makes pane and branch ids.
/// Whether it changed.
pub fn reconcile(doc: &mut Document, closing: &[Identity], world: &World, new_id: &mut dyn FnMut() -> String) -> bool {
    let before = doc.clone();
    let by_id: HashMap<&Identity, &Seen> = world.terminals.iter().map(|s| (&s.identity, s)).collect();
    prune(doc, |i| world.keeps(i, &by_id));
    join_helpers(doc, closing, world, new_id);
    name_spaces(doc, world, &by_id);
    doc.assign_colors();
    *doc != before
}

/// Removes panes whose terminal is gone. The others keep their weights;
/// a branch left with one child becomes it, emptied tabs and Spaces go.
fn prune(doc: &mut Document, keeps: impl Fn(&Identity) -> bool) {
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
    for space in &mut doc.spaces {
        space.tabs.retain_mut(|tab| match node(&tab.root, &keeps) {
            None => false,
            Some(root) => {
                if root != tab.root {
                    tab.root = root;
                    tab.generation = tab.generation.saturating_add(1);
                    if tab.zoom.as_ref().is_some_and(|z| !tab.root.node(z).is_some_and(Node::is_leaf)) {
                        tab.zoom = None;
                    }
                }
                true
            }
        });
    }
    doc.spaces.retain(|s| !s.tabs.is_empty());
}

/// Unplaced live terminals whose ancestor (on their core) shows in a tab
/// join that tab: as one more equal pane of a horizontal row, or beside
/// the tab's tree, never past the tab's pane or depth bounds.
fn join_helpers(doc: &mut Document, closing: &[Identity], world: &World, new_id: &mut dyn FnMut() -> String) {
    let key =
        |i: &Identity| if i.core_id == world.here { i.address.clone() } else { format!("{}/{}", i.core_id, i.address) };
    let by_address: HashMap<(&str, &str), &Seen> =
        world.terminals.iter().map(|s| ((s.identity.core_id.as_str(), s.identity.address.as_str()), s)).collect();
    let mut order: Vec<&Seen> = world.terminals.iter().filter(|s| s.live).collect();
    // This core's terminals first, then each machine's, by address.
    order.sort_by_key(|s| (s.identity.core_id != world.here, key(&s.identity)));
    for seen in order {
        let placed: HashSet<Identity> = doc.identities().into_iter().cloned().collect();
        if seen.pane || placed.contains(&seen.identity) || closing.contains(&seen.identity) {
            continue;
        }
        let mut visited = HashSet::new();
        let mut ancestor = seen.parent.as_deref();
        let mut home = None;
        // Here a helper joins only below something the app started (any
        // terminal may be placed by hand); on a machine, below a placed one.
        let mut rooted = seen.identity.core_id != world.here || seen.app;
        while let Some(address) = ancestor {
            if !visited.insert(address) {
                break;
            }
            let Some(parent) = by_address.get(&(seen.identity.core_id.as_str(), address)) else { break };
            rooted |= parent.app;
            if home.is_none() {
                home = doc.spaces.iter().enumerate().find_map(|(s, space)| {
                    let t = space.tabs.iter().position(|t| t.root.identities().contains(&&parent.identity))?;
                    Some((s, t))
                });
            }
            if home.is_some() && rooted {
                break;
            }
            ancestor = parent.parent.as_deref();
        }
        let Some((s, t)) = home.filter(|_| rooted) else { continue };
        let tab = &mut doc.spaces[s].tabs[t];
        let row = tab.root.axis == Some(Axis::Horizontal);
        if tab.root.identities().len() >= PANES_PER_TAB || !(row || depth(&tab.root) < DEPTH_MAX) {
            continue;
        }
        let leaf = Node::leaf(new_id(), seen.identity.clone());
        if row {
            let share = tab.root.weights.iter().sum::<f64>() / tab.root.weights.len() as f64;
            tab.root.children.push(leaf);
            tab.root.weights.push(share);
        } else {
            let old = std::mem::replace(&mut tab.root, leaf.clone());
            tab.root = Node {
                id: new_id(),
                terminal: None,
                axis: Some(Axis::Horizontal),
                children: vec![old, leaf],
                weights: vec![1.0, 1.0],
                adoption: None,
                display_name: None,
            };
        }
        tab.generation = tab.generation.saturating_add(1);
    }
}

fn depth(n: &Node) -> usize {
    1 + n.children.iter().map(depth).max().unwrap_or(0)
}

/// Spaces named automatically take the folder of their first terminal.
fn name_spaces(doc: &mut Document, world: &World, by_id: &HashMap<&Identity, &Seen>) {
    for space in &mut doc.spaces {
        if space.automatic_name != Some(true) && !space.name.is_empty() {
            continue;
        }
        let Some(first) = space.tabs.first().and_then(|t| t.root.identities().first().copied().cloned()) else {
            continue;
        };
        let Some(path) = by_id.get(&first).and_then(|s| s.cwd.as_deref()) else { continue };
        // The home folder is this core's: a path on a machine is never compared with it.
        let name = if first.core_id == world.here { folder_name(path, world.home) } else { machine_folder_name(path) };
        if space.name != name || space.automatic_name != Some(true) {
            space.name = name;
            space.automatic_name = Some(true);
        }
    }
}

fn first_64(s: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).take(NAME_MAX).collect()
}

/// A folder's name for a Space: `~` for home, else its last part.
pub fn folder_name(path: &str, home: &str) -> String {
    let trim = |s: &str| s.trim_matches(['/', '\\']).to_string();
    let clean = trim(path);
    if path.is_empty() || clean == trim(home) {
        return "~".into();
    }
    if clean.is_empty() {
        return path.chars().take(1).collect();
    }
    clean.split(['/', '\\']).next_back().map(first_64).unwrap_or_else(|| "~".into())
}

/// A folder on a machine whose home is not known here: its last part, `/`
/// for the root.
pub fn machine_folder_name(path: &str) -> String {
    first_64(path.split('/').rfind(|p| !p.is_empty()).unwrap_or("/"))
}
