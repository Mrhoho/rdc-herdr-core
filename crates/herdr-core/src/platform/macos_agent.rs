//! The managed core's launch agent. launchd is the only starter of a product
//! core: the App's bundle carries the agent (`<bundle id>.core`), whose program
//! is the bundle's nhc with `serve --launchd`. That first process only steps
//! over to the installed `<root>/bin/nhc` (same pid), so the core and every
//! holder it starts run the copy the App installed.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

const LAUNCHCTL: &str = "/bin/launchctl";
#[cfg(feature = "nearshell-test")]
const TEST_LABEL: &str = "NEARSHELL_HC_TEST_LAUNCHD_LABEL";

/// The agent this core runs under. A test build has none unless a test gives
/// it its own scratch label (`<bundle id>.core.<suffix>`); it then starts
/// directly, as fixtures do.
pub fn label() -> Option<String> {
    #[cfg(feature = "nearshell-test")]
    {
        std::env::var(TEST_LABEL).ok().filter(|label| test_label(label))
    }
    #[cfg(not(feature = "nearshell-test"))]
    {
        Some(product_label())
    }
}

#[cfg_attr(feature = "nearshell-test", allow(dead_code))]
fn product_label() -> String {
    format!("{}.core", env!("NEARSHELL_CORE_BUNDLE_ID"))
}

#[cfg_attr(not(feature = "nearshell-test"), allow(dead_code))]
fn test_label(label: &str) -> bool {
    label.strip_prefix(&product_label()).and_then(|rest| rest.strip_prefix('.')).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.len() <= 64 && suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// launchd started this process for its own agent: asked for (`--launchd`),
/// a child of launchd, and named by launchd as that agent.
pub fn launched(flag: bool, parent: u32, service: Option<&str>, label: Option<&str>) -> bool {
    flag && parent == 1 && label.is_some() && service == label
}

/// What a launchd-started core reports in `server.status`.
#[derive(Clone, serde::Serialize, schemars::JsonSchema)]
pub struct LaunchdInfo {
    /// The agent's label.
    pub label: String,
    /// The program launchd ran: the App bundle's nhc, which stepped over to this one.
    pub via: String,
}

static LAUNCHD: std::sync::OnceLock<LaunchdInfo> = std::sync::OnceLock::new();

pub fn info() -> Option<LaunchdInfo> {
    LAUNCHD.get().cloned()
}

/// A permanent launch failure the core's log already explains: no point in
/// launchd trying again. Exit 0 keeps the agent (`KeepAlive {SuccessfulExit:
/// false}`) down until it is started again, instead of a relaunch loop.
pub fn give_up(why: &str) -> ! {
    eprintln!("core: launch agent: {why}; not starting");
    std::process::exit(0)
}

/// Non-zero exits of a launchd-started core: launchd starts it again (after
/// its throttle interval) and `launchctl print` shows which one. Only an
/// explicit `server.stop`, or another core already answering, exits 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Exit {
    /// SIGTERM (a quit, kill, `kickstart -k`): terminals handed over; start again.
    Handover = 70,
    /// core.lock stayed held and no core answers: someone was probing it.
    LockBusy = 71,
    /// Before the core's log is open (stage 1): no agent label compiled in or given.
    NoLabel = 72,
    /// Stage 1: the private root could not be resolved.
    NoRoot = 73,
    /// Stage 1: the state directory could not be created.
    NoStateDir = 74,
    /// Stage 1: launchd named another agent.
    WrongLabel = 75,
}

pub fn fail(exit: Exit) -> ! {
    std::process::exit(exit as i32)
}

/// `serve --launchd`, before any thread: the first process steps over to the
/// installed nhc; the installed one checks it is where it should be. Returns
/// only in the installed nhc, ready to serve. A process not started by
/// launchd gets an error (someone ran it by hand).
pub fn enter(via: Option<&Path>) -> Result<(), crate::rpc::RpcError> {
    let parent = super::parent_pid();
    if parent != 1 {
        return Err(not_launched());
    }
    let label = label().unwrap_or_else(|| fail(Exit::NoLabel));
    let paths = crate::paths::Paths::from_env().unwrap_or_else(|_| fail(Exit::NoRoot));
    let installed = paths.root().join("bin/nhc");
    match via {
        None => {
            let service = std::env::var("XPC_SERVICE_NAME").ok();
            if !launched(true, parent, service.as_deref(), Some(&label)) {
                fail(Exit::WrongLabel);
            }
            if paths.create_dirs().is_err() {
                fail(Exit::NoStateDir);
            }
            log_to(&paths.state.join("core.log"));
            let bundle =
                std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_else(|_| give_up("no own path"));
            if let Err(why) = check_installed(&bundle, &installed) {
                give_up(&format!("the installed core {why}"));
            }
            // The core's programs and machine dialing (`--via` commands, ssh
            // proxies) need the user's login PATH, which the App writes into
            // the config; launchd's own PATH is minimal.
            let login_path = crate::config::load(&paths.config).ok().and_then(|c| c.programs.env.get("PATH").cloned());
            let error = Command::new(&installed)
                .args([OsString::from("serve"), "--launchd".into(), "--via".into(), bundle.into()])
                .env_clear()
                .envs(clean_env(std::env::vars_os(), paths.root(), login_path))
                .exec();
            give_up(&format!("cannot run the installed core: {error}"))
        }
        Some(via) => {
            let own = std::env::current_exe().and_then(|p| p.canonicalize());
            if own.ok() != installed.canonicalize().ok() {
                give_up("not the installed core");
            }
            let _ = LAUNCHD.set(LaunchdInfo { label, via: via.display().to_string() });
            Ok(())
        }
    }
}

/// The installed core must be a plain file (never a link to elsewhere) and,
/// when this bundle's program carries a Team ID, be validly signed by that
/// team. Ad-hoc (local) builds skip the team check.
fn check_installed(bundle: &Path, installed: &Path) -> Result<(), &'static str> {
    let meta = std::fs::symlink_metadata(installed).map_err(|_| "is missing")?;
    if !meta.file_type().is_file() {
        return Err("is not a plain file");
    }
    let Some(team) = team_id(bundle) else { return Ok(()) };
    let requirement = format!("=anchor apple generic and certificate leaf[subject.OU] = \"{team}\"");
    let verified = Command::new("/usr/bin/codesign")
        .args([OsString::from("--verify"), "--strict".into(), "-R".into(), requirement.into(), installed.into()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if verified { Ok(()) } else { Err("is not signed by this build's team") }
}

/// The Team ID a program is signed with, if any (none when ad-hoc).
fn team_id(program: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign").arg("-dv").arg(program).output().ok()?;
    team_line(&String::from_utf8_lossy(&out.stderr))
}

fn team_line(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .filter(|team| !team.is_empty() && *team != "not set")
        .map(String::from)
}

/// launchd's environment minus what a managed launcher never passes on
/// (`owner::check_launch_env`), plus the private XDG roots and, when the
/// config names one, the login PATH.
fn clean_env(
    vars: impl Iterator<Item = (OsString, OsString)>,
    root: &Path,
    path: Option<String>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = vars
        .filter(|(key, _)| {
            let key = key.to_string_lossy();
            !key.starts_with("HC_")
                && !key.starts_with("XDG_")
                && key != "XPC_FLAGS"
                && key != "XPC_SERVICE_NAME"
                && !(path.is_some() && key == "PATH")
                && !crate::api::IDENTITY_VARS.contains(&key.as_ref())
        })
        .collect();
    if let Some(path) = path {
        env.push(("PATH".into(), path.into()));
    }
    env.push(("XPC_SERVICE_NAME".into(), "0".into()));
    env.push(("XDG_CONFIG_HOME".into(), root.join("config").into()));
    env.push(("XDG_STATE_HOME".into(), root.join("state").into()));
    env.push((crate::sweep::RUNTIME.into(), "1".into()));
    env
}

/// The plist sends output to /dev/null: the core's own log takes stderr.
fn log_to(path: &Path) {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path) {
        unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) };
    }
}

pub fn not_launched() -> crate::rpc::RpcError {
    crate::rpc::RpcError::new(
        "managed_launch",
        "this core starts only from its launch agent",
        "open Nearshell, which starts its core",
    )
}

pub fn not_registered() -> crate::rpc::RpcError {
    crate::rpc::RpcError::new(
        "agent_not_registered",
        "the core's launch agent is not registered",
        "open Nearshell to register it, or allow it in System Settings > General > Login Items",
    )
}

/// Asks launchd to start the agent (`kill`: restart it; the core hands its
/// terminals over on SIGTERM).
pub fn kickstart(label: &str, kill: bool) -> Result<(), crate::rpc::RpcError> {
    let target = format!("gui/{}/{label}", unsafe { libc::getuid() });
    let mut cmd = Command::new(LAUNCHCTL);
    cmd.arg("kickstart");
    if kill {
        cmd.arg("-k");
    }
    let status = cmd
        .arg(&target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| crate::rpc::RpcError::new("unavailable", format!("cannot run launchctl: {e}"), ""))?;
    if status.success() { Ok(()) } else { Err(not_registered()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_launchd_starting_its_own_agent_counts() {
        let label = Some("com.example.core");
        assert!(launched(true, 1, Some("com.example.core"), label));
        assert!(!launched(false, 1, Some("com.example.core"), label), "--launchd is required");
        assert!(!launched(true, 4242, Some("com.example.core"), label), "a shell is not launchd");
        assert!(!launched(true, 1, Some("com.example.other"), label), "another agent's name");
        assert!(!launched(true, 1, None, label));
        assert!(!launched(true, 1, None, None), "no label: nothing matches");
    }

    #[test]
    fn a_test_label_is_this_builds_agent_with_a_suffix() {
        let base = product_label();
        assert!(test_label(&format!("{base}.0f2c-9a")));
        assert!(!test_label(&base), "the product label is not a test's");
        assert!(!test_label(&format!("{base}.")));
        assert!(!test_label(&format!("{base}.a/b")));
        assert!(!test_label("com.other.core.x"));
    }

    #[test]
    fn the_step_over_drops_terminal_fields_and_names_the_private_roots() {
        let root = Path::new("/r");
        let vars = [
            ("HOME", "/h"),
            ("PATH", "/usr/bin:/bin"),
            ("HC_SESSION", "x"),
            ("XDG_CONFIG_HOME", "/elsewhere"),
            ("XPC_FLAGS", "1"),
            ("XPC_SERVICE_NAME", "com.example.core"),
            ("TERM", "xterm"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let env: std::collections::BTreeMap<_, _> =
            clean_env(vars.clone().into_iter(), root, None).into_iter().collect();
        let get = |k: &str| env.get(&OsString::from(k)).map(|v| v.to_string_lossy().into_owned());
        assert_eq!(get("HOME").as_deref(), Some("/h"));
        assert_eq!(get("PATH").as_deref(), Some("/usr/bin:/bin"));
        assert_eq!(get("HC_SESSION"), None);
        assert_eq!(get("XPC_FLAGS"), None);
        assert_eq!(get("TERM"), None);
        assert_eq!(get("XPC_SERVICE_NAME").as_deref(), Some("0"));
        assert_eq!(get("XDG_CONFIG_HOME").as_deref(), Some("/r/config"));
        assert_eq!(get("XDG_STATE_HOME").as_deref(), Some("/r/state"));
        assert_eq!(get(crate::sweep::RUNTIME).as_deref(), Some("1"));
        // The config's login PATH replaces launchd's minimal one.
        let login = "/opt/homebrew/bin:/usr/bin:/bin".to_string();
        let env: std::collections::BTreeMap<_, _> =
            clean_env(vars.into_iter(), root, Some(login.clone())).into_iter().collect();
        let paths: Vec<_> = env.iter().filter(|(k, _)| *k == "PATH").collect();
        assert_eq!(paths.len(), 1);
        assert_eq!(env.get(&OsString::from("PATH")).map(|v| v.to_string_lossy().into_owned()), Some(login));
    }

    #[test]
    fn a_team_id_is_read_only_when_one_is_set() {
        assert_eq!(team_line("Identifier=nhc\nTeamIdentifier=ABCDE12345\n").as_deref(), Some("ABCDE12345"));
        assert_eq!(team_line("Signature=adhoc\nTeamIdentifier=not set\n"), None);
        assert_eq!(team_line("Identifier=nhc\n"), None);
    }

    #[test]
    fn exit_codes_are_distinct_and_never_zero() {
        let all = [Exit::Handover, Exit::LockBusy, Exit::NoLabel, Exit::NoRoot, Exit::NoStateDir, Exit::WrongLabel];
        let codes: std::collections::BTreeSet<i32> = all.iter().map(|e| *e as i32).collect();
        assert_eq!(codes.len(), all.len());
        assert!(!codes.contains(&0));
    }
}
