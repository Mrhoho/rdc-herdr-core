//! The list of terminals the user's devices show, from the command line:
//! `nhc open|rename|close|mv|show|takeover …` and `nhc pane …`. An entry is
//! given by the address of a terminal in it, by a name, or by the start of its
//! id; a pane by its terminal's address, its name, or the start of its id.

use super::*;
use crate::api::layout::new_uuid;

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
    /// Make a pane a terminal of its own in the list, after the one it was in.
    Out {
        /// The pane: its terminal's address, its name, or the start of its id.
        pane: String,
        /// Its name in the list (default: its folder's).
        #[arg(long)]
        name: Option<String>,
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

/// Panes given by address (`box/t7`) and `--on`.
#[cfg(unix)]
pub(super) fn pane_slots(action: &mut PaneCmd) -> Vec<Slot<'_>> {
    match action {
        PaneCmd::Split { pane, run, .. } => vec![Slot::Pane(pane), Slot::On(&mut run.on)],
        PaneCmd::Rm { pane }
        | PaneCmd::Zoom { pane, .. }
        | PaneCmd::Rename { pane, .. }
        | PaneCmd::Out { pane, .. } => vec![Slot::Pane(pane)],
        PaneCmd::Swap { pane, other } => vec![Slot::Pane(pane), Slot::Pane(other)],
        PaneCmd::Mv { pane, beside, .. } => vec![Slot::Pane(pane), Slot::Pane(beside)],
    }
}

/// The list, from a core that has one.
fn list(call: Call) -> Result<Value, RpcError> {
    let l = call("layout.get", json!({"items": true}))?;
    if l["items"].is_array() {
        return Ok(l);
    }
    Err(RpcError::new(
        "core_outdated",
        "the core there is older: it has no such list of terminals",
        "update Nearshell on that machine: its app on a Mac, `nearshell-node update` on Linux",
    ))
}

pub(super) fn pane(action: PaneCmd, call: Call) -> Result<Out, RpcError> {
    match action {
        PaneCmd::Split { pane, down, zoom, run } => {
            let l = list(call)?;
            let (t, p) = find_pane(&l, &pane)?;
            let new_pane = new_uuid();
            let edit = json!({"operation": {"split": {"item": t["id"], "pane": p["id"], "newPane": new_pane,
                "axis": axis(down), "branch": new_uuid()}}, "expected": expected(&[t]), "zoomNewPane": zoom});
            let l = create(call, edit, run.params(), &new_pane)?;
            let (_, p) = find_pane(&l, &new_pane)?;
            let human = format!("{} started in pane {}", address(p), short_id(&p["id"]));
            Ok(Out { json: l, human })
        }
        PaneCmd::Rm { pane } => {
            let l = list(call)?;
            let (_, p) = find_pane(&l, &pane)?;
            done(call("layout.close", json!({"panes": [p["id"]]}))?, "closed")
        }
        PaneCmd::Swap { pane, other } => apply(call, "done", |l| {
            let (t, first) = find_pane(l, &pane)?;
            let (t2, second) = find_pane(l, &other)?;
            if t["id"] != t2["id"] {
                return Err(RpcError::invalid_params("swap takes two panes of one terminal; move one with `pane mv`"));
            }
            Ok(json!({"operation": {"swap": {"item": t["id"], "first": first["id"], "second": second["id"]}},
                "expected": expected(&[t])}))
        }),
        PaneCmd::Zoom { pane, off } => apply(call, "done", |l| {
            let (t, p) = find_pane(l, &pane)?;
            let pane = if off { Value::Null } else { p["id"].clone() };
            Ok(json!({"operation": {"zoom": {"item": t["id"], "pane": pane}}, "expected": expected(&[t])}))
        }),
        PaneCmd::Rename { pane, name } => apply(call, "done", |l| {
            let (t, p) = find_pane(l, &pane)?;
            let operation = match &name {
                Some(name) => json!({"renamePane": {"item": t["id"], "pane": p["id"], "name": name}}),
                None => json!({"clearPaneName": {"item": t["id"], "pane": p["id"]}}),
            };
            Ok(json!({"operation": operation, "expected": expected(&[t])}))
        }),
        PaneCmd::Mv { pane, beside, down, before } => apply(call, "done", |l| {
            let (source, p) = find_pane(l, &pane)?;
            let (destination, b) = find_pane(l, &beside)?;
            let changed = if source["id"] == destination["id"] { vec![source] } else { vec![source, destination] };
            Ok(json!({"operation": {"move": {"source": source["id"], "destination": destination["id"],
                "pane": p["id"], "beside": b["id"], "axis": axis(down), "branch": new_uuid()}},
                "expected": expected(&changed), "moveBefore": before}))
        }),
        PaneCmd::Out { pane, name } => {
            let item = new_uuid();
            apply(call, "done", |l| {
                let (t, p) = find_pane(l, &pane)?;
                if panes(t).len() == 1 {
                    return Err(RpcError::invalid_params("it is the only pane there: a terminal of its own already"));
                }
                Ok(json!({"operation": {"detach": {"source": t["id"], "pane": p["id"], "item": item,
                    "name": name.as_deref().unwrap_or_default()}}, "expected": expected(&[t])}))
            })
        }
    }
}

/// `takeover <terminal>`: from now on only this machine's user types into it
/// (with `-m`, only this device).
pub(super) fn takeover(terminal: String, call: Call) -> Result<Out, RpcError> {
    let l = list(call)?;
    let (item, address) = find_terminal(&l, &live(call)?, &terminal)?;
    done(call("layout.takeover", json!({"item": item["id"]}))?, &format!("taken over {address}"))
}

/// `rename <terminal> <name>`: its name in the list.
pub(super) fn rename(terminal: String, name: String, call: Call) -> Result<Out, RpcError> {
    let live = live(call)?;
    apply(call, "renamed", |l| {
        let (item, _) = find_terminal(l, &live, &terminal)?;
        Ok(json!({"operation": {"renameItem": {"item": item["id"], "name": name}}, "expected": expected(&[item])}))
    })
}

/// `mv <terminal> [--before <terminal>]`: its place in the list.
pub(super) fn mv(terminal: String, before: Option<String>, call: Call) -> Result<Out, RpcError> {
    let live = live(call)?;
    apply(call, "moved", |l| {
        let (item, _) = find_terminal(l, &live, &terminal)?;
        let before = before.as_deref().map(|b| find_terminal(l, &live, b).map(|(b, _)| &b["id"])).transpose()?;
        let order: Vec<&Value> = items(l).map(|i| &i["id"]).collect();
        Ok(json!({"operation": {"reorderItem": {"item": item["id"], "before": before, "order": order}}}))
    })
}

/// `close <terminal>`: every program in it ends. A person is asked first, and
/// told how many panes that is: they named one terminal.
pub(super) fn close(terminal: String, ask: bool, call: Call) -> Result<Out, RpcError> {
    let live = live(call)?;
    let mut tries = 0;
    loop {
        let l = list(call)?;
        let (item, address) = find_terminal(&l, &live, &terminal)?;
        let name = named_as(item);
        let ends = match panes(item).len() {
            1 => "The program in it ends.".into(),
            n => format!("The programs in its {n} panes end."),
        };
        if ask && !surface::confirmed(&format!("Close {address}{name}? {ends}"))? {
            eprintln!("not closed");
            return Err(cancelled());
        }
        // Closed as it was read (and as the question said), or read again.
        match call("layout.close", json!({"items": [item["id"]], "expected": expected(&[item])})) {
            Err(e) if e.kind == "conflict" && tries < 3 => tries += 1,
            r => return done(r?, &format!("closed {address}{name}")),
        }
    }
}

/// `show <terminal>`: puts one that runs in the background in the list.
pub(super) fn show(terminal: String, name: Option<String>, call: Call) -> Result<Out, RpcError> {
    let live = live(call)?;
    let l = list(call)?;
    let wanted = shown_address(&terminal);
    let hidden: Vec<(&Value, String)> =
        l["background"].as_array().into_iter().flatten().map(|i| (i, shown_address(text(&i["address"])))).collect();
    named("terminal", &terminal)?;
    let called: Vec<String> = live.iter().filter(|t| t["name"] == terminal).map(live_address).collect();
    let found: Vec<&(&Value, String)> = match hidden.iter().find(|(_, a)| *a == wanted) {
        Some(one) => vec![one],
        None => hidden.iter().filter(|(_, a)| called.contains(a)).collect(),
    };
    let (identity, address) = match found.as_slice() {
        [one] => one,
        [] => {
            // Not in the background: in the list already, or nowhere.
            let (_, address) = find_terminal(&l, &live, &terminal)?;
            return done(l.clone(), &format!("{address} is in the list already"));
        }
        several => {
            let all: Vec<&str> = several.iter().map(|(_, a)| a.as_str()).collect();
            return Err(ambiguous(&terminal, &all));
        }
    };
    // Its own name (`run --name`), if it has one.
    let own = live.iter().find(|t| live_address(t) == *address).map(|t| text(&t["name"]).to_string());
    let name = name.or(own).unwrap_or_default();
    let edit =
        json!({"operation": {"newItem": {"item": new_uuid(), "name": name, "pane": new_uuid(), "identity": identity}}});
    done(call("layout.apply", json!({"edits": [edit]}))?, &format!("{address} is in the list your devices show"))
}

/// Where each live terminal is, on `rows` of `terminal.list`: `item` is the
/// list's entry that shows it, with its place (from 1), the pane, and the
/// device that has it (null: that machine's user; `mine`: it is the one
/// asking); or null in the background.
/// A core that has no such list leaves the rows as they are.
pub(super) fn place_rows(rows: &mut Value, call: Call) {
    let Ok(l) = list(call) else { return };
    for t in rows["terminals"].as_array_mut().into_iter().flatten().filter(|t| t["state"] == "live") {
        let item = items(&l).zip(1..).find_map(|(item, place)| {
            let pane = panes(item).into_iter().find(|p| p["terminal"]["address"] == t["address"])?;
            let owner = &l["owners"][text(&item["id"])];
            Some(json!({"id": item["id"], "name": item["name"], "place": place, "owner": owner,
                "mine": owner.is_string() && *owner == l["caller"],
                "pane": {"id": pane["id"], "name": pane["displayName"], "zoomed": item["zoom"] == pane["id"]}}))
        });
        // One that is closing, or began just now, is in neither.
        if item.is_none() && !l["background"].as_array().into_iter().flatten().any(|b| b["address"] == t["address"]) {
            continue;
        }
        t["item"] = item.unwrap_or_default();
    }
}

/// The live terminals, as `ls` names them.
fn live(call: Call) -> Result<Vec<Value>, RpcError> {
    Ok(call("terminal.list", json!({}))?["terminals"].as_array().cloned().unwrap_or_default())
}

fn axis(down: bool) -> &'static str {
    if down { "vertical" } else { "horizontal" }
}

/// What each entry an edit changes looks like now.
fn expected(items: &[&Value]) -> Vec<Value> {
    items.iter().map(|t| json!({"id": t["id"], "generation": t["generation"]})).collect()
}

/// Applies the edit `make` builds from the layout now, reading it again if
/// someone changed it meanwhile.
fn apply(call: Call, what: &str, make: impl Fn(&Value) -> Result<Value, RpcError>) -> Result<Out, RpcError> {
    let mut tries = 0;
    loop {
        let l = list(call)?;
        match call("layout.apply", json!({"edits": [make(&l)?]})) {
            Err(e) if e.kind == "conflict" && tries < 3 => tries += 1,
            r => return done(r?, what),
        }
    }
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
/// `person`: started by hand, so it gets their login session.
fn new_terminal(name: Option<String>, mut run: Value, person: bool, call: Call) -> Result<String, RpcError> {
    if person && on_this_machine() {
        run["env"] = json!(session_env());
    }
    list(call)?; // An older core would not know what to make of the rest.
    let pane = new_uuid();
    let edit = json!({"operation": {"newItem": {"item": new_uuid(), "name": name.unwrap_or_default(), "pane": pane}}});
    let l = create(call, edit, run, &pane)?;
    let shown = items(&l).flat_map(panes).find(|p| p["id"] == pane.as_str());
    let shown = shown.and_then(|p| p["terminal"]["address"].as_str());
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

/// Bare `nhc`'s "new": as `open` does, or as before where the list has no
/// room or cannot be read just now, or the core's is another version's.
pub(super) fn new_shell(run: Value, call: Call) -> Result<String, RpcError> {
    const NO_LIST: [&str; 5] = ["capacity", "layout_unavailable", "core_outdated", "unknown_method", "client_outdated"];
    match new_terminal(None, run.clone(), true, call) {
        Err(e) if NO_LIST.contains(&e.kind.as_str()) => {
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
    // (another version's, or one that cannot read its list) is attached to
    // without asking; it drops what may not be typed, as ever.
    let l = match list(call) {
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
    let Some((item, who)) = held(&l, &t["address"]) else { return Ok(()) };
    let address = for_people(t.clone())["address"].as_str().unwrap_or("?").to_string();
    eprintln!("{who} has {address}{}: you can watch, but what you type goes nowhere.", named_as(item));
    if surface::confirmed("Take it over? They can no longer type into it.")? {
        call("layout.takeover", json!({"item": item["id"]}))?;
    }
    Ok(())
}

/// The entry showing the terminal at `address`, and who has it, if that is
/// not the one asking.
fn held<'a>(l: &'a Value, address: &Value) -> Option<(&'a Value, String)> {
    let item = items(l).find(|i| panes(i).iter().any(|p| p["terminal"]["address"] == *address))?;
    let owner = &l["owners"][text(&item["id"])];
    if *owner == l["caller"] {
        return None;
    }
    let who = match owner.as_str() {
        Some(_) => format!("Device {}\u{2026}", short_id(owner)),
        None => "That machine's user".into(),
    };
    Some((item, who))
}

fn done(l: Value, what: &str) -> Result<Out, RpcError> {
    Ok(Out { json: l, human: what.into() })
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn items(l: &Value) -> impl Iterator<Item = &Value> {
    l["items"].as_array().into_iter().flatten()
}

/// The panes of an entry: the ends of its tree.
fn panes(item: &Value) -> Vec<&Value> {
    fn leaves<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
        match node["children"].as_array().filter(|c| !c.is_empty()) {
            Some(children) => children.iter().for_each(|c| leaves(c, out)),
            None => out.push(node),
        }
    }
    let mut out = Vec::new();
    leaves(&item["root"], &mut out);
    out
}

/// The address of a pane's terminal as people see it.
fn address(pane: &Value) -> String {
    shown_address(text(&pane["terminal"]["address"]))
}

fn live_address(t: &Value) -> String {
    shown_address(text(&t["address"]))
}

/// ` "name"`, or nothing without one.
fn named_as(item: &Value) -> String {
    let name = shown(&item["name"]);
    if name.is_empty() { name } else { format!(" \"{name}\"") }
}

fn short_id(id: &Value) -> String {
    shown(id).chars().take(8).collect()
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

fn ambiguous(given: &str, addresses: &[&str]) -> RpcError {
    RpcError::new("ambiguous", format!("{given} names {}", addresses.join(" and ")), "give the address")
}

/// The entry holding a terminal, and the address it was found by: an address
/// first; else a name, as `ls` shows it (`live`) or as devices do (its
/// pane's or its entry's); or the start of an id.
fn find_terminal<'a>(l: &'a Value, live: &[Value], given: &str) -> Result<(&'a Value, String), RpcError> {
    named("terminal", given)?;
    let listed: Vec<(&Value, &Value, String)> =
        items(l).flat_map(|i| panes(i).into_iter().map(move |p| (i, p, address(p)))).collect();
    let unlisted = |a: &str| {
        let hint = format!("anyone can type into it; {CLI_NAME} show {a} puts it in the list");
        RpcError::new("not_found", format!("{a} is not in the devices' list"), hint)
    };
    let wanted = shown_address(given);
    if let Some((i, _, a)) = listed.iter().find(|(.., a)| *a == wanted) {
        return Ok((*i, a.clone()));
    }
    if live.iter().any(|t| live_address(t) == wanted) {
        return Err(unlisted(&wanted));
    }
    let called: Vec<String> = live.iter().filter(|t| t["name"] == given).map(live_address).collect();
    // The most exact match of each entry, then what no entry shows.
    let mut found: Vec<(&Value, String)> = Vec::new();
    let exact = listed.iter().filter(|(_, p, a)| called.contains(a) || names_it(p, "displayName", given));
    let wider = listed.iter().filter(|(i, ..)| names_it(i, "name", given));
    for (i, _, a) in exact.chain(wider) {
        if !found.iter().any(|(f, _)| f["id"] == i["id"]) {
            found.push((*i, a.clone()));
        }
    }
    let hidden: Vec<&String> = called.iter().filter(|a| !listed.iter().any(|(.., p)| p == *a)).collect();
    match (found.len(), hidden.as_slice()) {
        (1, []) => Ok(found.remove(0)),
        (0, [a]) => Err(unlisted(a)),
        (0, []) => Err(RpcError::new("not_found", format!("no terminal is {given}"), format!("see `{CLI_NAME} ls`"))),
        _ => {
            let all: Vec<&str> = found.iter().map(|(_, a)| a).chain(hidden).map(String::as_str).collect();
            Err(ambiguous(given, &all))
        }
    }
}

/// An address here as people see it (on another machine, `box/t7`).
fn shown_address(given: &str) -> String {
    #[cfg(all(unix, feature = "nearshell"))]
    return crate::machine_link::shown_address(given);
    #[cfg(not(all(unix, feature = "nearshell")))]
    given.to_string()
}

/// A pane, and the entry it is in.
fn find_pane<'a>(l: &'a Value, given: &str) -> Result<(&'a Value, &'a Value), RpcError> {
    named("pane", given)?;
    let wanted = shown_address(given);
    let all: Vec<(&Value, &Value)> = items(l).flat_map(|i| panes(i).into_iter().map(move |p| (i, p))).collect();
    if let Some(one) = all.iter().find(|(_, p)| address(p) == wanted) {
        return Ok(*one);
    }
    let found: Vec<_> = all.into_iter().filter(|(_, p)| names_it(p, "displayName", given)).collect();
    match found.as_slice() {
        [one] => Ok(*one),
        [] => Err(RpcError::new("not_found", format!("no pane is {given}"), format!("see `{CLI_NAME} ls`"))),
        several => {
            let all: Vec<String> = several.iter().map(|(_, p)| address(p)).collect();
            Err(ambiguous(given, &all.iter().map(String::as_str).collect::<Vec<_>>()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, name: &str, address: &str) -> Value {
        json!({"id": id, "name": name, "generation": 1,
            "root": {"id": format!("P{id}"), "terminal": {"address": address}}})
    }

    #[test]
    fn a_pane_is_found_by_address_first_then_by_name_or_id() {
        let mut logs = item("C2222222", "", "t4")["root"].clone();
        logs["displayName"] = "logs".into();
        let root = json!({"id": "B0000000", "children": [item("C1111111", "", "t1")["root"], logs]});
        let mut other = item("E0000000", "api", "t5");
        other["root"]["displayName"] = "t1".into(); // not the terminal t1
        let l = json!({"items": [{"id": "A0000000", "name": "work", "root": root}, other]});
        for (given, address) in [("t4", "t4"), ("logs", "t4"), ("pc111", "t1"), ("t1", "t1")] {
            assert_eq!(find_pane(&l, given).unwrap().1["terminal"]["address"], address, "{given}");
        }
        assert_eq!(find_pane(&l, "").unwrap_err().kind, "usage", "an unset variable is no name");
        assert_eq!(find_pane(&l, "work").unwrap_err().kind, "not_found");
    }

    #[test]
    fn a_terminal_is_found_by_address_first_then_by_either_name() {
        // t2 is in the background; an entry is called what t2 is; one is called `t1`.
        let l = json!({"items": [item("A0000000", "work", "t1"), item("B0000000", "api", "t3"),
            item("C0000000", "t1", "t4"), item("E0000000", "", "t5")]});
        let live = [
            json!({"address": "t1", "name": "shell"}),
            json!({"address": "t2", "name": "api"}),
            json!({"address": "t5", "name": "loose"}),
            json!({"address": "t6", "name": "bg"}),
        ];
        let find = |given: &str| find_terminal(&l, &live, given).map(|(i, a)| (text(&i["id"]).to_string(), a));
        for (given, id, address) in [
            ("t1", "A0000000", "t1"), // not the entry called t1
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
    fn a_terminal_is_held_by_whoever_is_not_asking() {
        let l = |owner: Value, caller: Value| json!({"caller": caller, "owners": {"S1": owner}, "items": [item("S1", "work", "t3")]});
        let who = |l: Value, t: &str| held(&l, &json!(t)).map(|(_, who)| who);
        let (phone, mac) = (json!("0123456789"), json!("abcdef"));
        // This machine's user: theirs unless a device took it.
        assert_eq!(who(l(Value::Null, Value::Null), "t3"), None);
        assert_eq!(who(l(phone.clone(), Value::Null), "t3").unwrap(), "Device 01234567\u{2026}");
        assert_eq!(who(l(phone.clone(), Value::Null), "t4"), None, "in the background: anyone's");
        // A device: only what it took.
        assert_eq!(who(l(mac.clone(), mac.clone()), "t3"), None);
        assert_eq!(who(l(Value::Null, mac.clone()), "t3").unwrap(), "That machine's user");
        assert_eq!(who(l(phone, mac), "t3").unwrap(), "Device 01234567\u{2026}");
    }

    /// A core that still keeps Spaces: nothing is changed or started there,
    /// attaching to what runs works, and `ls` says nothing about the list.
    #[test]
    fn a_core_without_the_list_is_told_apart_and_nothing_starts_there() {
        let sent = std::cell::RefCell::new(vec![]);
        let call = |method: &str, _: Value| {
            sent.borrow_mut().push(method.to_string());
            Ok(match method {
                "layout.get" => json!({"version": 1, "spaces": [], "unplaced": [], "owners": {}}),
                _ => json!({"terminals": [{"address": "t1", "state": "live"}]}),
            })
        };
        let kind = |r: Result<Out, RpcError>| r.err().unwrap().kind;
        assert_eq!(kind(takeover("t1".into(), &call)), "core_outdated");
        assert_eq!(kind(rename("t1".into(), "x".into(), &call)), "core_outdated");
        assert_eq!(kind(close("t1".into(), false, &call)), "core_outdated");
        assert_eq!(new_terminal(None, json!({}), false, &call).unwrap_err().kind, "core_outdated");
        let mut rows = json!({"terminals": [{"address": "t1", "state": "live"}]});
        place_rows(&mut rows, &call);
        assert!(rows["terminals"][0].get("item").is_none());
        assert!(sent.borrow().iter().all(|m| ["layout.get", "terminal.list"].contains(&m.as_str())), "{sent:?}");
    }

    /// Closing ends programs: only what was read (and asked about) is closed,
    /// and it is read again where that changed.
    #[test]
    fn a_terminal_is_closed_as_it_was_read_or_read_again() {
        let sent = std::cell::RefCell::new(vec![]);
        let call = |method: &str, p: Value| match method {
            "layout.get" => {
                let mut i = item("A0000000", "work", "t1");
                i["generation"] = json!(3 + sent.borrow().len());
                Ok(json!({"items": [i]}))
            }
            "layout.close" => {
                sent.borrow_mut().push(p["expected"].clone());
                if sent.borrow().len() == 1 { Err(RpcError::new("conflict", "", "")) } else { Ok(json!({})) }
            }
            _ => Ok(json!({"terminals": [{"address": "t1", "state": "live"}]})),
        };
        assert!(close("t1".into(), false, &call).is_ok());
        let expected = |generation: u64| json!([{"id": "A0000000", "generation": generation}]);
        assert_eq!(sent.into_inner(), [expected(3), expected(4)]);
    }

    /// `ls` says who has a terminal and where it is, and nothing about one
    /// that is neither in the list nor in the background (it is closing).
    #[test]
    fn ls_says_where_a_terminal_is_and_who_has_it() {
        let l = json!({"items": [item("A0000000", "", "t1"), item("B0000000", "web", "t2")],
            "background": [{"address": "t3"}], "owners": {"B0000000": "0123456789"}});
        let mut rows = json!({"terminals": [{"address": "t2", "state": "live"}, {"address": "t3", "state": "live"},
            {"address": "t4", "state": "live"}, {"address": "t1", "state": "finished"}]});
        let mine = |l: &Value| {
            let mut rows = rows.clone();
            place_rows(&mut rows, &|_, _| Ok(l.clone()));
            rows["terminals"][0]["item"]["mine"].clone()
        };
        let mut from = l.clone();
        for (caller, own) in [(json!("0123456789"), true), (json!("9999999999"), false), (Value::Null, false)] {
            from["caller"] = caller;
            assert_eq!(mine(&from), own);
        }
        place_rows(&mut rows, &|_, _| Ok(l.clone()));
        let rows = rows["terminals"].as_array().unwrap();
        assert_eq!((&rows[0]["item"]["place"], &rows[0]["item"]["owner"]), (&json!(2), &json!("0123456789")));
        assert_eq!(rows[1].get("item"), Some(&Value::Null));
        assert!(rows[2].get("item").is_none() && rows[3].get("item").is_none());
    }

    /// A core that starts the terminal but cannot show it.
    #[test]
    fn a_terminal_no_device_could_show_is_ended_or_named() {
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
