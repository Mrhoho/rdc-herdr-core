//! `hc`: one API call per command. Tables for people, JSON when piped or `--json`.

use crate::api::{
    AttachParams, ExecParams, InterruptParams, KeysParams, LabelParams, ListParams, PutParams, ReadParams, RunParams,
    SendParams, SubscribeParams, TerminalParams, WaitParams,
};
use crate::branding::COMMAND as CLI_NAME;
use crate::client;
use crate::paths::Paths;
use crate::picker;
use crate::rpc::RpcError;
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};

mod file;
#[cfg(feature = "nearshell")]
mod layout;
#[cfg(not(feature = "nearshell"))]
mod machine;
#[cfg(feature = "managed")]
mod managed;
mod output;
#[cfg(all(unix, feature = "nearshell"))]
mod route;
mod run;
mod server;
#[cfg(feature = "nearshell")]
mod surface;
mod update;
use file::*;
#[cfg(not(feature = "nearshell"))]
use machine::*;
use output::*;
use run::*;
use server::*;
use update::*;

#[derive(Parser)]
#[command(name = crate::branding::COMMAND, version, about = "herdr-core: a terminal runtime for coding agents")]
struct Cli {
    /// JSON output even in a terminal.
    #[arg(long, global = true)]
    json: bool,
    /// Run the command on another machine's core (`machine_connect` in the
    /// config reaches it); its addresses are that machine's own.
    #[cfg(all(unix, feature = "nearshell"))]
    // Its own id: subcommands have arguments called `machine` (machine update <machine>).
    #[arg(id = "global_machine", short = 'm', long = "machine", global = true, value_name = "MACHINE")]
    machine: Option<String>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print this binary's build identity without connecting to a core.
    BuildInfo,
    /// Start a program, or a template by name with its task: hc run reviewer "review src/x.rs".
    Run(RunParams),
    /// List live terminals.
    Ls(ListParams),
    /// Show one terminal.
    Get(TerminalParams),
    /// End a terminal's program (hangup, then escalate).
    Kill(TerminalParams),
    /// Remove a finished terminal.
    Rm(TerminalParams),
    /// Set labels (key=value; key= removes).
    Label(LabelParams),
    /// Keep a live terminal after loss (--off disables).
    Keep(crate::api::KeepParams),
    /// Paste text into a terminal and press Enter (waits for a person's unfinished draft).
    Send(SendParams),
    /// Wait for your children (--children any) or one terminal; a message to you also ends it.
    Wait(WaitParams),
    /// Press named keys (enter, esc, up, ctrl+c, alt+x, f5, a...).
    Keys(KeysParams),
    /// Press the stop key and report what happened.
    Interrupt(InterruptParams),
    /// Put this terminal on a core terminal (detach: ctrl+\).
    Attach(AttachParams),
    /// Print a terminal's screen and history.
    Read(ReadParams),
    /// Send a local file beside a terminal (on its machine); prints where it landed.
    Put(PutParams),
    /// Run one program without a terminal, here or on a machine: exactly what it wrote, and its exit code.
    Exec(ExecParams),
    /// List a folder, or read, write or edit a file here or on a machine: an agent's hands there.
    File {
        #[command(subcommand)]
        action: FileCmd,
    },
    /// Start, stop or inspect the core.
    Server {
        #[command(subcommand)]
        action: ServerCmd,
    },
    /// Other machines, reached over ssh.
    #[cfg(not(feature = "nearshell"))]
    Machine {
        #[command(subcommand)]
        action: MachineCmd,
    },
    /// Nearshell keeps machines in its node service, not here: whatever
    /// follows, this says where they went.
    #[cfg(feature = "nearshell")]
    #[command(hide = true, disable_help_flag = true)]
    Machine {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        _rest: Vec<String>,
    },
    /// Panes of a terminal in the list: each shows a program.
    #[cfg(feature = "nearshell")]
    Pane {
        #[command(subcommand)]
        action: layout::PaneCmd,
    },
    /// Take a terminal back from the device that has it: only this machine's
    /// user types into it then.
    #[cfg(feature = "nearshell")]
    Takeover {
        /// The terminal: its address, a name (as `ls` or your devices show
        /// it), or the start of its id.
        terminal: String,
    },
    /// Rename a terminal in the list your devices show.
    #[cfg(feature = "nearshell")]
    Rename {
        /// The terminal: its address, a name, or the start of its id.
        terminal: String,
        /// Its new name (empty: named after its folder again).
        name: String,
    },
    /// Close a terminal in the list: the programs in all its panes end.
    #[cfg(feature = "nearshell")]
    Close {
        /// The terminal: its address, a name, or the start of its id.
        terminal: String,
    },
    /// Move a terminal in the list (default: to the end).
    #[cfg(feature = "nearshell")]
    Mv {
        /// The terminal: its address, a name, or the start of its id.
        terminal: String,
        /// The terminal it goes before.
        #[arg(long)]
        before: Option<String>,
    },
    /// Put a terminal that runs in the background in the list your devices show.
    #[cfg(feature = "nearshell")]
    Show {
        /// The terminal: its address or its name.
        terminal: String,
        /// Its name in the list (default: its own, else its folder's).
        #[arg(long)]
        name: Option<String>,
    },
    /// Start a program (default: the shell) in a new terminal your devices
    /// show too, and attach to it.
    #[cfg(feature = "nearshell")]
    Open {
        /// The terminal's name (default: its folder's).
        #[arg(long)]
        name: Option<String>,
        /// Don't attach: start it and print its address. Works in scripts.
        #[arg(long)]
        bg: bool,
        #[command(flatten)]
        run: layout::NewPane,
    },
    /// Follow fact changes as they happen (one JSON line each when piped).
    Events(SubscribeParams),
    /// Templates you can run by name (~/.config/herdr-core/templates).
    Templates,
    /// Swap this hc for another build and restart (terminals keep running).
    Update {
        /// A herdr-core binary to use (default: download the latest release).
        #[arg(long, value_name = "FILE", conflicts_with = "version")]
        from: Option<std::path::PathBuf>,
        /// At least this release (`0.1.4`): nothing changes when this hc is
        /// already that or newer.
        #[arg(long, value_name = "X.Y.Z", value_parser = release_version)]
        version: Option<String>,
        /// Allow an older version (saved state only moves forward), or a
        /// release of another protocol generation.
        #[arg(long)]
        force: bool,
    },
    /// Every API method with its JSON Schema, for app builders.
    Schema,
    /// Speak the protocol over stdin/stdout (`ssh box hc connect`).
    Connect {
        /// The hc session to reach, like HC_SESSION (one command that reads
        /// the same in sh, cmd and PowerShell).
        #[arg(long)]
        session: Option<String>,
        /// The device the other side is (its key's fingerprint), declared
        /// before any of its bytes; the host node passes it.
        #[cfg(feature = "nearshell")]
        #[arg(long, requires = "role", hide = true)]
        device: Option<String>,
        /// That device's role: admin or member.
        #[cfg(feature = "nearshell")]
        #[arg(long, requires = "device", hide = true)]
        role: Option<String>,
        /// The other side only watches notifications and the list (`connection.declare` `watch`).
        #[cfg(feature = "nearshell")]
        #[arg(long, requires = "device", hide = true)]
        watch: bool,
    },
    /// Puts this copy of the remote core in place: the installer runs it on
    /// the copy it wrote (`--from`, under `<root>/bin`). With `--plan`, only
    /// says what installing the build `--expect` names would do here.
    #[cfg(all(feature = "nearshell", not(feature = "managed")))]
    #[command(hide = true)]
    Install {
        #[arg(long, required_unless_present = "plan")]
        from: Option<std::path::PathBuf>,
        /// The build the installer wrote, as hex of its build-info JSON.
        #[arg(long)]
        expect: String,
        /// Decide only: compare the build `--expect` names with the installed
        /// file and the running core; start, write and lock nothing.
        #[arg(long, conflicts_with = "from")]
        plan: bool,
    },
    #[command(hide = true)]
    Serve {
        /// Started by the core's launch agent (Nearshell).
        #[cfg(feature = "managed")]
        #[arg(long)]
        launchd: bool,
        /// The program launchd ran, which stepped over to the installed copy.
        #[cfg(feature = "managed")]
        #[arg(long, requires = "launchd")]
        via: Option<std::path::PathBuf>,
    },
    #[command(hide = true)]
    Hold {
        #[arg(long)]
        socket: std::path::PathBuf,
    },
}

#[cfg(not(feature = "nearshell"))]
const HELP: &str = include_str!("help.txt");
#[cfg(feature = "nearshell")]
const HELP: &str = include_str!("help_nhc.txt");
const SKILL: &str = include_str!("SKILL.md");

/// Every command a person or agent can type (for checking the help names them all).
pub fn command_names() -> Vec<String> {
    command()
        .get_subcommands()
        .filter(|c| !c.is_hide_set() && c.get_name() != "help")
        .map(|c| c.get_name().to_string())
        .collect()
}

/// The command line as this build names and offers it.
fn command() -> clap::Command {
    use clap::CommandFactory;
    let cmd = branded_command(Cli::command());
    #[cfg(feature = "nearshell")]
    let cmd = surface::offered(cmd);
    cmd
}

// Clap derives help from doc comments; brand that authored text before parsing.
fn branded_command(mut cmd: clap::Command) -> clap::Command {
    if !cfg!(feature = "nearshell") {
        return cmd;
    }
    if let Some(text) = cmd.get_about() {
        let text = crate::branding::text(&text.to_string());
        cmd = cmd.about(text);
    }
    if let Some(text) = cmd.get_long_about() {
        let text = crate::branding::text(&text.to_string());
        cmd = cmd.long_about(text);
    }
    cmd = cmd.mut_args(|mut arg| {
        if let Some(text) = arg.get_help() {
            let text = crate::branding::text(&text.to_string());
            arg = arg.help(text);
        }
        if let Some(text) = arg.get_long_help() {
            let text = crate::branding::text(&text.to_string());
            arg = arg.long_help(text);
        }
        arg
    });
    cmd.mut_subcommands(branded_command)
}

pub fn main() -> i32 {
    let daemon = crate::platform::daemon_startup();
    client::remember_exe();
    let args: Vec<_> = if daemon { crate::platform::daemon_args() } else { std::env::args_os().skip(1).collect() };
    match args.iter().map(|a| a.to_str()).collect::<Vec<_>>().as_slice() {
        [Some("--help" | "-h" | "help")] => {
            print!("{}", crate::branding::text(HELP));
            return 0;
        }
        [Some("--skill")] => {
            print!("{}", crate::branding::text(SKILL));
            return 0;
        }
        [Some("--licenses")] => {
            print!("{}", include_str!("../THIRD-PARTY-NOTICES"));
            return 0;
        }
        _ => {}
    }
    // Before parsing we can only guess (for how to print a parse error).
    let piped = !std::io::stdout().is_terminal();
    use clap::FromArgMatches;
    let cli = match command()
        .try_get_matches_from(std::env::args_os().take(1).chain(args.iter().cloned()))
        .and_then(|m| Cli::from_arg_matches(&m))
    {
        Ok(cli) => cli,
        Err(e) if !e.use_stderr() || !(piped || args.iter().any(|a| a == "--json")) => e.exit(),
        Err(e) => return fail(&RpcError::new("usage", usage_message(&e), format!("see `{CLI_NAME} --help`")), true),
    };
    #[cfg(all(unix, feature = "nearshell"))]
    let machine = cli.machine.clone();
    // A template's trailing flags may include --json: parse them before choosing how to print.
    let (cmd, asked) = match cli.cmd {
        Some(Cmd::Run(p)) => match Paths::from_env().and_then(|paths| flags_after_task(&paths, p)) {
            Ok((p, trailing)) => (Some(Cmd::Run(p)), cli.json || trailing),
            Err(err) => return fail(&err, cli.json || piped),
        },
        cmd => (cmd, cli.json),
    };
    let json = asked || piped;
    // Another machine's core, by -m or by what the command names.
    #[cfg(all(unix, feature = "nearshell"))]
    let cmd = {
        let mut cmd = cmd;
        if (machine.is_some() || route::names_a_machine(&mut cmd))
            && let Err(err) = Paths::from_env().and_then(|paths| route::route(machine, &mut cmd, &paths))
        {
            return fail(&err, json);
        }
        cmd
    };
    let code = match run(cmd, json, asked) {
        Ok(Some(out)) => {
            print(&out, json);
            0
        }
        Ok(None) => 0,
        Err(err) => fail(&elsewhere(err), json),
    };
    #[cfg(all(unix, feature = "nearshell"))]
    crate::machine_link::finish();
    code
}

/// Whether this command runs on this machine's core (not on another
/// machine's, `-m`).
fn on_this_machine() -> bool {
    #[cfg(all(unix, feature = "nearshell"))]
    return crate::machine_link::name().is_none();
    #[cfg(not(all(unix, feature = "nearshell")))]
    true
}

/// An error from another machine's core, with hints that work from here.
fn elsewhere(err: RpcError) -> RpcError {
    #[cfg(all(unix, feature = "nearshell"))]
    if let Some(m) = crate::machine_link::name()
        && err.kind == "not_owner"
    {
        // Someone has that terminal there (its user, or another device): taking
        // it takes their input away, so it is the user's call, not a retry.
        let hint = format!(
            "someone there has that terminal (its user or another device): tell the user; only if they ask, {CLI_NAME} -m {m} takeover <terminal> (it takes input away from whoever has it)"
        );
        return RpcError { hint, ..err };
    }
    err
}

/// Clap's diagnostic without its usage footer, on one line: what is wrong and
/// what is missing, not just that something is.
fn usage_message(e: &clap::Error) -> String {
    let text = e.to_string();
    let lines = text.lines().take_while(|l| !l.starts_with("Usage:") && !l.starts_with("For more information"));
    let words: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
    words.join(" ").trim_start_matches("error: ").to_string()
}

/// What a command printed: its JSON result and the line a person reads.
struct Out {
    json: Value,
    human: String,
}

fn print(out: &Out, json: bool) {
    if json {
        #[cfg(all(unix, feature = "nearshell"))]
        if crate::machine_link::name().is_some() {
            // As the machine's core gave it, and which machine that was.
            println!("{}", crate::machine_link::raw(out.json.clone()));
            return;
        }
        println!("{}", out.json);
    } else {
        println!("{}", out.human);
    }
}

/// A core's `server.status`, as `server start`/`status`/`restart` print it.
fn status_out(r: Value) -> Out {
    let id = r["core"]["id"].as_str().unwrap_or("?");
    let human = format!(
        "core {} ({}) running, pid {}, up {}s",
        r["core"]["name"].as_str().unwrap_or("?"),
        id.get(..8).unwrap_or(id),
        r["pid"],
        r["uptime_ms"].as_u64().unwrap_or(0) / 1000
    );
    Out { json: r, human }
}

fn fail(err: &RpcError, json: bool) -> i32 {
    if err.kind == "cancelled" {
        // Esc in the picker: nothing to report.
    } else if json {
        let body = json!({"error": {"kind": err.kind, "message": err.message, "hint": err.hint}});
        eprintln!("{body}");
    } else {
        eprintln!("error: {}", err.message);
        if !err.hint.is_empty() {
            eprintln!("hint: {}", err.hint);
        }
    }
    err.exit_code()
}

fn interactive(json: bool) -> bool {
    !json && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// A call's result as the core gave it: its addresses are the core's own,
/// ready for the next call.
fn call(paths: &Paths, method: &str, params: Value) -> Result<Value, RpcError> {
    let stream = client::connect_or_start(paths)?;
    client::call(&stream, method, params).map_err(|e| client::explain_closed(paths, e))
}

/// A result for people to read: another machine's addresses as they paste
/// them (`box/t7`). Only for what is printed, never for the next call.
fn for_people(r: Value) -> Value {
    #[cfg(all(unix, feature = "nearshell"))]
    let r = crate::machine_link::shown(r);
    r
}

/// The given target, else a picker in a terminal, else an error naming the
/// candidates: live terminals, or with `finished` (for rm) finished ones.
fn target(paths: &Paths, given: Option<String>, json: bool, finished: bool) -> Result<String, RpcError> {
    if let Some(t) = given {
        return Ok(t);
    }
    // On another machine nothing here is meant: say which terminal there.
    if !on_this_machine() {
        return Err(RpcError::new(
            "address_required",
            "no terminal given: on another machine there is no current one",
            "give its address, like t7 (see ls)",
        ));
    }
    let list = call(paths, "terminal.list", json!({"all": finished}))?;
    let state = if finished { "finished" } else { "live" };
    let live: Vec<&Value> =
        list["terminals"].as_array().into_iter().flatten().filter(|t| t["state"] == state).collect();
    if interactive(json) {
        let live: Vec<Value> = live.into_iter().cloned().collect();
        let orders: Vec<_> = orders(&live).into_iter().map(|(name, ts)| (name, items(&ts, false))).collect();
        return picker::pick("which terminal?", &orders).ok_or_else(cancelled);
    }
    let names: Vec<String> = live
        .iter()
        .map(|t| match t["name"].as_str() {
            Some(name) => format!("{} ({name})", t["address"].as_str().unwrap_or("?")),
            None => t["address"].as_str().unwrap_or("?").to_string(),
        })
        .collect();
    let message = if names.is_empty() {
        format!("no terminal given, and none are {state}")
    } else {
        format!("which terminal? {}", names.join(", "))
    };
    Err(RpcError::new("needs_target", message, "pass an address like t7 or a name"))
}

fn cancelled() -> RpcError {
    RpcError::new("cancelled", "", "")
}

/// Bare `hc`: a picker with "new" on top in a terminal, an overview when piped.
fn bare(paths: &Paths, json: bool) -> Result<Option<Out>, RpcError> {
    let list = call(paths, "terminal.list", json!({}))?;
    if !interactive(json) {
        let mut r = list;
        r["commands"] = json!([
            &format!("{CLI_NAME} run <cmd>"),
            &format!("{CLI_NAME} ls"),
            &format!("{CLI_NAME} read <t>"),
            &format!("{CLI_NAME} attach <t>"),
            &format!("{CLI_NAME} --skill")
        ]);
        let human = table(&for_people(r.clone()));
        return Ok(Some(Out { json: r, human }));
    }
    let mut choices = vec![picker::Item {
        value: String::new(),
        mark: "\x1b[36m+\x1b[39m".into(),
        head: "new".into(),
        rest: "\x1b[2ma shell here\x1b[22m".into(),
        short: "a shell here".into(),
        tail: String::new(),
        parent: None,
    }];
    // A shell on each connected machine too (`+name`: no address starts with +),
    // but not on a temporary one: a sandbox is an agent's, not a place to go.
    let connected = list["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| on_this_machine() && m["state"] == "connected" && m["temporary"] != true);
    choices.extend(connected.filter_map(|m| m["name"].as_str()).map(|name| picker::Item {
        value: format!("+{name}"),
        mark: "\x1b[36m+\x1b[39m".into(),
        head: format!("new on {name}"),
        rest: "\x1b[2ma shell there, in its home\x1b[22m".into(),
        short: format!("a shell on {name}"),
        tail: String::new(),
        parent: None,
    }));
    let terminals = list["terminals"].as_array().map(Vec::as_slice).unwrap_or_default();
    let orders: Vec<_> = orders(terminals)
        .into_iter()
        .map(|(name, ts)| (name, choices.iter().cloned().chain(items(&ts, false)).collect()))
        .collect();
    let chosen = picker::pick("herdr-core", &orders).ok_or_else(cancelled)?;
    let address = if chosen.is_empty() {
        // Our shell if we have one, else the machine's own (Windows has no $SHELL).
        let argv: Vec<String> = std::env::var("SHELL").into_iter().filter(|s| !s.is_empty()).collect();
        // On another machine: its own shell, in its home.
        let run = if on_this_machine() { json!({"argv": argv, "cwd": here()}) } else { json!({}) };
        new_shell(paths, run)?
    } else if let Some(machine) = chosen.strip_prefix('+') {
        // No program: its own shell, whatever that is there.
        let r = call(paths, "terminal.run", json!({"on": machine}))?;
        r["address"].as_str().unwrap_or_default().to_string()
    } else {
        #[cfg(feature = "nearshell")]
        layout::offer_takeover(&chosen, &|method, params| call(paths, method, params))?;
        chosen
    };
    eprintln!("{}", crate::attach::run(paths, &address, false, 0).map_err(|e| client::explain_closed(paths, e))?);
    Ok(None)
}

/// The shell a person picked with "new"; Nearshell's devices show it too.
fn new_shell(paths: &Paths, run: Value) -> Result<String, RpcError> {
    #[cfg(feature = "nearshell")]
    return layout::new_shell(run, &|method, params| call(paths, method, params));
    #[cfg(not(feature = "nearshell"))]
    Ok(call(paths, "terminal.run", run)?["address"].as_str().unwrap_or_default().to_string())
}

/// `json`: print JSON (asked, or piped). `asked`: `--json` itself, not a
/// program's argument that happens to read `--json`.
fn run(cmd: Option<Cmd>, json: bool, asked: bool) -> Result<Option<Out>, RpcError> {
    if matches!(cmd, Some(Cmd::BuildInfo)) {
        let value = serde_json::to_value(crate::api::build_info()).expect("build identity serializes");
        return Ok(Some(Out { human: value.to_string(), json: value }));
    }
    // A nearshell core has one address: refused before anything is touched.
    #[cfg(feature = "nearshell")]
    if matches!(cmd, Some(Cmd::Connect { session: Some(_), .. })) {
        return Err(crate::paths::address_override());
    }
    // A remote core is replaced only by its own install (its lock and checks).
    #[cfg(all(feature = "nearshell", not(feature = "managed")))]
    if matches!(cmd, Some(Cmd::Update { .. })) {
        crate::branding::upstream_distribution()?;
    }
    // Launchd is a product core's only starter: refused before any path or lock.
    #[cfg(feature = "managed")]
    if let Some(Cmd::Serve { launchd, via }) = &cmd {
        managed::enter_serve(*launchd, via.as_deref())?;
    }
    let paths = Paths::from_env()?;
    if !matches!(&cmd, Some(Cmd::Serve { .. } | Cmd::Hold { .. } | Cmd::Connect { .. })) {
        crate::platform::legacy_bundle_notice(&paths.state);
    }
    let Some(cmd) = cmd else {
        return bare(&paths, json);
    };
    // Stopping ends every terminal: a person is asked, a script is not.
    #[cfg(feature = "nearshell")]
    if matches!(cmd, Cmd::Server { action: ServerCmd::Stop }) && interactive(json) {
        surface::confirm_stop(&paths)?;
    }
    #[cfg(feature = "managed")]
    if let Some(out) = managed::command(&paths, &cmd)? {
        return Ok(Some(out));
    }
    // Layout commands name panes from the layout itself: theirs stays raw.
    #[cfg(feature = "nearshell")]
    let raw = |method: &str, params: Value| call(&paths, method, params);
    // The rest only print what they get.
    let call = |method: &str, params: Value| call(&paths, method, params).map(for_people);
    let target = |given: Option<String>| target(&paths, given, json, false);
    // Commands that can open the picker take an empty target to mean "pick".
    let pick = |given: String| target((!given.is_empty()).then_some(given));
    let pick_finished = |given: String| crate::cli::target(&paths, (!given.is_empty()).then_some(given), json, true);
    Ok(Some(match cmd {
        Cmd::BuildInfo => unreachable!("handled before path resolution"),
        Cmd::Serve { .. } => {
            #[cfg(feature = "managed")]
            if let Err(e) = crate::owner::check_launch_env(&paths) {
                managed::launch_failed(e)?;
            }
            crate::platform::prepare_core();
            let code = crate::server::serve().map_err(crate::server::serve_error)?;
            // serve() has returned: its runtime, core and registry writers are gone.
            if code != 0 {
                std::process::exit(code);
            }
            return Ok(None);
        }
        #[cfg(all(feature = "nearshell", not(feature = "managed")))]
        Cmd::Install { from, expect, plan } => {
            let json = match from {
                Some(from) if !plan => crate::landing::land(&paths, &from, &expect)?,
                _ => crate::landing::plan(&paths, &expect)?,
            };
            Out { human: json.to_string(), json }
        }
        Cmd::Hold { socket } => {
            crate::holder::run(socket).map_err(|e| RpcError::internal(e.to_string()))?;
            return Ok(None);
        }
        Cmd::Attach(p) => {
            let terminal = pick(p.terminal)?;
            #[cfg(feature = "nearshell")]
            if interactive(json) && !p.observe {
                layout::offer_takeover(&terminal, &raw)?;
            }
            let message = crate::attach::run(&paths, &terminal, p.observe, p.history)
                .map_err(|e| client::explain_closed(&paths, e))?;
            eprintln!("{message}");
            return Ok(None);
        }
        Cmd::Wait(mut p) => {
            if p.children.is_none() {
                p.terminal = Some(target(p.terminal)?);
            }
            p.caller = Some(caller());
            let r = call("terminal.wait", to(&p))?;
            let human = describe_wait(&r);
            Out { json: r, human }
        }
        Cmd::Send(mut p) => {
            p.caller = Some(caller());
            let r = call("terminal.send", to(&p))?;
            let started = match r["started"].as_bool() {
                Some(true) => "it started working",
                Some(false) => "it did not start working",
                None => "it doesn't report status",
            };
            let mut human =
                format!("sent at turn {} ({}); {started}", r["turn"], r["status"].as_str().unwrap_or("no status"));
            if !r["wait"].is_null() {
                human = format!("{human}\n{}", describe_wait(&r["wait"]));
            }
            Out { json: r, human }
        }
        Cmd::Keys(mut p) => {
            p.caller = Some(caller());
            let r = call("terminal.keys", to(&p))?;
            Out { json: r, human: "keys sent".into() }
        }
        Cmd::Interrupt(mut p) => {
            p.terminal = pick(p.terminal)?;
            let r = call("terminal.interrupt", to(&p))?;
            let human = format!("sent {}: {}", r["key"].as_str().unwrap_or("?"), r["outcome"].as_str().unwrap_or("?"));
            Out { json: r, human }
        }
        Cmd::Run(mut p) => {
            if p.on.is_none() && on_this_machine() {
                p.cwd = from_here(p.cwd); // our folder means nothing on another machine
            }
            p.caller = Some(caller());
            if let Some(line) = shell_line(&p.argv) {
                (p.line, p.argv) = (Some(line), Vec::new());
            }
            p.wait = !p.bg;
            p.die_with_parent = !p.outlive_parent; // what an older core reads
            let r = call("terminal.run", to(&p))?;
            if p.wait && !asked {
                return ran(&r);
            }
            let address = r["address"].as_str().unwrap_or("?");
            let mut human = format!("{address} started");
            if let Some(first) = r.get("first_message") {
                match first["sent"].as_bool() {
                    Some(true) => human.push_str("; first message sent"),
                    _ => human
                        .push_str(&format!("; first message NOT sent: {}", first["reason"].as_str().unwrap_or("?"))),
                }
            }
            let mut json = short(&r);
            for key in ["first_message", "wait", "output"] {
                if let Some(v) = r.get(key) {
                    json[key] = v.clone();
                }
            }
            Out { json, human }
        }
        Cmd::Ls(p) => {
            #[cfg(not(feature = "nearshell"))]
            let r = call("terminal.list", to(&p))?;
            #[cfg(feature = "nearshell")]
            let r = {
                let mut r = raw("terminal.list", to(&p))?;
                layout::place_rows(&mut r, &raw);
                for_people(r)
            };
            let human = table(&r);
            let rows: Vec<Value> = r["terminals"].as_array().into_iter().flatten().map(short).collect();
            let mut json = json!({"terminals": rows, "hidden_finished": r["hidden_finished"]});
            if let Some(machines) = r["machines"].as_array().filter(|m| !m.is_empty()) {
                let keep = |m: &Value| -> Value {
                    let fields = ["name", "state", "since_ms", "why"].into_iter();
                    fields
                        .filter_map(|k| m.get(k).filter(|v| !v.is_null()).map(|v| (k.to_string(), v.clone())))
                        .collect::<serde_json::Map<_, _>>()
                        .into()
                };
                json["machines"] = machines.iter().map(keep).collect();
            }
            Out { json, human }
        }
        Cmd::Get(mut p) => {
            (p.terminal, p.caller) = (pick(p.terminal)?, Some(caller()));
            let r = call("terminal.get", to(&p))?;
            let human = describe(&r);
            Out { json: r, human }
        }
        Cmd::Kill(mut p) => {
            (p.terminal, p.caller) = (pick(p.terminal)?, Some(caller()));
            let r = call("terminal.kill", to(&p))?;
            let human = describe(&r);
            Out { json: r, human }
        }
        Cmd::Rm(mut p) => {
            p.terminal = pick_finished(p.terminal)?;
            let r = call("terminal.rm", to(&p))?;
            let human = format!("removed {}", r["removed"].as_str().unwrap_or("?"));
            Out { json: r, human }
        }
        Cmd::Keep(p) => {
            let r = call("terminal.keep", to(&p))?;
            let human = describe(&r);
            Out { json: r, human }
        }
        Cmd::Label(p) => {
            let r = call("terminal.label", to(&p))?;
            let human = describe(&r);
            Out { json: r, human }
        }
        Cmd::Read(mut p) => {
            p.terminal = pick(p.terminal)?;
            p.caller = Some(caller());
            let r = call("terminal.read", to(&p))?;
            let mut human = r["text"].as_str().unwrap_or_default().to_string();
            if r["why"] == "working" {
                human.push_str(&format!(
                    "\n[{CLI_NAME}] only its screen: it is working; read again once it stops for its history"
                ));
            } else if let Some(state @ ("blocked" | "error")) = r["why"].as_str() {
                human.push_str(&format!(
                    "\n[{CLI_NAME}] only its screen: it is {state}; history is not scrolled in this state"
                ));
            } else if r["complete"] == false {
                human.push_str(&format!("\n[{CLI_NAME}] incomplete: older output may be missing"));
            }
            // Its output is text: plain even when piped, JSON only when asked.
            if !asked {
                println!("{human}");
                return Ok(None);
            }
            Out { json: r, human }
        }
        Cmd::Put(mut p) => {
            let bytes = std::fs::read(&p.name)
                .map_err(|e| RpcError::new("usage", format!("cannot read {}: {e}", p.name), ""))?;
            p.data = crate::put::encode(&bytes);
            let r = call("terminal.put", to(&p))?;
            let human = r["path"].as_str().unwrap_or_default().to_string();
            Out { json: r, human }
        }
        Cmd::Exec(mut p) => {
            if p.on.is_none() && on_this_machine() {
                p.cwd = from_here(p.cwd);
            }
            if let Some(line) = shell_line(&p.argv) {
                (p.line, p.argv) = (Some(line), Vec::new());
            }
            if p.stdin {
                p.input = Some(crate::put::encode(&piped(crate::exec::MAX_STDIN)?));
            }
            let r = call("machine.exec", to(&p))?;
            if !asked {
                exec_out(&r);
            }
            Out { json: r, human: String::new() }
        }
        Cmd::Connect {
            session,
            #[cfg(feature = "nearshell")]
            device,
            #[cfg(feature = "nearshell")]
            role,
            #[cfg(feature = "nearshell")]
            watch,
        } => {
            let paths = match session {
                Some(s) => {
                    // SAFETY: no other thread runs yet; a core this starts inherits it.
                    unsafe { std::env::set_var("HC_SESSION", s) };
                    Paths::from_env()?
                }
                None => paths,
            };
            #[cfg(feature = "nearshell")]
            let declare =
                device.zip(role).map(|(device, role)| json!({"device": device, "role": role, "watch": watch}));
            #[cfg(not(feature = "nearshell"))]
            let declare = None;
            connect(&paths, declare)?;
            return Ok(None);
        }
        Cmd::Events(p) => {
            follow_events(&paths, to(&p), json)?;
            return Ok(None);
        }
        Cmd::Templates => {
            let r = call("templates.list", json!({}))?;
            let rows: Vec<String> = r["templates"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| match t["error"].as_str() {
                    Some(e) => format!("{:<16} (broken: {e})", t["name"].as_str().unwrap_or("?")),
                    None => {
                        format!("{:<16} {}", t["name"].as_str().unwrap_or("?"), t["description"].as_str().unwrap_or(""))
                    }
                })
                .collect();
            let human = if rows.is_empty() {
                format!("no templates yet: add markdown files to {}", crate::templates::dir(&paths).display())
            } else {
                rows.join("\n")
            };
            Out { json: r, human }
        }
        Cmd::Schema => {
            let r = call("rpc.discover", json!({}))?;
            let human = serde_json::to_string_pretty(&r).unwrap_or_default();
            Out { json: r, human }
        }
        Cmd::Server { action: action @ (ServerCmd::Start | ServerCmd::Status | ServerCmd::Restart { .. }) } => {
            if let ServerCmd::Restart { fresh } = action
                && let Some(out) = restart(&paths, fresh)?
            {
                return Ok(Some(out));
            }
            let r = if crate::platform::status_may_start_core() {
                call("server.status", json!({}))?
            } else {
                let stream = if matches!(action, ServerCmd::Status) {
                    client::require_existing(&paths)?
                } else {
                    client::connect_or_start_explicit(&paths)?
                };
                client::call(&stream, "server.status", json!({}))?
            };
            status_out(r)
        }
        Cmd::Server { action: ServerCmd::Stop } => stop(&paths)?,
        Cmd::Update { from: None, version, force } => {
            // Before up_to_date, which may restart an older core.
            crate::branding::upstream_distribution()?;
            let this = format!("{CLI_NAME} {}", env!("CARGO_PKG_VERSION"));
            if let Some(v) = &version
                && !force
                && !older(&this, &format!("{CLI_NAME} {v}"))
                && !crate::platform::needs_bundle_update()
            {
                let human = format!("{this} is already {v} or newer");
                return Ok(Some(up_to_date(&paths, v, human)?));
            }
            // Only when asked: hc never checks for updates on its own.
            let scratch = crate::releases::Scratch::new()?;
            let requested = version.as_deref().map(|v| {
                if !force && !older(&this, &format!("{CLI_NAME} {v}")) { env!("CARGO_PKG_VERSION") } else { v }
            });
            let m = crate::releases::manifest(requested, &scratch.0)?;
            // Apps and scripts built for this generation would break on another one.
            if m.generation != crate::api::GENERATION && !force {
                return Err(RpcError::new(
                    "refused",
                    format!(
                        "{CLI_NAME} {} speaks protocol generation {}, this {CLI_NAME} {}: apps built for it would stop working",
                        m.version,
                        m.generation,
                        crate::api::GENERATION
                    ),
                    format!("update the apps that use {CLI_NAME} first, then {CLI_NAME} update --force"),
                ));
            }
            if version.is_none()
                && !force
                && !older(&this, &format!("{CLI_NAME} {}", m.version))
                && !crate::platform::needs_bundle_update()
            {
                let human = format!("{this} is up to date (latest release: {})", m.version);
                up_to_date(&paths, &m.version, human)?
            } else {
                let file = crate::releases::download(
                    &m,
                    &crate::releases::this_target(),
                    &scratch.0,
                    crate::platform::prefer_release_bundle(),
                )?;
                let mut out = update(&paths, &file, force)?;
                out.json["release"] = m.version.into();
                out
            }
        }
        Cmd::Update { from: Some(from), force, .. } => update(&paths, &from, force)?,
        #[cfg(not(feature = "nearshell"))]
        Cmd::Machine { action } => machine(&paths, action, call)?,
        #[cfg(feature = "nearshell")]
        Cmd::Machine { .. } => return crate::api::no_machines().map(|()| None),
        #[cfg(feature = "nearshell")]
        Cmd::Pane { action } => layout::pane(action, &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Takeover { terminal } => layout::takeover(terminal, &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Rename { terminal, name } => layout::rename(terminal, name, &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Close { terminal } => layout::close(terminal, interactive(json) && surface::can_ask(), &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Mv { terminal, before } => layout::mv(terminal, before, &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Show { terminal, name } => layout::show(terminal, name, &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Open { name, bg: true, run } => layout::open_bg(name, run, json, &raw)?,
        #[cfg(feature = "nearshell")]
        Cmd::Open { name, bg: false, run } => {
            layout::open(&paths, name, run, json, &raw)?;
            return Ok(None);
        }
        Cmd::File { action } => match file(action, asked, call)? {
            Some(out) => out,
            None => return Ok(None),
        },
    }))
}

/// A request as the JSON the API takes.
fn to(params: &impl serde::Serialize) -> Value {
    serde_json::to_value(params).unwrap_or_default()
}

/// One string with spaces or shell signs is a shell line, as in a bash tool.
fn shell_line(argv: &[String]) -> Option<String> {
    let shell_sign = |c: char| c.is_whitespace() || ";|&<>$`*?(){}~'\"".contains(c);
    match argv {
        [line] if line.contains(shell_sign) => Some(line.clone()),
        _ => None,
    }
}

/// The directory we run in, as the shell names it ($PWD keeps symlinks like
/// macOS /var/tmp), else as the OS resolves it.
fn here() -> Option<String> {
    let real = std::env::current_dir().ok()?;
    let logical = std::env::var("PWD").ok().filter(|p| std::fs::canonicalize(p).ok() == real.canonicalize().ok());
    Some(logical.unwrap_or_else(|| real.display().to_string()))
}

/// A folder here as the caller means it: relative ones start where hc runs,
/// not where the core does.
fn from_here(cwd: Option<String>) -> Option<String> {
    match (cwd, here()) {
        (Some(cwd), Some(here)) => Some(std::path::Path::new(&here).join(cwd).display().to_string()),
        (cwd, here) => cwd.or(here),
    }
}

/// Who is asking: this hc terminal, else the shell or script that ran us.
fn caller() -> String {
    client::terminal_id().unwrap_or_else(|| format!("ppid:{}", crate::platform::parent_pid()))
}

/// Prints the snapshot, then every notification until the core goes away.
fn follow_events(paths: &Paths, params: Value, json: bool) -> Result<(), RpcError> {
    use std::io::BufRead;
    let stream = client::connect_or_start(paths)?;
    let snapshot = client::call(&stream, "events.subscribe", params).map_err(|e| client::explain_closed(paths, e))?;
    #[cfg(all(unix, feature = "nearshell"))]
    let (shown, raw) = (crate::machine_link::shown, crate::machine_link::raw);
    #[cfg(not(all(unix, feature = "nearshell")))]
    let (shown, raw) = (|v: Value| v, |v: Value| v);
    // Through -m, JSON says which machine as every command's does.
    let elsewhere = !on_this_machine();
    if json {
        println!("{}", raw(snapshot));
    } else {
        let snapshot = shown(snapshot);
        println!("{}", table(&json!({"terminals": snapshot["terminals"]})));
    }
    for line in std::io::BufReader::new(&stream).lines() {
        let Ok(line) = line else { break };
        if json {
            match serde_json::from_str::<Value>(&line) {
                Ok(v) if elsewhere => println!("{}", raw(v)),
                _ => println!("{line}"),
            }
            continue;
        }
        let msg: Value = shown(serde_json::from_str(&line).unwrap_or_default());
        let p = &msg["params"];
        match msg["method"].as_str() {
            Some("event") if p["type"] == "doc" => {
                let name = p["data"]["name"].as_str().unwrap_or("?");
                let machine = p["machine"].as_str().map(|m| format!("{m}/")).unwrap_or_default();
                println!("{machine}{name}  doc  version {}", p["data"]["version"]);
            }
            Some("event") => println!(
                "{:<6} {:<10} {}",
                p["terminal"].as_str().unwrap_or("?"),
                p["type"].as_str().unwrap_or("?"),
                p["data"]
            ),
            Some("missed") => {
                println!("[missed some events; {} terminals now]", p["terminals"].as_array().map_or(0, Vec::len))
            }
            _ => {}
        }
    }
    Ok(())
}

/// Copies bytes between stdin/stdout and the core: plain or framed, untouched.
fn connect(paths: &Paths, declare: Option<Value>) -> Result<(), RpcError> {
    let stream = crate::platform::connect_for_app(paths)?;
    // Who the other side is goes first; its reply is ours, not theirs.
    if let Some(declare) = declare {
        crate::client::call(&stream, "connection.declare", declare)?;
    }
    let mut to_core = stream.try_clone().map_err(|e| RpcError::internal(e.to_string()))?;
    let owed = std::sync::Arc::new(std::sync::Mutex::new(Owed::default()));
    let input = owed.clone();
    std::thread::spawn(move || {
        let ended =
            forward(&mut std::io::BufReader::new(&mut *crate::platform::console::stdin()), &mut to_core, &input);
        let mut owed = input.lock().unwrap();
        owed.input_done = true;
        // A pipe can't half-close. Framed, ended between frames, with a core
        // that reads END: END says it, and every byte the core sends until it
        // closes still comes through (whichever of this and the hello's reply
        // comes last sends it). Otherwise close once every plain request has
        // its reply.
        if crate::platform::INPUT_END_FRAME && ended == Ended::BetweenFrames {
            let next = owed.end.ended();
            owed.end.step(next, &to_core);
        }
        if cfg!(unix) || (owed.replies == 0 && !owed.end.awaits_close()) {
            let _ = to_core.shutdown(std::net::Shutdown::Write);
        }
    });
    // Unbuffered: std's stdout holds bytes until a newline, and frames have none.
    let mut out = crate::platform::console::stdout();
    let mut buf = [0u8; 64 * 1024];
    let mut counting = true;
    let mut line = Vec::new();
    while let Ok(n @ 1..) = (&stream).read(&mut buf) {
        if std::io::Write::write_all(&mut *out, &buf[..n]).is_err() {
            break;
        }
        let mut owed = owed.lock().unwrap();
        // Plain replies are one line each, in order; after a framed hello its
        // reply is the last.
        let mut rest = &buf[..n];
        while counting && let Some(at) = rest.iter().position(|b| *b == b'\n') {
            owed.replies = owed.replies.saturating_sub(1);
            counting = !(owed.plain_ended && owed.replies == 0);
            if owed.framed && !counting {
                line.extend_from_slice(&rest[..at]);
                let reply: Value = serde_json::from_slice(&line).unwrap_or_default();
                let reads_end = reply["result"]["features"].as_array().is_some_and(|f| f.contains(&json!("input-end")));
                let next = owed.end.replied(reads_end);
                owed.end.step(next, &stream);
            }
            line.clear();
            rest = &rest[at + 1..];
        }
        if counting && owed.framed {
            line.extend_from_slice(rest);
        }
        if cfg!(windows) && owed.input_done && owed.replies == 0 && !owed.end.awaits_close() {
            break;
        }
    }
    Ok(())
}

/// Whether framed input ends with `wire::END` (Windows) and how far it got.
#[derive(Default, PartialEq, Debug, Clone, Copy)]
enum End {
    /// Neither the hello's reply nor the end of input yet.
    #[default]
    Unknown,
    /// The core reads END; the input goes on.
    Supported,
    /// The input ended; the hello's reply is still to come.
    Pending,
    /// END sent: read until the core closes.
    Sent,
    /// The core doesn't read END (or sending it failed): close as before.
    Unsupported,
}

impl End {
    /// The input ended between frames.
    fn ended(self) -> End {
        match self {
            End::Unknown => End::Pending,
            End::Supported => End::Sent,
            other => other,
        }
    }

    /// The framed hello's reply came: whether the core reads END.
    fn replied(self, reads_end: bool) -> End {
        match (self, reads_end) {
            (_, false) => End::Unsupported,
            (End::Pending, true) => End::Sent,
            (End::Unknown, true) => End::Supported,
            (other, true) => other,
        }
    }

    /// Moves to `next`, sending END on the way to `Sent`.
    fn step(&mut self, next: End, stream: &crate::platform::Stream) {
        if next == End::Sent && *self != End::Sent {
            let frame = crate::wire::encode(0, crate::wire::END, &[]);
            *self = if std::io::Write::write_all(&mut &*stream, &frame).is_ok() { End::Sent } else { End::Unsupported };
        } else {
            *self = next;
        }
    }

    fn awaits_close(self) -> bool {
        matches!(self, End::Sent | End::Pending)
    }
}

/// Plain-mode replies the caller is still owed.
#[derive(Default)]
struct Owed {
    replies: usize,
    /// A framed `hello` or `events.subscribe` was sent: nothing after it is a plain reply.
    plain_ended: bool,
    input_done: bool,
    /// A framed hello was sent.
    framed: bool,
    end: End,
}

/// How the caller's input ended.
#[derive(PartialEq, Debug)]
enum Ended {
    /// In plain mode, or after a plain `events.subscribe`.
    Plain,
    /// In framed mode, after a whole frame.
    BetweenFrames,
    /// In framed mode, inside a frame (or the core stopped taking input).
    MidFrame,
}

/// Forwards the caller's input, counting the plain-mode lines the core answers.
fn forward(from: &mut impl std::io::BufRead, to: &mut impl std::io::Write, owed: &std::sync::Mutex<Owed>) -> Ended {
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(from.read_until(b'\n', &mut line), Ok(1..)) {
            return Ended::Plain;
        }
        // Input that ends mid-line still ends that line, as EOF does on Unix.
        if line.last() != Some(&b'\n') {
            line.push(b'\n');
        }
        let (answered, last) = plain_line(&line);
        let framed = last && line_is_framed_hello(&line);
        {
            let mut owed = owed.lock().unwrap();
            owed.replies += usize::from(answered);
            owed.plain_ended |= last;
            owed.framed |= framed;
        }
        if to.write_all(&line).is_err() {
            return Ended::Plain;
        }
        if last {
            let mut frames = Frames::default();
            let whole = pump(from, to, |bytes| frames.feed(bytes));
            return match framed {
                false => Ended::Plain,
                true if whole && frames.between() => Ended::BetweenFrames,
                true => Ended::MidFrame,
            };
        }
    }
}

fn line_is_framed_hello(line: &[u8]) -> bool {
    let request: Value = serde_json::from_slice(line).unwrap_or_default();
    request["method"] == "hello" && request["params"]["framed"] == true
}

/// Where a stream of frames stands: whether it stopped between two frames.
#[derive(Default)]
struct Frames {
    header: Vec<u8>,
    payload_left: usize,
}

impl Frames {
    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.payload_left > 0 {
                let n = self.payload_left.min(bytes.len());
                self.payload_left -= n;
                bytes = &bytes[n..];
                continue;
            }
            let n = (crate::wire::HEADER - self.header.len()).min(bytes.len());
            self.header.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.header.len() == crate::wire::HEADER {
                self.payload_left = u32::from_le_bytes(self.header[5..9].try_into().unwrap()) as usize;
                self.header.clear();
            }
        }
    }

    fn between(&self) -> bool {
        self.header.is_empty() && self.payload_left == 0
    }
}

/// Whether the core answers this plain-mode line, and whether plain mode ends after it.
fn plain_line(line: &[u8]) -> (bool, bool) {
    let text = String::from_utf8_lossy(line);
    if text.trim().is_empty() {
        return (false, false);
    }
    let Ok(request) = serde_json::from_str::<Value>(&text) else { return (true, false) };
    let method = request["method"].as_str();
    // A notification (a method, no id) is the one message without a reply.
    let answered = method.is_none() || request.get("id").is_some();
    let last = method == Some("events.subscribe") || (method == Some("hello") && request["params"]["framed"] == true);
    (answered, last)
}

/// Copies until the input ends (true) or the core stops taking it (false).
fn pump(from: &mut impl Read, to: &mut impl std::io::Write, mut seen: impl FnMut(&[u8])) -> bool {
    let mut buf = [0u8; 64 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buf) {
        seen(&buf[..n]);
        if to.write_all(&buf[..n]).is_err() {
            return false;
        }
    }
    true
}

/// Which API method each command calls. Methods missing here are API-only.
pub const COMMANDS: &[(&str, &str)] = &[
    ("run", "terminal.run"),
    ("ls", "terminal.list"),
    ("get", "terminal.get"),
    ("kill", "terminal.kill"),
    ("rm", "terminal.rm"),
    ("label", "terminal.label"),
    ("keep", "terminal.keep"),
    ("send", "terminal.send"),
    ("wait", "terminal.wait"),
    ("keys", "terminal.keys"),
    ("interrupt", "terminal.interrupt"),
    ("attach", "terminal.attach"),
    ("read", "terminal.read"),
    ("put", "terminal.put"),
    ("exec", "machine.exec"),
    ("file ls", "file.list"),
    ("file stat", "file.resolve"),
    ("file read", "file.read"),
    ("file write", "file.write"),
    ("file edit", "file.edit"),
    ("events", "events.subscribe"),
    ("templates", "templates.list"),
    ("schema", "rpc.discover"),
    ("server start", "server.status"),
    ("server status", "server.status"),
    ("server stop", "server.stop"),
    ("server restart", "server.restart"),
    #[cfg(not(feature = "nearshell"))]
    ("machine add", "machine.add"),
    #[cfg(not(feature = "nearshell"))]
    ("machine ls", "machine.list"),
    #[cfg(not(feature = "nearshell"))]
    ("machine login", "machine.connect"),
    #[cfg(not(feature = "nearshell"))]
    ("machine rename", "machine.rename"),
    #[cfg(not(feature = "nearshell"))]
    ("machine rm", "machine.rm"),
    #[cfg(feature = "nearshell")]
    ("open", "layout.create"),
    #[cfg(feature = "nearshell")]
    ("takeover", "layout.takeover"),
    #[cfg(feature = "nearshell")]
    ("rename", "layout.apply"),
    #[cfg(feature = "nearshell")]
    ("close", "layout.close"),
    // `ls` says which entry of the devices' list shows each terminal.
    #[cfg(feature = "nearshell")]
    ("ls", "layout.get"),
];
/// Methods without a command: handshake, opaque document storage, the
/// pieces of a put between cores, and history and files read in pieces (framed only).
pub const API_ONLY: &[&str] = &[
    "hello",
    // Nearshell keeps no machines here: these only say so (`machine.list` lists none).
    #[cfg(feature = "nearshell")]
    "machine.add",
    #[cfg(feature = "nearshell")]
    "machine.list",
    #[cfg(feature = "nearshell")]
    "machine.connect",
    #[cfg(feature = "nearshell")]
    "machine.rename",
    #[cfg(feature = "nearshell")]
    "machine.rm",
    "doc.get",
    "doc.set",
    "terminal.history.open",
    "terminal.history.read",
    "terminal.history.close",
    // Bytes on a channel, for programs; `file read` prints a file.
    "file.stream",
    #[cfg(feature = "nearshell")]
    "connection.declare",
    #[cfg(feature = "nearshell")]
    "layout.presence",
    #[cfg(feature = "nearshell")]
    "layout.release",
    // For who looks around a machine's files; at a terminal there is git itself.
    #[cfg(feature = "nearshell")]
    "git.status",
    #[cfg(feature = "nearshell")]
    "git.diff",
    #[cfg(feature = "nearshell")]
    "notify.read",
    #[cfg(feature = "nearshell")]
    "notify.apply",
    #[cfg(feature = "nearshell")]
    "notify.subscribe",
    "terminal.put_begin",
    "terminal.put_chunk",
    "terminal.put_finish",
    "terminal.put_abort",
];

#[cfg(test)]
mod tests;
