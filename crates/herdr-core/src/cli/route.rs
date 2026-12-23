//! Which core a command runs on: this machine's, or another machine's
//! (`-m <machine>`, or an address such as `box/t7` or `--on box` naming a
//! machine that is not this one, when `machine_connect` is configured).
//! A command runs on one core: addresses and `--on` then name that machine's
//! own terminals, with the machine's part taken off.

use super::*;

/// A place in a command that may name a machine.
pub(super) enum Slot<'a> {
    /// A terminal address (`box/t7`).
    Address(&'a mut String),
    /// A pane: its terminal's address (`box/t7`), its name or the start of
    /// its id. A name may hold a `/`: only `<machine>/<terminal id>` names
    /// a machine.
    Pane(&'a mut String),
    MaybeAddress(&'a mut Option<String>),
    /// `--on <machine>`.
    On(&'a mut Option<String>),
}

impl Slot<'_> {
    /// The machine this slot names, if it names one.
    fn machine(&self) -> Option<&str> {
        match self {
            Slot::Address(a) => prefix(a),
            Slot::Pane(a) => prefix(a).filter(|m| crate::terminals::id_shaped(&a[m.len() + 1..])),
            Slot::MaybeAddress(a) => a.as_deref().and_then(prefix),
            Slot::On(on) => on.as_deref(),
        }
    }

    /// Takes `machine` off: what is left names that machine's own.
    fn strip(&mut self, machine: &str) {
        let local = |a: &str| a.split_once('/').filter(|(m, _)| *m == machine).map(|(_, rest)| rest.to_string());
        match self {
            Slot::Address(a) | Slot::Pane(a) => {
                if let Some(rest) = local(a) {
                    **a = rest;
                }
            }
            Slot::MaybeAddress(a) => {
                if let Some(rest) = a.as_deref().and_then(local) {
                    **a = Some(rest);
                }
            }
            Slot::On(on) => {
                if on.as_deref() == Some(machine) {
                    **on = None;
                }
            }
        }
    }
}

/// The machine an address starts with: a machine's name (or a core's id)
/// before its first `/`, nothing else.
fn prefix(address: &str) -> Option<&str> {
    let (m, _) = address.split_once('/')?;
    (crate::addr::check_machine_name(m).is_ok() || crate::addr::id_like(m)).then_some(m)
}

fn slots(cmd: &mut Cmd) -> Vec<Slot<'_>> {
    use Slot::*;
    match cmd {
        Cmd::Run(p) => vec![On(&mut p.on)],
        Cmd::Exec(p) => vec![On(&mut p.on)],
        Cmd::File { action: file::FileCmd::Stat(p) } => vec![MaybeAddress(&mut p.terminal)],
        Cmd::File { action: file::FileCmd::Read(p) } => vec![On(&mut p.at.on)],
        Cmd::File { action: file::FileCmd::Write(p) } => vec![On(&mut p.at.on)],
        Cmd::File { action: file::FileCmd::Edit(p) } => vec![On(&mut p.at.on)],
        Cmd::Get(p) | Cmd::Kill(p) | Cmd::Rm(p) => vec![Address(&mut p.terminal)],
        Cmd::Label(p) => vec![Address(&mut p.terminal)],
        Cmd::Keep(p) => vec![Address(&mut p.terminal)],
        Cmd::Send(p) => vec![Address(&mut p.terminal)],
        Cmd::Wait(p) => vec![MaybeAddress(&mut p.terminal)],
        Cmd::Keys(p) => vec![Address(&mut p.terminal)],
        Cmd::Interrupt(p) => vec![Address(&mut p.terminal)],
        Cmd::Attach(p) => vec![Address(&mut p.terminal)],
        Cmd::Read(p) => vec![Address(&mut p.terminal)],
        Cmd::Put(p) => vec![Address(&mut p.terminal)],
        Cmd::Events(p) => vec![MaybeAddress(&mut p.terminal)],
        Cmd::Open { run, .. } => vec![On(&mut run.on)],
        Cmd::Pane { action } => layout::pane_slots(action),
        Cmd::Takeover { terminal }
        | Cmd::Rename { terminal, .. }
        | Cmd::Close { terminal }
        | Cmd::Show { terminal, .. } => vec![Pane(terminal)],
        Cmd::Mv { terminal, before } => std::iter::once(terminal).chain(before).map(Pane).collect(),
        _ => Vec::new(),
    }
}

/// What `-m` cannot run: this machine's own core and its tools.
fn local_only(cmd: &Cmd) -> Option<&'static str> {
    Some(match cmd {
        Cmd::BuildInfo => "build-info",
        Cmd::Server { action: ServerCmd::Status } => return None,
        Cmd::Server { .. } => "server",
        Cmd::Update { .. } => "update",
        Cmd::Machine { .. } => "machine",
        Cmd::Connect { .. } => "connect",
        #[cfg(not(feature = "managed"))]
        Cmd::Install { .. } => "install",
        Cmd::Serve { .. } => "serve",
        Cmd::Hold { .. } => "hold",
        _ => return None,
    })
}

fn cross_machine() -> RpcError {
    RpcError::new(
        "cross_machine",
        "a command runs on one machine: these name two",
        format!("run one {CLI_NAME} command per machine"),
    )
}

/// Whether the command names a machine anywhere (an address with one, or `--on`).
pub(super) fn names_a_machine(cmd: &mut Option<Cmd>) -> bool {
    cmd.as_mut().map(slots).unwrap_or_default().iter().any(|s| s.machine().is_some())
}

/// This core's id and name as it keeps them, if it has started once.
fn here(paths: &Paths) -> (Option<String>, Option<String>) {
    let saved: Option<Value> = crate::paths::read_state(&paths.state.join("core.json")).ok().flatten();
    let field = |k: &str| saved.as_ref().and_then(|v| v[k].as_str()).map(String::from);
    (field("id"), field("name"))
}

/// Decides the core `cmd` runs on and makes its addresses that core's own.
/// `given`: `-m`. Returns the machine, if not this one.
pub(super) fn route(given: Option<String>, cmd: &mut Option<Cmd>, paths: &Paths) -> Result<Option<String>, RpcError> {
    let machine = decide(given, cmd, || crate::machine_link::configured(paths).is_some(), || here(paths))?;
    if let Some(m) = &machine {
        crate::machine_link::set(m)?;
    }
    Ok(machine)
}

/// `route` without its side: `configured` says whether machines can be
/// reached, `here` this core's id and name.
fn decide(
    given: Option<String>,
    cmd: &mut Option<Cmd>,
    configured: impl FnOnce() -> bool,
    here: impl FnOnce() -> (Option<String>, Option<String>),
) -> Result<Option<String>, RpcError> {
    if let (Some(_), Some(what)) = (&given, cmd.as_ref().and_then(local_only)) {
        return Err(RpcError::new(
            "usage",
            format!("-m runs commands on another machine's terminals; {what} is this machine's own"),
            format!("run {CLI_NAME} {what} without -m"),
        ));
    }
    let mut slots = cmd.as_mut().map(slots).unwrap_or_default();
    let named: Vec<String> = slots.iter().filter_map(|s| s.machine().map(String::from)).collect();
    let machine = match given {
        Some(m) => {
            crate::addr::check_machine_name(&m)?;
            if named.iter().any(|n| *n != m) {
                return Err(cross_machine());
            }
            m
        }
        None => {
            if named.is_empty() || !configured() {
                return Ok(None);
            }
            let (id, name) = here();
            let local = |n: &str| Some(n) == id.as_deref() || Some(n) == name.as_deref();
            let mut remote = named.iter().filter(|n| !local(n));
            let Some(m) = remote.next().cloned() else { return Ok(None) };
            if remote.any(|n| *n != m) || named.iter().any(|n| local(n)) {
                return Err(cross_machine());
            }
            m
        }
    };
    for slot in &mut slots {
        slot.strip(&machine);
    }
    Ok(Some(machine))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Cmd> {
        Cli::try_parse_from([CLI_NAME].iter().chain(args)).unwrap().cmd
    }

    fn terminal(cmd: &Option<Cmd>) -> String {
        match cmd {
            Some(Cmd::Send(p)) => p.terminal.clone(),
            Some(Cmd::Attach(p)) => p.terminal.clone(),
            _ => panic!("not a terminal command"),
        }
    }

    /// The decision for a core called `mac` (id 0123…), with machines
    /// reachable when `connect`.
    fn decide(given: Option<&str>, args: &[&str], connect: bool) -> (Result<Option<String>, String>, Option<Cmd>) {
        let mut cmd = parse(args);
        let here = || (Some("0123456789abcdef0123456789abcdef".to_string()), Some("mac".to_string()));
        let r = super::decide(given.map(String::from), &mut cmd, || connect, here).map_err(|e| e.kind);
        (r, cmd)
    }

    #[test]
    fn addresses_go_to_their_machine_and_lose_its_part() {
        // A machine's address, past t9 too: only split at the first '/'.
        for (address, local) in [("box/t1b", "t1b"), ("box/ta", "ta"), ("box/reviewer", "reviewer")] {
            let (r, cmd) = decide(None, &["send", address, "hi"], true);
            assert_eq!(r, Ok(Some("box".into())));
            assert_eq!(terminal(&cmd), local);
        }
        // This core by name or id: here, unchanged (this core takes them).
        for address in ["mac/t3", "0123456789abcdef0123456789abcdef/t3", "t3"] {
            let (r, cmd) = decide(None, &["send", address, "hi"], true);
            assert_eq!(r, Ok(None), "{address}");
            assert_eq!(terminal(&cmd), address);
        }
        // Without machine_connect: as before (the core answers machine_unknown).
        let (r, cmd) = decide(None, &["send", "box/t3", "hi"], false);
        assert_eq!(r, Ok(None));
        assert_eq!(terminal(&cmd), "box/t3");
        // -m: the same machine's prefix goes, any other is a second machine.
        let (r, cmd) = decide(Some("box"), &["attach", "box/t1b"], true);
        assert_eq!((r, terminal(&cmd)), (Ok(Some("box".into())), "t1b".to_string()));
        let (r, cmd) = decide(Some("box"), &["attach", "t1b"], true);
        assert_eq!((r, terminal(&cmd)), (Ok(Some("box".into())), "t1b".to_string()));
        assert_eq!(decide(Some("box"), &["attach", "far/t1"], true).0, Err("cross_machine".into()));
        assert_eq!(decide(Some("box"), &["attach", "mac/t1"], true).0, Err("cross_machine".into()));
        assert_eq!(decide(Some("Box"), &["ls"], true).0, Err("invalid_params".into()));
    }

    #[test]
    fn on_is_the_same_as_m_and_two_machines_in_one_command_are_refused() {
        let (r, cmd) = decide(None, &["run", "--on", "box", "--bg", "sleep", "9"], true);
        assert_eq!(r, Ok(Some("box".into())));
        assert!(matches!(cmd, Some(Cmd::Run(p)) if p.on.is_none() && p.argv == ["sleep", "9"]));
        let (r, cmd) = decide(None, &["open", "--on", "box", "--name", "w"], true);
        assert_eq!(r, Ok(Some("box".into())));
        assert!(matches!(cmd, Some(Cmd::Open { run, .. }) if run.on.is_none()));
        assert_eq!(decide(None, &["mv", "box/t1", "--before", "far/t2"], true).0, Err("cross_machine".into()));
        let (r, cmd) = decide(None, &["mv", "box/t1", "--before", "box/t2"], true);
        assert_eq!(r, Ok(Some("box".into())));
        assert!(
            matches!(cmd, Some(Cmd::Mv { terminal, before }) if terminal == "t1" && before.as_deref() == Some("t2"))
        );
        let (r, _) = decide(None, &["run", "--on", "mac", "true"], true);
        assert_eq!(r, Ok(None), "this machine's own name");
        assert_eq!(decide(None, &["pane", "swap", "box/t1", "far/t2"], true).0, Err("cross_machine".into()));
        assert_eq!(decide(None, &["pane", "swap", "box/t1", "mac/t2"], true).0, Err("cross_machine".into()));
        let (r, cmd) = decide(None, &["pane", "swap", "box/t1", "box/t1b"], true);
        assert_eq!(r, Ok(Some("box".into())));
        assert!(
            matches!(cmd, Some(Cmd::Pane { action: layout::PaneCmd::Swap { pane, other } }) if pane == "t1" && other == "t1b")
        );
        assert_eq!(decide(Some("box"), &["run", "--on", "far", "true"], true).0, Err("cross_machine".into()));
    }

    #[test]
    fn m_is_found_anywhere_and_a_program_keeps_its_own_m() {
        let cli = Cli::try_parse_from([CLI_NAME, "send", "-m", "box", "t1", "hi"]).unwrap();
        assert_eq!(cli.machine.as_deref(), Some("box"));
        let cli = Cli::try_parse_from([CLI_NAME, "run", "grep", "-m", "1", "x"]).unwrap();
        assert_eq!(cli.machine, None);
        assert!(matches!(cli.cmd, Some(Cmd::Run(p)) if p.argv == ["grep", "-m", "1", "x"]));
        let cli = Cli::try_parse_from([CLI_NAME, "--machine", "box", "ls"]).unwrap();
        assert_eq!(cli.machine.as_deref(), Some("box"));
        // A subcommand's own `machine` argument is not -m.
        let cli = Cli::try_parse_from([CLI_NAME, "machine", "update", "far"]).unwrap();
        assert_eq!(cli.machine, None);
        let cli = Cli::try_parse_from([CLI_NAME, "machine", "rm", "far"]).unwrap();
        assert_eq!(cli.machine, None);
    }

    #[test]
    fn this_machines_own_commands_are_refused_with_m() {
        for args in [&["server", "stop"][..], &["update"], &["machine", "ls"], &["connect"], &["build-info"]] {
            assert_eq!(decide(Some("box"), args, true).0, Err("usage".into()), "{args:?}");
        }
        assert_eq!(decide(Some("box"), &["server", "status"], true).0, Ok(Some("box".into())));
    }

    /// Which names `-m` takes: whatever gives machines their names for
    /// `-m` must give only these (the same vectors are kept there).
    #[test]
    fn machine_names_are_the_ones_a_mac_service_gives() {
        let (long, longer, hex) = ("z".repeat(32), "z".repeat(33), "a".repeat(32));
        for good in ["rohan", "can-desktop", "w_2.b", "1.2.3.4", "tmp", "tty", "t3po", "t0", &long, "machine-2", "t"] {
            assert!(crate::addr::check_machine_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "Rohan",
            "a b",
            "a/b",
            "-x",
            ".x",
            "t7",
            "t1b",
            "t9zzzzzzzzzz",
            "caf\u{e9}",
            "$x",
            &longer,
            "0123456789abcdef0123456789abcdef",
            &hex,
            "ta;x",
            "a\n",
        ] {
            assert!(crate::addr::check_machine_name(bad).is_err(), "{bad}");
        }
    }

    /// A pane's name may hold a `/`: only `<machine>/<terminal id>` names a
    /// machine there; a terminal's address needs a machine's name before it.
    #[test]
    fn only_a_machines_name_before_the_slash_names_a_machine() {
        let pane = |args: &[&str]| decide(None, args, true).0;
        assert_eq!(pane(&["pane", "rm", "box/t7"]), Ok(Some("box".into())));
        assert_eq!(pane(&["pane", "rm", "build/test"]), Ok(None), "a pane's name");
        assert_eq!(pane(&["pane", "zoom", "a b/t7"]), Ok(None));
        assert_eq!(pane(&["pane", "swap", "box/t1b", "Box/t2"]), Ok(Some("box".into())));
        let (r, cmd) = decide(None, &["send", "Box/t1", "x"], true);
        assert_eq!((r, terminal(&cmd)), (Ok(None), "Box/t1".into()), "not a machine's name: this core's to answer");
        assert_eq!(decide(None, &["send", "box/t1", "x"], true).0, Ok(Some("box".into())));
    }

    #[test]
    fn this_cores_identity_is_read_from_its_state() {
        let dir = std::env::temp_dir().join(format!("route-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = Paths {
            socket: dir.join("s"),
            holder_socket: dir.join("h"),
            state: dir.clone(),
            config: dir.join("c.toml"),
        };
        assert_eq!(here(&p), (None, None), "never started");
        std::fs::write(dir.join("core.json"), r#"{"id":"abc","name":"mac","machine_id":"x"}"#).unwrap();
        assert_eq!(here(&p), (Some("abc".into()), Some("mac".into())));
        assert!(crate::machine_link::configured(&p).is_none());
        std::fs::write(dir.join("c.toml"), "machine_connect = ['/bin/x', '{machine}']\n").unwrap();
        assert_eq!(crate::machine_link::configured(&p).unwrap(), ["/bin/x", "{machine}"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
