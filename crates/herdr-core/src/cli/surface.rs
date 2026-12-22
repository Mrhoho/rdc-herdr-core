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
    /// Upstream's, done Nearshell's way for a person at a terminal: what it
    /// starts goes into a Space. Scripts and `--json` get upstream's.
    Changed,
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

/// A command with subcommands is one row, or `<command> <subcommand>` for
/// each. Bare `nhc` is not a command; its `new` is as `open`.
pub(super) const SURFACE: &[(&str, Class)] = &[
    ("run", Changed),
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
    ("file", Kept),
    ("templates", Kept),
    ("server start", Kept),
    ("server status", Kept),
    ("server restart", Kept),
    ("server stop", Confirmed),
    ("open", Added),
    ("space", Added),
    ("tab", Added),
    ("pane", Added),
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

/// Asks at this terminal. Anything but yes is no; no answer at all (Ctrl+D) cancels.
pub(super) fn confirmed(question: &str) -> Result<bool, RpcError> {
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
            let prefix = format!("{name} ");
            if SURFACE.iter().any(|(n, _)| n.starts_with(&prefix)) {
                commands.extend(c.get_subcommands().map(|sub| format!("{prefix}{}", sub.get_name())));
            } else {
                commands.push(name);
            }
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
