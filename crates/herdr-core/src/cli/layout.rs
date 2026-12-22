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
        /// Show the new pane alone in its terminal.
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
    /// Swap two panes of a terminal.
    Swap {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// The other pane.
        other: String,
    },
    /// Show a pane alone in its terminal (--off: show all its panes again).
    Zoom {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// Show all panes again.
        #[arg(long)]
        off: bool,
    },
    /// Name a pane (no name: clear it).
    Rename {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        name: Option<String>,
    },
    /// Move a pane beside another (below with --down), in any terminal.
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
    /// Run it on another machine, as with -m (that machine's layout).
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
    pub(super) fn params(self) -> Value {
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
                    return Err(RpcError::invalid_params(
                        "swap takes two panes of one terminal; move one with `pane mv`",
                    ));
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

/// `takeover <terminal>`: from now on only this machine's user types into it
/// (with `-m`, only this device). What shares its Space comes with it.
pub(super) fn takeover(terminal: String, call: Call) -> Result<Out, RpcError> {
    let l = call("layout.get", json!({}))?;
    let live = call("terminal.list", json!({}))?;
    let (s, address) = find_terminal(&l, &live["terminals"], &terminal)?;
    let with = match tabs(s).count() {
        0 | 1 => String::new(),
        n => format!(", with {} more in its group", n - 1),
    };
    done(call("layout.takeover", json!({"space": s["id"]}))?, &format!("taken over {address}{with}"))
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
    let l = create(call, edit, run.params(), pane)?;
    let names = Names::read(call)?;
    let (_, p) = find_pane(&l, &names, pane)?;
    let human = format!("{} started in pane {}", names.address(&p["terminal"]), short_id(&p["id"]));
    Ok(Out { json: l, human })
}

/// Starts `run` for `pane` and shows it. When it was started but could not be
/// shown, it is ended again: nothing is left running that no device shows.
fn create(call: Call, edit: Value, run: Value, pane: &str) -> Result<Value, RpcError> {
    let e = match call("layout.create", json!({"edit": edit, "run": run})) {
        Ok(l) => return Ok(l),
        Err(e) => e,
    };
    let look = json!({"all": true, "labels": {crate::api::layout::PANE_LABEL: pane}});
    // The core itself is gone: asking it more would only start another.
    let left = if e.kind == "unavailable" { None } else { call("terminal.list", look).ok() };
    let Some(left) = left else {
        let hint = format!("it may have been started all the same: see `{CLI_NAME} ls`");
        return Err(RpcError { hint: if e.hint.is_empty() { hint } else { format!("{}; {hint}", e.hint) }, ..e });
    };
    let left = left["terminals"].as_array().cloned().unwrap_or_default();
    for t in &left {
        let named = json!({"terminal": t["address"]});
        let ended = call("terminal.kill", named.clone()).and_then(|_| call("terminal.rm", named.clone()));
        if ended.is_err_and(|e| e.kind != "not_found") {
            let t = for_people(t.clone())["address"].as_str().unwrap_or("?").to_string();
            let hint =
                format!("{t} was started, but no device shows it: {CLI_NAME} attach {t}, or {CLI_NAME} kill {t}");
            return Err(RpcError { hint, ..e });
        }
    }
    let hint = if left.is_empty() { e.hint } else { "what was started for it is ended again: retry".into() };
    Err(RpcError { hint, ..e })
}

/// A new terminal in the list every device shows, running `run`: its address.
/// (The layout keeps it as a Space with one tab.) `person`: started by hand,
/// so it gets their login session.
fn new_terminal(name: Option<String>, mut run: Value, person: bool, call: Call) -> Result<String, RpcError> {
    if person && on_this_machine() {
        run["env"] = json!(session_env());
    }
    let pane = new_uuid();
    let edit = json!({"operation": {"newSpace": {"space": new_uuid(), "name": name.unwrap_or_default(),
        "tab": new_uuid(), "tabName": "", "pane": pane}}});
    let l = create(call, edit, run, &pane)?;
    let mut panes = Vec::new();
    spaces(&l).flat_map(tabs).for_each(|t| leaves(&t["root"], &mut panes));
    let shown = panes.iter().find(|p| p["id"] == pane.as_str()).and_then(|p| p["terminal"]["address"].as_str());
    shown.map(String::from).ok_or_else(|| RpcError::internal("the layout does not show the new terminal"))
}

/// `open [program]`: a new terminal running it, and this one put on it.
pub(super) fn open(paths: &Paths, name: Option<String>, run: NewPane, json: bool, call: Call) -> Result<(), RpcError> {
    if !interactive(json) {
        return Err(RpcError::new(
            "usage",
            "open needs a terminal to attach",
            format!("`{CLI_NAME} open --bg` starts it without attaching and prints its address"),
        ));
    }
    let address = new_terminal(name, run.params(), true, call)?;
    let message = crate::attach::run(paths, &address, false, 0).map_err(|e| {
        let e = client::explain_closed(paths, e);
        if e.kind == "finished" {
            return e;
        }
        let t = for_people(json!({"address": address}))["address"].as_str().unwrap_or("?").to_string();
        RpcError { hint: format!("{t} was started all the same: {CLI_NAME} attach {t}"), ..e }
    })?;
    eprintln!("{message}");
    Ok(())
}

/// `open --bg`: the same terminal, not attached; the record `run --bg` gives,
/// its name the one devices show.
pub(super) fn open_bg(name: Option<String>, run: NewPane, json: bool, call: Call) -> Result<Out, RpcError> {
    let address = new_terminal(name.clone(), run.params(), interactive(json), call)?;
    // Whatever reading it back says (it may have ended), it was started.
    let r = call("terminal.get", json!({"terminal": address})).unwrap_or_else(|_| json!({"address": address}));
    let human = format!("{} started", for_people(r.clone())["address"].as_str().unwrap_or("?"));
    let mut json = short(&r);
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        json["name"] = name.into();
    }
    Ok(Out { json, human })
}

/// Bare `nhc`'s "new": as `open` does, or as before where the app still
/// keeps the layout, it has no room, or the core's layout is another version's.
pub(super) fn new_shell(run: Value, call: Call) -> Result<String, RpcError> {
    match new_terminal(None, run.clone(), true, call) {
        Err(e) if matches!(e.kind.as_str(), "following" | "capacity" | "unknown_method" | "client_outdated") => {
            let r = call("terminal.run", run)?;
            let t = for_people(r.clone())["address"].as_str().unwrap_or("?").to_string();
            eprintln!("[{CLI_NAME}] {t} runs, but your devices do not show it ({}): {CLI_NAME} attach {t}", e.kind);
            Ok(r["address"].as_str().unwrap_or_default().to_string())
        }
        r => r,
    }
}

/// This desktop login's display, session bus and SSH agent, for a program a
/// person starts from it. The core is often started before or outside the
/// login and has none. Not from an ssh login, and not from inside a terminal
/// of ours, whose own may be from an earlier login.
fn session_env() -> std::collections::BTreeMap<String, String> {
    if std::env::var_os("HC_TERMINAL_ID").is_some() {
        return Default::default();
    }
    crate::platform::session_env()
}

/// Before a person's `attach`: when someone else has the terminal,
/// what they type would go nowhere. Says who has it and offers to take it.
pub(super) fn offer_takeover(terminal: &str, call: Call) -> Result<(), RpcError> {
    if !surface::can_ask() {
        return Ok(());
    }
    // Whether there is a terminal to attach to: attaching would fail the same.
    let t = call("terminal.get", json!({"terminal": terminal}))?;
    // The rest is only for the question. A core that cannot say who has it
    // (another version's) is attached to without one, and drops what may not
    // be typed as ever.
    let l = match call("layout.get", json!({})) {
        Ok(l) => l,
        Err(e) if e.kind == "unavailable" => return Err(e), // the connection ended
        Err(_) => return Ok(()),
    };
    // An older core on another machine does not say which device we are there.
    if (on_this_machine() && l["owners"].as_object().is_none_or(|o| o.is_empty()))
        || (!on_this_machine() && l["caller"].is_null())
    {
        return Ok(());
    }
    let Some((space, tab, who)) = held(&l, &t["address"]) else { return Ok(()) };
    let address = for_people(t.clone())["address"].as_str().unwrap_or("?").to_string();
    let name = [tab, space].into_iter().map(|n| shown(&n["name"])).find(|n| !n.is_empty());
    let name = name.map(|n| format!(" \"{n}\"")).unwrap_or_default();
    eprintln!("{who} has {address}{name}: you can watch, but what you type goes nowhere.");
    // They are taken by the Space, which older apps give several tabs.
    let with = match tabs(space).count() {
        0 | 1 => String::new(),
        n => format!(" It comes with {} more in its group.", n - 1),
    };
    if surface::confirmed(&format!("Take it over? They can no longer type into it.{with}"))? {
        call("layout.takeover", json!({"space": space["id"]}))?;
    }
    Ok(())
}

/// The Space and tab showing the terminal at `address`, and who has it, if
/// that is not the one asking.
fn held<'a>(l: &'a Value, address: &Value) -> Option<(&'a Value, &'a Value, String)> {
    let shows = |t: &Value| {
        let mut panes = Vec::new();
        leaves(&t["root"], &mut panes);
        panes.iter().any(|p| p["terminal"]["address"] == *address)
    };
    let (space, tab) = spaces(l).find_map(|s| tabs(s).find(|t| shows(t)).map(|t| (s, t)))?;
    let owner = &l["owners"][space["id"].as_str().unwrap_or_default()];
    if *owner == l["caller"] {
        return None;
    }
    let who = match owner.as_str() {
        Some(_) => format!("Device {}\u{2026}", short_id(owner)),
        None => "That machine's user".into(),
    };
    Some((space, tab, who))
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
    shown(id).chars().take(8).collect()
}

/// Text from a layout as a terminal may print it: whoever named a Space, a
/// tab or a pane may be on another device, and must not drive this terminal.
fn shown(text: &Value) -> String {
    text.as_str().unwrap_or_default().chars().filter(|c| !c.is_control()).collect()
}

/// Whether `given` names this: its name, or the start of its id (any case).
fn names_it(item: &Value, name_key: &str, given: &str) -> bool {
    let id = item["id"].as_str().unwrap_or_default();
    item[name_key] == given || (given.len() >= 4 && id.to_lowercase().starts_with(&given.to_lowercase()))
}

/// An empty name (a script's unset variable) would match what has no name.
fn named(what: &str, given: &str) -> Result<(), RpcError> {
    if given.trim().is_empty() {
        return Err(RpcError::new("usage", format!("which {what}? the name given is empty"), ""));
    }
    Ok(())
}

/// The one match, or why there is none.
fn one<'a, T>(found: Vec<(&'a Value, T)>, what: &str, given: &str) -> Result<(&'a Value, T), RpcError> {
    named(what, given)?;
    let see = if matches!(what, "Space" | "tab") { "space ls" } else { "ls" };
    match found.len() {
        1 => Ok(found.into_iter().next().unwrap()),
        0 => Err(RpcError::new("not_found", format!("no {what} is {given}"), format!("see `{CLI_NAME} {see}`"))),
        _ => Err(RpcError::new(
            "ambiguous",
            format!("{given} names several {what}s"),
            format!("give more of the id (see `{CLI_NAME} space ls`)"),
        )),
    }
}

fn find_space<'a>(l: &'a Value, given: &str) -> Result<&'a Value, RpcError> {
    let found = spaces(l).filter(|s| names_it(s, "name", given)).map(|s| (s, ())).collect();
    one(found, "Space", given).map(|(s, ())| s)
}

/// The Space of a terminal in the devices' list, and the address it was found
/// by: an address first; else a name, as `ls` shows it (`live`) or as devices
/// do (its pane's, its tab's or its Space's); or the start of an id.
fn find_terminal<'a>(l: &'a Value, live: &Value, given: &str) -> Result<(&'a Value, String), RpcError> {
    named("terminal", given)?;
    let address = |t: &Value| shown_pane(t["address"].as_str().unwrap_or_default());
    let live: Vec<&Value> = live.as_array().into_iter().flatten().collect();
    let mut panes = Vec::new();
    for s in spaces(l) {
        for t in tabs(s) {
            let mut leaf = Vec::new();
            leaves(&t["root"], &mut leaf);
            panes.extend(leaf.into_iter().map(|p| (s, t, p, address(&p["terminal"]))));
        }
    }
    let unlisted = |a: &str| {
        let hint = "no device has it: anyone can type into it already";
        RpcError::new("not_found", format!("{a} is not in the devices' list"), hint)
    };
    let wanted = shown_pane(given);
    if let Some((s, _, _, a)) = panes.iter().find(|(.., a)| *a == wanted) {
        return Ok((*s, a.clone()));
    }
    if live.iter().any(|t| address(t) == wanted) {
        return Err(unlisted(&wanted));
    }
    let called: Vec<String> = live.iter().filter(|t| t["name"] == given).map(|t| address(t)).collect();
    // The most exact match of each Space, then what no Space shows.
    let mut found: Vec<(&Value, String)> = Vec::new();
    let exact = panes.iter().filter(|(_, _, p, a)| called.contains(a) || names_it(p, "displayName", given));
    let wider = panes.iter().filter(|(s, t, ..)| names_it(t, "name", given) || names_it(s, "name", given));
    for (s, _, _, a) in exact.chain(wider) {
        if !found.iter().any(|(f, _)| f["id"] == s["id"]) {
            found.push((*s, a.clone()));
        }
    }
    let hidden: Vec<&String> = called.iter().filter(|a| !panes.iter().any(|(.., p)| p == *a)).collect();
    match (found.len(), hidden.as_slice()) {
        (1, []) => Ok(found.remove(0)),
        (0, [a]) => Err(unlisted(a)),
        (0, []) => Err(RpcError::new("not_found", format!("no terminal is {given}"), format!("see `{CLI_NAME} ls`"))),
        _ => {
            let all: Vec<&str> = found.iter().map(|(_, a)| a).chain(hidden).map(String::as_str).collect();
            Err(RpcError::new("ambiguous", format!("{given} names {}", all.join(" and ")), "give the address"))
        }
    }
}

/// A given pane address as people see it (on another machine, `box/t7`).
fn shown_pane(given: &str) -> String {
    #[cfg(all(unix, feature = "nearshell"))]
    return crate::machine_link::shown_address(given);
    #[cfg(not(all(unix, feature = "nearshell")))]
    given.to_string()
}

/// A tab and its Space.
fn find_tab<'a>(l: &'a Value, given: &str) -> Result<(&'a Value, &'a Value), RpcError> {
    let found = spaces(l).flat_map(|s| tabs(s).filter(|t| names_it(t, "name", given)).map(move |t| (s, t))).collect();
    one(found, "tab", given)
}

/// A pane that shows a terminal, and its tab.
fn find_pane<'a>(l: &'a Value, names: &Names, given: &str) -> Result<(&'a Value, &'a Value), RpcError> {
    let address = shown_pane(given);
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

/// How terminals are named here: this core's by address (a layout shows no
/// other core's; one would read `core/address`).
pub(super) struct Names {
    here: String,
}

impl Names {
    fn read(call: Call) -> Result<Names, RpcError> {
        let here = call("server.status", json!({}))?["core"]["id"].as_str().unwrap_or_default().to_string();
        Ok(Names { here })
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
        format!("{core}/{address}")
    }
}

/// The layout for people: Spaces, their tabs, the panes' terminals.
fn describe(l: &Value, names: &Names, only: Option<&Value>) -> String {
    let mut out = Vec::new();
    for s in spaces(l).filter(|s| only.is_none_or(|o| s["id"] == *o)) {
        let owner = &l["owners"][s["id"].as_str().unwrap_or_default()];
        let owner = if owner.is_string() { format!("  [device {}…]", short_id(owner)) } else { String::new() };
        out.push(format!("{}  {}{owner}", shown(&s["name"]), short_id(&s["id"])));
        for t in tabs(s) {
            let zoom = if t["zoom"].is_string() { "  (zoomed)" } else { "" };
            out.push(format!("  tab {}  {}{zoom}", shown(&t["name"]), short_id(&t["id"])));
            let mut panes = Vec::new();
            leaves(&t["root"], &mut panes);
            for p in panes {
                let name = if p["displayName"].is_string() {
                    format!("  {}", shown(&p["displayName"]))
                } else {
                    String::new()
                };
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
        let mut logs = leaf("C2222222-0000", "here", "t4");
        logs["displayName"] = "logs".into();
        let root = json!({"id": "B0000000-0000", "axis": "horizontal", "weights": [1, 1],
            "children": [leaf("C1111111-0000", "here", "t1"), logs]});
        let l = json!({"version": 3, "owners": {"A0000000-0000": "0123456789abcdef"}, "spaces": [
            {"id": "A0000000-0000", "name": "work", "tabs": [{"id": "D0000000-0000", "name": "", "generation": 1, "root": root, "zoom": "C1111111-0000"}]}
        ]});
        let names = Names { here: "here".into() };
        assert_eq!(
            describe(&l, &names, None),
            "work  A0000000  [device 01234567…]\n  tab   D0000000  (zoomed)\n    C1111111  t1\n    C2222222  t4  logs"
        );
        assert_eq!(describe(&json!({"spaces": []}), &names, None), "no Spaces");
        // No name drives the terminal it is printed on.
        let evil = json!({"spaces": [{"id": "A0000000-0000", "name": "a\u{1b}]0;x\u{7}b", "tabs": [
            {"id": "D0000000-0000", "name": "t\u{9b}2J", "root": {"id": "C0000000-0000", "displayName": "p\r\u{8}"}}]}]});
        assert!(!describe(&evil, &names, None).contains(|c: char| c.is_control() && c != '\n'));
        // Panes by address, name or id; Spaces by name or id, not by a short prefix.
        assert_eq!(find_pane(&l, &names, "t4").unwrap().1["id"], "C2222222-0000");
        assert_eq!(find_pane(&l, &names, "logs").unwrap().1["id"], "C2222222-0000");
        assert_eq!(find_pane(&l, &names, "c111").unwrap().1["id"], "C1111111-0000");
        assert!(find_space(&l, "a00").is_err());
        assert_eq!(find_space(&l, "work").unwrap()["id"], "A0000000-0000");
        for find in [find_space(&l, "").err(), find_tab(&l, " ").err(), find_pane(&l, &names, "").err()] {
            assert_eq!(find.unwrap().kind, "usage", "an unset variable is no name");
        }
    }

    #[test]
    fn a_terminal_to_take_is_found_by_address_first_then_by_either_name() {
        let space = |id: &str, name: &str, address: &str| {
            json!({"id": id, "name": name, "tabs": [{"id": format!("D{id}"), "name": "",
                "root": {"id": format!("P{id}"), "terminal": {"address": address}}}]})
        };
        // t2 is in no Space; a Space is called what t3 is; one is called `t1`.
        let l = json!({"spaces": [space("A0000000", "work", "t1"), space("B0000000", "api", "t3"),
            space("C0000000", "t1", "t4"), space("E0000000", "", "t5")]});
        let live = json!([{"address": "t1", "name": "shell"}, {"address": "t2", "name": "api"},
            {"address": "t3"}, {"address": "t4"}, {"address": "t5", "name": "loose"}, {"address": "t6", "name": "bg"}]);
        let find =
            |given: &str| find_terminal(&l, &live, given).map(|(s, a)| (s["id"].as_str().unwrap().to_string(), a));
        for (given, id, address) in [
            ("t1", "A0000000", "t1"), // not the Space called t1
            ("work", "A0000000", "t1"),
            ("shell", "A0000000", "t1"),
            ("loose", "E0000000", "t5"),
            ("b000", "B0000000", "t3"),
        ] {
            assert_eq!(find(given).unwrap(), (id.to_string(), address.to_string()), "{given}");
        }
        let e = find("api").unwrap_err();
        assert_eq!((e.kind.as_str(), e.message.as_str()), ("ambiguous", "api names t3 and t2"));
        for given in ["t2", "bg"] {
            let e = find(given).unwrap_err();
            assert!(e.kind == "not_found" && e.message.contains("not in the devices' list"), "{given}: {}", e.message);
        }
        assert_eq!(find("t9").unwrap_err().message, "no terminal is t9");
        assert_eq!(find("").unwrap_err().kind, "usage");
    }

    #[test]
    fn a_space_is_held_by_whoever_is_not_asking() {
        let l = |owner: Value, caller: Value| {
            json!({"caller": caller, "owners": {"S1": owner}, "spaces": [{"id": "S1", "name": "work",
                "tabs": [{"root": {"terminal": {"address": "t3"}}}]}]})
        };
        let who = |l: Value, t: &str| held(&l, &json!(t)).map(|(.., who)| who);
        let (phone, mac) = (json!("0123456789"), json!("abcdef"));
        // This machine's user: theirs unless a device took it.
        assert_eq!(who(l(Value::Null, Value::Null), "t3"), None);
        assert_eq!(who(l(phone.clone(), Value::Null), "t3").unwrap(), "Device 01234567\u{2026}");
        assert_eq!(who(l(phone.clone(), Value::Null), "t4"), None, "in no Space: anyone's");
        // A device: only what it took.
        assert_eq!(who(l(mac.clone(), mac.clone()), "t3"), None);
        assert_eq!(who(l(Value::Null, mac.clone()), "t3").unwrap(), "That machine's user");
        assert_eq!(who(l(phone, mac), "t3").unwrap(), "Device 01234567\u{2026}");
    }

    /// A core that starts the terminal but cannot show it.
    #[test]
    fn a_terminal_no_space_could_show_is_ended_or_named() {
        use std::cell::RefCell;
        let tried = |kind: &'static str, killable: bool| {
            let calls = RefCell::new(Vec::new());
            let call = |method: &str, p: Value| {
                calls.borrow_mut().push(method.to_string());
                match method {
                    "layout.create" => Err(RpcError::new(kind, "m", "h")),
                    "terminal.list" => {
                        assert_eq!(p["labels"], json!({"nearshell.pane": "P"}));
                        Ok(json!({"terminals": [{"address": "t5"}]}))
                    }
                    _ if killable => Ok(json!({})),
                    _ => Err(RpcError::new("internal", "", "")),
                }
            };
            let e = create(&call, json!({}), json!({}), "P").unwrap_err();
            assert_eq!(e.kind, kind);
            (e.hint, calls.into_inner())
        };
        let (hint, calls) = tried("conflict", true);
        assert!(hint.contains("ended again"), "{hint}");
        assert_eq!(calls, ["layout.create", "terminal.list", "terminal.kill", "terminal.rm"]);
        assert!(tried("conflict", false).0.contains("nhc kill t5"));
        let (hint, calls) = tried("unavailable", true);
        assert!(hint.contains("nhc ls"), "{hint}");
        assert_eq!(calls, ["layout.create"], "a core that is gone is not started again");
    }
}
