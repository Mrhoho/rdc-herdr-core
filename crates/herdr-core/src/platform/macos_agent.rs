//! The managed core's launch agent. launchd is the only starter of a product
//! core: the App's bundle carries the agent (`<bundle id>.core`), whose program
//! is the bundle's nhc with `serve --launchd`. That first process only steps
//! over to the installed `<root>/bin/nhc` (same pid), so the core and every
//! holder it starts run the copy the App installed.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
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
    /// Before the core's log is open (either stage): no agent label compiled
    /// in or given.
    NoLabel = 72,
    /// Before the log is open (either stage): the paths could not be resolved:
    /// no private root, an `HC_SOCKET`/`HC_SESSION` override in the agent's
    /// environment, or the config missing, unparsable or naming an unsafe
    /// socket directory.
    NoPaths = 73,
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
    let paths = crate::paths::Paths::from_env().unwrap_or_else(|_| fail(Exit::NoPaths));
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
            let login_path = match crate::config::load(&paths.config) {
                Ok(config) => config.programs.env.get("PATH").cloned(),
                Err(_) => {
                    eprintln!("core: launch agent: the config cannot be read; keeping launchd's PATH");
                    None
                }
            };
            let error = Command::new(&installed)
                .args([OsString::from("serve"), "--launchd".into(), "--via".into(), bundle.into()])
                .env_clear()
                .envs(clean_env(std::env::vars_os(), paths.root(), login_path))
                .exec();
            give_up(&format!("cannot run the installed core: {error}"))
        }
        Some(via) => {
            // Stage 1 passed launchd's job name on: another job running
            // `serve --launchd --via` directly does not get past here.
            let service = std::env::var("XPC_SERVICE_NAME").ok();
            if !launched(true, parent, service.as_deref(), Some(&label)) {
                give_up("started under another label");
            }
            let own = std::env::current_exe().and_then(|p| p.canonicalize());
            if !same_path(own, installed.canonicalize()) {
                give_up("not the installed core");
            }
            // Programs never see the agent's name. Still single-threaded here.
            unsafe { std::env::set_var("XPC_SERVICE_NAME", "0") };
            let _ = LAUNCHD.set(LaunchdInfo { label, via: via.display().to_string() });
            Ok(())
        }
    }
}

/// Both paths resolved and equal: two that cannot be resolved are not the same.
fn same_path(a: std::io::Result<PathBuf>, b: std::io::Result<PathBuf>) -> bool {
    matches!((a, b), (Ok(a), Ok(b)) if a == b)
}

/// The installed core: `<root>/bin` a real directory and `nhc` in it a plain
/// file (neither a link to elsewhere) and, unless this bundle's nhc is
/// ad-hoc signed (a local build), signed by the same team with the same
/// identifier. A signature that cannot be read fails closed. Checked by path
/// and then run by path: another process of this user could swap the file in
/// between (the same user can replace the bundle or the root anyway).
fn check_installed(bundle: &Path, installed: &Path) -> Result<(), &'static str> {
    plain(installed)?;
    let Some(signer) = signer(bundle)? else { return Ok(()) };
    if verify(installed, &signer.requirement()) { Ok(()) } else { Err("is not signed by this build's team") }
}

fn plain(installed: &Path) -> Result<(), &'static str> {
    let dir = installed.parent().ok_or("is missing")?;
    if !std::fs::symlink_metadata(dir).map_err(|_| "is missing")?.file_type().is_dir() {
        return Err("is not in a plain directory");
    }
    if !std::fs::symlink_metadata(installed).map_err(|_| "is missing")?.file_type().is_file() {
        return Err("is not a plain file");
    }
    Ok(())
}

fn verify(program: &Path, requirement: &str) -> bool {
    Command::new("/usr/bin/codesign")
        .args([OsString::from("--verify"), "--strict".into(), "-R".into(), requirement.into(), program.into()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Who signed a program, when it is not ad-hoc.
#[derive(Debug, PartialEq, Eq)]
struct Signer {
    team: String,
    identifier: String,
}

impl Signer {
    fn requirement(&self) -> String {
        format!(
            "=identifier \"{}\" and anchor apple generic and certificate leaf[subject.OU] = \"{}\"",
            self.identifier, self.team
        )
    }
}

fn signer(program: &Path) -> Result<Option<Signer>, &'static str> {
    let out = Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(program)
        .output()
        .map_err(|_| "cannot be checked: the bundle's signature is unreadable")?;
    if !out.status.success() {
        return Err("cannot be checked: the bundle's signature is unreadable");
    }
    signer_of(&String::from_utf8_lossy(&out.stderr))
}

/// `codesign -dv` output: ad-hoc is None; otherwise a well-formed Team ID
/// and identifier, or an error (fail closed).
fn signer_of(text: &str) -> Result<Option<Signer>, &'static str> {
    let field = |name: &str| text.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
    if field("Signature=") == Some("adhoc") {
        return Ok(None);
    }
    let unreadable = "cannot be checked: the bundle's signature is unreadable";
    let team = field("TeamIdentifier=")
        .filter(|t| t.len() == 10 && t.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
    let identifier = field("Identifier=").filter(|i| {
        !i.is_empty()
            && i.len() <= 255
            && i.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
    });
    match (team, identifier) {
        (Some(team), Some(identifier)) => Ok(Some(Signer { team: team.into(), identifier: identifier.into() })),
        _ => Err(unreadable),
    }
}

/// launchd's environment minus what a managed launcher never passes on
/// (`owner::check_launch_env`), plus the private XDG roots and, when the
/// config names one, the login PATH. launchd's `XPC_SERVICE_NAME` goes on to
/// stage 2, which checks it and then clears it.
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
                && !(path.is_some() && key == "PATH")
                && !crate::api::IDENTITY_VARS.contains(&key.as_ref())
        })
        .collect();
    if let Some(path) = path {
        env.push(("PATH".into(), path.into()));
    }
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
    // launchctl's "Could not find service" (113): launchd has no such job.
    // Anything else is a job it knows but could not start now.
    match status.code() {
        Some(0) => Ok(()),
        Some(113) => Err(not_registered()),
        _ => Err(crate::rpc::RpcError::new(
            "unavailable",
            "launchd could not start the core's launch agent",
            "see core.log in the state directory",
        )),
    }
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
        assert_eq!(get("XPC_SERVICE_NAME").as_deref(), Some("com.example.core"), "stage 2 checks it");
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
    fn a_signer_is_read_or_the_check_fails_closed() {
        let signed = "Identifier=com.example.core\nSignature size=9000\nTeamIdentifier=ABCDE12345\n";
        let signer = signer_of(signed).unwrap().unwrap();
        assert_eq!(signer, Signer { team: "ABCDE12345".into(), identifier: "com.example.core".into() });
        assert_eq!(
            signer.requirement(),
            "=identifier \"com.example.core\" and anchor apple generic and certificate leaf[subject.OU] = \"ABCDE12345\""
        );
        assert_eq!(signer_of("Identifier=nhc\nSignature=adhoc\nTeamIdentifier=not set\n"), Ok(None));
        // Signed, but no team or a malformed one: never skip the check.
        for text in [
            "Identifier=nhc\nTeamIdentifier=not set\n",
            "Identifier=nhc\n",
            "Identifier=nhc\nTeamIdentifier=abcde12345\n",
            "Identifier=nhc\nTeamIdentifier=ABC\" or 1\n",
            "Identifier=a\" or \"b\nTeamIdentifier=ABCDE12345\n",
        ] {
            assert!(signer_of(text).is_err(), "{text}");
        }
    }

    #[test]
    fn two_unresolved_paths_are_not_the_same() {
        let gone = || Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(!same_path(gone(), gone()));
        assert!(!same_path(Ok("/a/nhc".into()), gone()));
        assert!(!same_path(Ok("/a/nhc".into()), Ok("/b/nhc".into())));
        assert!(same_path(Ok("/a/nhc".into()), Ok("/a/nhc".into())));
    }

    #[test]
    fn a_linked_installed_core_or_bin_is_refused() {
        let dir = std::env::temp_dir().join(format!("hc-agent-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::fs::write(dir.join("real/nhc"), b"x").unwrap();
        assert_eq!(plain(&dir.join("real/nhc")), Ok(()));
        std::os::unix::fs::symlink(dir.join("real/nhc"), dir.join("real/link")).unwrap();
        assert_eq!(plain(&dir.join("real/link")), Err("is not a plain file"));
        std::os::unix::fs::symlink(dir.join("real"), dir.join("bin")).unwrap();
        assert_eq!(plain(&dir.join("bin/nhc")), Err("is not in a plain directory"));
        assert_eq!(plain(&dir.join("real/none")), Err("is missing"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
