//! `nhc space|tab|pane|takeover …`: Nearshell's layout from the command line.
//! Spaces, tabs and panes are named by their name, an id prefix, or (panes)
//! the address of the terminal they show.

use super::*;
use crate::api::layout::new_uuid;

#[derive(Subcommand)]
pub(super) enum SpaceCmd {
    /// The Spaces with their tabs and panes, and which device has which.
    Ls,
    /// A new Space: one tab, one pane running the program (default: the shell).
    New {
        /// Its name (default: named after its first terminal's folder).
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        run: NewPane,
    },
    /// Rename a Space.
    Rename {
        /// The Space: its name or the start of its id.
        space: String,
        name: String,
    },
    /// Close a Space: its terminals end.
    Rm {
        /// The Space: its name or the start of its id.
        space: String,
    },
    /// Move a Space before another (default: to the end).
    Mv {
        /// The Space: its name or the start of its id.
        space: String,
        /// The Space it goes before.
        #[arg(long)]
        before: Option<String>,
    },
    /// Take a Space over on another machine (with -m): from then on this
    /// device types into it, not whoever had it.
    Take {
        /// The Space: its name or the start of its id.
        space: String,
    },
}

#[derive(Subcommand)]
pub(super) enum TabCmd {
    /// The tabs of every Space, or of one.
    Ls {
        /// The Space: its name or the start of its id.
        space: Option<String>,
    },
    /// A new tab in a Space, one pane running the program (default: the shell).
    New {
        /// The Space: its name or the start of its id.
        space: String,
        /// Its name.
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        run: NewPane,
    },
    /// Rename a tab.
    Rename {
        /// The tab: its name or the start of its id.
        tab: String,
        name: String,
    },
    /// Close a tab: its terminals end.
    Rm {
        /// The tab: its name or the start of its id.
        tab: String,
    },
}

#[derive(Subcommand)]
pub(super) enum PaneCmd {
    /// Split a pane: a new one beside it (below with --down) running the program.
    Split {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// Below it rather than beside it.
        #[arg(long)]
        down: bool,
        /// Show the new pane alone in its tab.
        #[arg(long)]
        zoom: bool,
        #[command(flatten)]
        run: NewPane,
    },
    /// Close a pane: its terminal ends.
    Rm {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
    },
    /// Swap two panes of a tab.
    Swap {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// The other pane.
        other: String,
    },
    /// Show a pane alone in its tab (--off: show the whole tab again).
    Zoom {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// Show the whole tab again.
        #[arg(long)]
        off: bool,
    },
    /// Name a pane (no name: clear it).
    Rename {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        name: Option<String>,
    },
    /// Move a pane beside another (below with --down), in any tab.
    Mv {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// The pane it goes beside.
        #[arg(long)]
        beside: String,
        /// Below it rather than beside it.
        #[arg(long)]
        down: bool,
        /// Before it rather than after.
        #[arg(long)]
        before: bool,
    },
}

/// The program a new pane runs.
#[derive(clap::Args)]
pub(super) struct NewPane {
    /// Run it on another machine (see `machine ls`).
    #[arg(long, value_name = "MACHINE")]
    pub(super) on: Option<String>,
    /// Working directory (default: where this runs; with --on, that machine's home).
    #[arg(long)]
    cwd: Option<String>,
    /// Program and arguments (default: the shell).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    argv: Vec<String>,
}

impl NewPane {
    fn params(self) -> Value {
        let cwd = if self.on.is_none() && on_this_machine() { from_here(self.cwd) } else { self.cwd };
        let mut run = json!({"cwd": cwd, "on": self.on});
        match shell_line(&self.argv) {
            Some(line) => run["line"] = line.into(),
            None => run["argv"] = self.argv.into(),
        }
        run
    }
}

type Call<'a> = &'a dyn Fn(&str, Value) -> Result<Value, RpcError>;

#[cfg(unix)]
use super::route::Slot;

/// Where these name a machine (`--on`).
#[cfg(unix)]
pub(super) fn space_slots(action: &mut SpaceCmd) -> Vec<Slot<'_>> {
    match action {
        SpaceCmd::New { run, .. } => vec![Slot::On(&mut run.on)],
        _ => Vec::new(),
    }
}

#[cfg(unix)]
pub(super) fn tab_slots(action: &mut TabCmd) -> Vec<Slot<'_>> {
    match action {
        TabCmd::New { run, .. } => vec![Slot::On(&mut run.on)],
        _ => Vec::new(),
    }
}

/// Panes given by address (`box/t7`) and `--on`.
#[cfg(unix)]
pub(super) fn pane_slots(action: &mut PaneCmd) -> Vec<Slot<'_>> {
    match action {
        PaneCmd::Split { pane, run, .. } => vec![Slot::Pane(pane), Slot::On(&mut run.on)],
        PaneCmd::Rm { pane } | PaneCmd::Zoom { pane, .. } | PaneCmd::Rename { pane, .. } => vec![Slot::Pane(pane)],
        PaneCmd::Swap { pane, other } => vec![Slot::Pane(pane), Slot::Pane(other)],
        PaneCmd::Mv { pane, beside, .. } => vec![Slot::Pane(pane), Slot::Pane(beside)],
    }
}

pub(super) fn space(action: SpaceCmd, call: Call) -> Result<Out, RpcError> {
    match action {
        SpaceCmd::Ls => {
            let l = call("layout.get", json!({}))?;
            let human = describe(&l, &Names::read(call)?, None);
            Ok(Out { json: l, human })
        }
        SpaceCmd::New { name, run } => {
            let (space, tab, pane) = (new_uuid(), new_uuid(), new_uuid());
            let edit = json!({"operation": {"newSpace": {"space": space, "name": name.unwrap_or_default(),
                "tab": tab, "tabName": "", "pane": pane}}});
            created(call, edit, run, &pane)
        }
        SpaceCmd::Rename { space, name } => apply(call, |l| {
            let s = find_space(l, &space)?;
            let tabs: Vec<&Value> = s["tabs"].as_array().into_iter().flatten().collect();
            let ids: Vec<&Value> = tabs.iter().map(|t| &t["id"]).collect();
            Ok(json!({"operation": {"renameSpace": {"space": s["id"], "name": name, "tabs": ids}},
                "expected": expected(&tabs)}))
        }),
        SpaceCmd::Rm { space } => {
            let l = call("layout.get", json!({}))?;
            let s = find_space(&l, &space)?;
            done(call("layout.close", json!({"spaces": [s["id"]]}))?, "closed")
        }
        SpaceCmd::Take { space } => {
            if on_this_machine() {
                return Err(RpcError::new(
                    "only_devices",
                    "only a device takes a Space over; here every Space is yours unless a device took it",
                    format!(
                        "take one on another machine: {CLI_NAME} -m <machine> space take <space>; back here from a device: {CLI_NAME} takeover <space>"
                    ),
                ));
            }
            let l = call("layout.get", json!({}))?;
            let s = find_space(&l, &space)?;
            done(call("layout.takeover", json!({"space": s["id"]}))?, "taken over: you type into it now")
        }
        SpaceCmd::Mv { space, before } => apply(call, |l| {
            let s = find_space(l, &space)?;
            let before = before.as_deref().map(|b| find_space(l, b).map(|b| b["id"].clone())).transpose()?;
            let order: Vec<&Value> = spaces(l).map(|s| &s["id"]).collect();
            let tab = s["tabs"].get(0).ok_or_else(|| RpcError::internal("a Space without tabs"))?;
            Ok(json!({"operation": {"reorderSpace": {"space": s["id"], "before": before, "order": order,
                "writerTab": tab["id"]}}, "expected": expected(&[tab])}))
        }),
    }
}

pub(super) fn tab(action: TabCmd, call: Call) -> Result<Out, RpcError> {
    match action {
        TabCmd::Ls { space } => {
            let l = call("layout.get", json!({}))?;
            let only = space.as_deref().map(|s| find_space(&l, s)).transpose()?;
            let human = describe(&l, &Names::read(call)?, only.map(|s| &s["id"]));
            Ok(Out { json: l.clone(), human })
        }
        TabCmd::New { space, name, run } => {
            let l = call("layout.get", json!({}))?;
            let s = find_space(&l, &space)?;
            let (tab, pane) = (new_uuid(), new_uuid());
            let edit = json!({"operation": {"newTab": {"space": s["id"], "tab": tab,
                "name": name.unwrap_or_default(), "pane": pane}}});
            created(call, edit, run, &pane)
        }
        TabCmd::Rename { tab, name } => apply(call, |l| {
            let (_, t) = find_tab(l, &tab)?;
            Ok(json!({"operation": {"renameTab": {"tab": t["id"], "name": name}}, "expected": expected(&[t])}))
        }),
        TabCmd::Rm { tab } => {
            let l = call("layout.get", json!({}))?;
            let (_, t) = find_tab(&l, &tab)?;
            done(call("layout.close", json!({"tabs": [t["id"]]}))?, "closed")
        }
    }
}

pub(super) fn pane(action: PaneCmd, call: Call) -> Result<Out, RpcError> {
    let names = || Names::read(call);
    match action {
        PaneCmd::Split { pane, down, zoom, run } => {
            let l = call("layout.get", json!({}))?;
            let (t, p) = find_pane(&l, &names()?, &pane)?;
            let new_pane = new_uuid();
            let edit = json!({"operation": {"split": {"tab": t["id"], "pane": p["id"], "newPane": new_pane,
                "axis": axis(down), "branch": new_uuid()}}, "expected": expected(&[t]), "zoomNewPane": zoom});
            created(call, edit, run, &new_pane)
        }
        PaneCmd::Rm { pane } => {
            let l = call("layout.get", json!({}))?;
            let (_, p) = find_pane(&l, &names()?, &pane)?;
            done(call("layout.close", json!({"panes": [p["id"]]}))?, "closed")
        }
        PaneCmd::Swap { pane, other } => {
            let names = names()?;
            apply(call, |l| {
                let (t, first) = find_pane(l, &names, &pane)?;
                let (t2, second) = find_pane(l, &names, &other)?;
                if t["id"] != t2["id"] {
                    return Err(RpcError::invalid_params("swap takes two panes of one tab; move one with `pane mv`"));
                }
                Ok(json!({"operation": {"swap": {"tab": t["id"], "first": first["id"], "second": second["id"]}},
                    "expected": expected(&[t])}))
            })
        }
        PaneCmd::Zoom { pane, off } => {
            let names = names()?;
            apply(call, |l| {
                let (t, p) = find_pane(l, &names, &pane)?;
                let pane = if off { Value::Null } else { p["id"].clone() };
                Ok(json!({"operation": {"zoom": {"tab": t["id"], "pane": pane}}, "expected": expected(&[t])}))
            })
        }
        PaneCmd::Rename { pane, name } => {
            let names = names()?;
            apply(call, |l| {
                let (t, p) = find_pane(l, &names, &pane)?;
                let operation = match &name {
                    Some(name) => json!({"renamePane": {"tab": t["id"], "pane": p["id"], "name": name}}),
                    None => json!({"clearPaneName": {"tab": t["id"], "pane": p["id"]}}),
                };
                Ok(json!({"operation": operation, "expected": expected(&[t])}))
            })
        }
        PaneCmd::Mv { pane, beside, down, before } => {
            let names = names()?;
            apply(call, |l| {
                let (source, p) = find_pane(l, &names, &pane)?;
                let (destination, b) = find_pane(l, &names, &beside)?;
                let tabs: Vec<&Value> =
                    if source["id"] == destination["id"] { vec![source] } else { vec![source, destination] };
                Ok(json!({"operation": {"move": {"source": source["id"], "destination": destination["id"],
                    "pane": p["id"], "beside": b["id"], "axis": axis(down), "branch": new_uuid()}},
                    "expected": expected(&tabs), "moveBefore": before}))
            })
        }
    }
}

/// `takeover <space>`: from now on only this machine's user types into it.
pub(super) fn takeover(space: String, call: Call) -> Result<Out, RpcError> {
    let l = call("layout.get", json!({}))?;
    let s = find_space(&l, &space)?;
    done(call("layout.takeover", json!({"space": s["id"]}))?, "taken over")
}

fn axis(down: bool) -> &'static str {
    if down { "vertical" } else { "horizontal" }
}

/// What each tab an edit changes looks like now.
fn expected(tabs: &[&Value]) -> Vec<Value> {
    tabs.iter().map(|t| json!({"id": t["id"], "generation": t["generation"]})).collect()
}

/// Applies the edit `make` builds from the layout now, reading it again if
/// someone changed it meanwhile.
fn apply(call: Call, make: impl Fn(&Value) -> Result<Value, RpcError>) -> Result<Out, RpcError> {
    let mut tries = 0;
    loop {
        let l = call("layout.get", json!({}))?;
        match call("layout.apply", json!({"edits": [make(&l)?]})) {
            Err(e) if e.kind == "conflict" && tries < 3 => tries += 1,
            r => return done(r?, "done"),
        }
    }
}

/// Starts the new pane's terminal and shows it.
fn created(call: Call, edit: Value, run: NewPane, pane: &str) -> Result<Out, RpcError> {
    let l = call("layout.create", json!({"edit": edit, "run": run.params()}))?;
    let names = Names::read(call)?;
    let (_, p) = find_pane(&l, &names, pane)?;
    let human = format!("{} started in pane {}", names.address(&p["terminal"]), short_id(&p["id"]));
    Ok(Out { json: l, human })
}

fn done(l: Value, what: &str) -> Result<Out, RpcError> {
    Ok(Out { json: l, human: what.into() })
}

fn spaces(l: &Value) -> impl Iterator<Item = &Value> {
    l["spaces"].as_array().into_iter().flatten()
}

fn tabs(s: &Value) -> impl Iterator<Item = &Value> {
    s["tabs"].as_array().into_iter().flatten()
}

/// The panes of a tree that show a terminal.
fn leaves<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    match node["children"].as_array().filter(|c| !c.is_empty()) {
        Some(children) => children.iter().for_each(|c| leaves(c, out)),
        None => out.push(node),
    }
}

fn short_id(id: &Value) -> String {
    id.as_str().unwrap_or_default().chars().take(8).collect()
}

/// Whether `given` names this: its name, or the start of its id (any case).
fn names_it(item: &Value, name_key: &str, given: &str) -> bool {
    let id = item["id"].as_str().unwrap_or_default();
    item[name_key] == given || (given.len() >= 4 && id.to_lowercase().starts_with(&given.to_lowercase()))
}

/// The one match, or why there is none.
fn one<'a, T>(found: Vec<(&'a Value, T)>, what: &str, given: &str) -> Result<(&'a Value, T), RpcError> {
    match found.len() {
        1 => Ok(found.into_iter().next().unwrap()),
        0 => Err(RpcError::new("not_found", format!("no {what} is {given}"), format!("see `{CLI_NAME} space ls`"))),
        _ => Err(RpcError::new(
            "ambiguous",
            format!("{given} names several {what}s"),
            "give more of the id (see `space ls`)",
        )),
    }
}

fn find_space<'a>(l: &'a Value, given: &str) -> Result<&'a Value, RpcError> {
    let found = spaces(l).filter(|s| names_it(s, "name", given)).map(|s| (s, ())).collect();
    one(found, "Space", given).map(|(s, ())| s)
}

/// A tab and its Space.
fn find_tab<'a>(l: &'a Value, given: &str) -> Result<(&'a Value, &'a Value), RpcError> {
    let found = spaces(l).flat_map(|s| tabs(s).filter(|t| names_it(t, "name", given)).map(move |t| (s, t))).collect();
    one(found, "tab", given)
}

/// A pane that shows a terminal, and its tab.
fn find_pane<'a>(l: &'a Value, names: &Names, given: &str) -> Result<(&'a Value, &'a Value), RpcError> {
    // Addresses on another machine read as people see them (`box/t7`).
    #[cfg(all(unix, feature = "nearshell"))]
    let address = crate::machine_link::shown_address(given);
    #[cfg(not(all(unix, feature = "nearshell")))]
    let address = given.to_string();
    let mut found = Vec::new();
    for t in spaces(l).flat_map(tabs) {
        let mut panes = Vec::new();
        leaves(&t["root"], &mut panes);
        for p in panes {
            if names_it(p, "displayName", given) || names.address(&p["terminal"]) == address {
                found.push((t, p));
            }
        }
    }
    one(found, "pane", given)
}

/// How terminals are named here: this core's by address, a machine's as
/// `machine/address`.
pub(super) struct Names {
    here: String,
    machines: Vec<(String, String)>,
}

impl Names {
    fn read(call: Call) -> Result<Names, RpcError> {
        let here = call("server.status", json!({}))?["core"]["id"].as_str().unwrap_or_default().to_string();
        let machines = call("machine.list", json!({}))?["machines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| Some((m["id"].as_str()?.to_string(), m["name"].as_str()?.to_string())))
            .collect();
        Ok(Names { here, machines })
    }

    fn address(&self, identity: &Value) -> String {
        let (core, address) = (identity["coreID"].as_str().unwrap_or_default(), &identity["address"]);
        let address = address.as_str().unwrap_or_default();
        if core == self.here {
            // Through -m, `here` is that machine's core: shown as `box/t7`.
            #[cfg(all(unix, feature = "nearshell"))]
            return crate::machine_link::shown_address(address);
            #[cfg(not(all(unix, feature = "nearshell")))]
            return address.into();
        }
        let machine = self.machines.iter().find(|(id, _)| id == core).map_or(core, |(_, name)| name);
        format!("{machine}/{address}")
    }
}

/// The layout for people: Spaces, their tabs, the panes' terminals.
fn describe(l: &Value, names: &Names, only: Option<&Value>) -> String {
    let mut out = Vec::new();
    for s in spaces(l).filter(|s| only.is_none_or(|o| s["id"] == *o)) {
        let owner = match l["owners"][s["id"].as_str().unwrap_or_default()].as_str() {
            Some(device) => format!("  [device {}…]", &device[..device.len().min(8)]),
            None => String::new(),
        };
        out.push(format!("{}  {}{owner}", s["name"].as_str().unwrap_or_default(), short_id(&s["id"])));
        for t in tabs(s) {
            let zoom = if t["zoom"].is_string() { "  (zoomed)" } else { "" };
            out.push(format!("  tab {}  {}{zoom}", t["name"].as_str().unwrap_or_default(), short_id(&t["id"])));
            let mut panes = Vec::new();
            leaves(&t["root"], &mut panes);
            for p in panes {
                let name = p["displayName"].as_str().map(|n| format!("  {n}")).unwrap_or_default();
                out.push(format!("    {}  {}{name}", short_id(&p["id"]), names.address(&p["terminal"])));
            }
        }
    }
    if out.is_empty() {
        out.push("no Spaces".into());
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_see_spaces_tabs_and_each_panes_terminal() {
        let leaf = |id: &str, core: &str, address: &str| json!({"id": id, "terminal": {"coreID": core, "address": address, "createdMs": 1}, "children": [], "weights": []});
        let mut logs = leaf("C2222222-0000", "m1", "t4");
        logs["displayName"] = "logs".into();
        let root = json!({"id": "B0000000-0000", "axis": "horizontal", "weights": [1, 1],
            "children": [leaf("C1111111-0000", "here", "t1"), logs]});
        let l = json!({"version": 3, "owners": {"A0000000-0000": "0123456789abcdef"}, "spaces": [
            {"id": "A0000000-0000", "name": "work", "tabs": [{"id": "D0000000-0000", "name": "", "generation": 1, "root": root, "zoom": "C1111111-0000"}]}
        ]});
        let names = Names { here: "here".into(), machines: vec![("m1".into(), "far".into())] };
        assert_eq!(
            describe(&l, &names, None),
            "work  A0000000  [device 01234567…]\n  tab   D0000000  (zoomed)\n    C1111111  t1\n    C2222222  far/t4  logs"
        );
        assert_eq!(describe(&json!({"spaces": []}), &names, None), "no Spaces");
        // Panes by address, name or id; Spaces by name or id, not by a short prefix.
        assert_eq!(find_pane(&l, &names, "far/t4").unwrap().1["id"], "C2222222-0000");
        assert_eq!(find_pane(&l, &names, "logs").unwrap().1["id"], "C2222222-0000");
        assert_eq!(find_pane(&l, &names, "c111").unwrap().1["id"], "C1111111-0000");
        assert!(find_space(&l, "a00").is_err());
        assert_eq!(find_space(&l, "work").unwrap()["id"], "A0000000-0000");
    }
}
