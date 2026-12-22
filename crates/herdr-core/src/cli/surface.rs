//! Which of the commands `nhc` offers, hides or refuses. The commands are the
//! same code as `hc`'s; only a Nearshell build reads this table. Every
//! command must be in it: one that comes from upstream fails the test here
//! until someone decides.

use super::*;

/// What Nearshell does with a command.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Class {
    /// As upstream.
    Kept,
    /// Nearshell's own.
    Added,
    /// Works as ever, for programs: left out of the help.
    Hidden,
    /// Refused with a fixed error saying what to use instead; left out of the help.
    Refused,
    /// Asks a person at a terminal first; scripts and `--json` are not asked.
    Confirmed,
}
use Class::*;

/// A command with subcommands has a row for each, `<command> <subcommand>`,
/// unless all of it is hidden or refused. Bare `nhc` is not a command; its `new` does as `open` does.
pub(super) const SURFACE: &[(&str, Class)] = &[
    ("run", Kept),
    ("ls", Kept),
    ("get", Kept),
    ("attach", Kept),
    ("read", Kept),
    ("kill", Kept),
    ("rm", Kept),
    ("label", Kept),
    ("keep", Kept),
    ("send", Kept),
    ("keys", Kept),
    ("interrupt", Kept),
    ("wait", Kept),
    ("put", Kept),
    ("exec", Kept),
    ("file read", Kept),
    ("file write", Kept),
    ("file edit", Kept),
    ("templates", Kept),
    ("server start", Kept),
    ("server status", Kept),
    ("server restart", Kept),
    ("server stop", Confirmed),
    ("open", Added),
    ("space ls", Added),
    ("space new", Added),
    ("space rename", Added),
    ("space rm", Added),
    ("space mv", Added),
    ("space take", Added),
    ("tab ls", Added),
    ("tab new", Added),
    ("tab rename", Added),
    ("tab rm", Added),
    ("pane split", Added),
    ("pane rm", Added),
    ("pane swap", Added),
    ("pane zoom", Added),
    ("pane rename", Added),
    ("pane mv", Added),
    ("takeover", Added),
    ("update", Refused),
    ("machine", Refused),
    ("connect", Hidden),
    ("serve", Hidden),
    ("hold", Hidden),
    #[cfg(not(feature = "managed"))]
    ("install", Hidden),
    ("build-info", Hidden),
    ("schema", Hidden),
    ("events", Hidden),
];

/// The command line with only what a person is offered in its help.
pub(super) fn offered(cmd: clap::Command) -> clap::Command {
    SURFACE
        .iter()
        .filter(|(_, class)| matches!(class, Hidden | Refused))
        .fold(cmd, |cmd, (name, _)| cmd.mut_subcommand(name, |c| c.hide(true)))
}

/// `server stop` typed by a person: every program in a terminal ends with it.
pub(super) fn confirm_stop(paths: &Paths) -> Result<(), RpcError> {
    if !can_ask() {
        return Ok(());
    }
    let Some(stream) = client::existing(paths)? else { return Ok(()) };
    let status = client::call(&stream, "server.status", json!({}))?;
    let ends = match status["live"].as_u64() {
        Some(0) => String::new(),
        Some(1) => " The program in its 1 live terminal ends.".into(),
        Some(n) => format!(" The programs in its {n} live terminals end."),
        None => " The programs in its terminals end.".into(),
    };
    if confirmed(&format!("Stop the core?{ends} (`{CLI_NAME} server restart` keeps them running.)"))? {
        return Ok(());
    }
    eprintln!("not stopped");
    Err(cancelled())
}

/// Whether a question would be seen: it goes to stderr.
pub(super) fn can_ask() -> bool {
    std::io::stderr().is_terminal()
}

/// Asks at this terminal. Anything but yes is no; no answer at all (Ctrl+D) cancels.
pub(super) fn confirmed(question: &str) -> Result<bool, RpcError> {
    // The picker before us left signals to its loop; nothing looks at them here.
    crate::platform::console::release_termination();
    if crate::attach::terminated() {
        return Err(cancelled());
    }
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).map_err(|e| RpcError::internal(e.to_string()))? == 0 {
        eprintln!();
        return Err(cancelled());
    }
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn every_command_is_classified_once() {
        let row = |name: &str| SURFACE.iter().filter(|(n, _)| *n == name).count();
        let mut commands = Vec::new();
        for c in Cli::command().get_subcommands() {
            let name = c.get_name().to_string();
            let whole = SURFACE.iter().any(|(n, class)| *n == name && matches!(class, Hidden | Refused));
            let subs = c.get_subcommands().map(|sub| format!("{name} {}", sub.get_name()));
            if whole || !c.has_subcommands() { commands.push(name) } else { commands.extend(subs) }
        }
        for c in &commands {
            assert_eq!(row(c), 1, "`{c}` must be in SURFACE once: decide what Nearshell does with it");
        }
        for (name, _) in SURFACE {
            assert!(commands.iter().any(|c| c == name), "SURFACE names `{name}`, which is no command");
        }
    }

    /// The help names what is offered and nothing else.
    #[test]
    fn help_offers_what_the_table_offers() {
        let help = crate::branding::text(HELP);
        let line = |name: &str| {
            help.lines().filter_map(|l| l.strip_prefix("  ")).any(|l| {
                let word = l.split_whitespace().next().unwrap_or_default();
                !l.starts_with(' ') && word.split('|').any(|w| w == name)
            })
        };
        let shown = command_names();
        for (name, class) in SURFACE {
            let name = name.split(' ').next().unwrap();
            let offered = !matches!(class, Hidden | Refused);
            assert_eq!(line(name), offered, "`{name}` in nhc --help");
            assert_eq!(shown.iter().any(|n| n == name), offered, "`{name}` in the command list");
        }
        assert!(crate::branding::text(SKILL).contains("nhc open"));
    }

    /// `help_nhc.txt` is written by hand beside upstream's `help.txt`. When a
    /// merge changes that one, carry over what holds for nhc too, then record
    /// its new digest here.
    #[test]
    fn upstreams_help_is_the_one_ours_was_checked_against() {
        use sha2::Digest;
        let upstream = include_str!("../help.txt").replace("\r\n", "\n");
        let digest: String = sha2::Sha256::digest(upstream).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            digest, "1f0856a2c1d087f6c90025719462df8a8dfc8cfa67126f2ee009e4169bfc128e",
            "help.txt changed: compare it with help_nhc.txt, then update this digest"
        );
    }

    #[test]
    fn hidden_commands_still_parse_as_their_callers_write_them() {
        let device = "d".repeat(64);
        for args in [
            &["build-info", "--json"][..],
            &["connect"],
            &["connect", "--device", &device, "--role", "admin", "--watch"],
            &["serve"],
            &["hold", "--socket", "/s"],
            &["events", "--json"],
            &["schema"],
            #[cfg(feature = "managed")]
            &["serve", "--launchd"],
            #[cfg(not(feature = "managed"))]
            &["--json", "install", "--from", "/f", "--expect", "00"],
            #[cfg(not(feature = "managed"))]
            &["--json", "install", "--plan", "--expect", "00"],
        ] {
            let parsed = command().try_get_matches_from([&[CLI_NAME], args].concat());
            assert!(parsed.is_ok(), "{args:?}: {}", parsed.unwrap_err());
        }
    }
}
