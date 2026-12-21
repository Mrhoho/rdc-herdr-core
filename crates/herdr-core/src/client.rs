//! Talking to the core from a short-lived process: connect, autostart, one call.

use crate::paths::Paths;
use crate::platform::{self, Stream};
use crate::rpc::RpcError;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::Command;
use std::time::{Duration, Instant};

static EXE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Remembers our binary's path at startup. After an update swaps the file,
/// asking the OS again would name the deleted old binary.
pub fn remember_exe() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = EXE.set(exe);
    }
    build_id();
}

/// The package manager this hc came from, or "system package manager" as a
/// compatibility marker when its folder isn't writable. None for a replaceable install.
pub fn installed_by() -> Option<&'static str> {
    let exe = EXE.get().cloned().or_else(|| std::env::current_exe().ok())?;
    installed_by_path(&exe)
}

pub(crate) fn installed_by_path(exe: &std::path::Path) -> Option<&'static str> {
    let path = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    manager_of(&path.to_string_lossy()).or_else(|| (!platform::can_replace(&path)).then_some("system package manager"))
}

fn manager_of(path: &str) -> Option<&'static str> {
    [("/Cellar/", "homebrew"), ("/nix/store/", "nix"), ("/mise/installs/", "mise")]
        .into_iter()
        .find(|(mark, _)| path.contains(mark))
        .map(|(_, manager)| manager)
}

#[cfg(test)]
#[test]
fn the_package_manager_is_read_from_the_path() {
    assert_eq!(manager_of("/opt/homebrew/Cellar/herdr-core/0.2.0/bin/herdr-core"), Some("homebrew"));
    assert_eq!(manager_of("/nix/store/abc-herdr-core/bin/herdr-core"), Some("nix"));
    assert_eq!(manager_of("/home/me/.local/share/mise/installs/herdr-core/0.2.0/herdr-core"), Some("mise"));
    assert_eq!(manager_of("/home/me/.local/bin/herdr-core"), None);
}

/// Which build this process runs: the linker's build id, so a copy of the same
/// bytes is the same build (a lazy filesystem swaps in such a copy under a
/// running core). Elsewhere, or without one: same file, same build. Taken at
/// startup, so an update that swaps the file later doesn't change it.
pub fn build_id() -> String {
    static BUILD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BUILD
        .get_or_init(|| {
            #[cfg(target_os = "linux")]
            if let Some(id) = running_build_id() {
                return format!("elf:{id}");
            }
            let exe = EXE.get().cloned().or_else(|| std::env::current_exe().ok());
            exe.and_then(|e| std::fs::metadata(e).ok()).map(|m| platform::file_identity(&m)).unwrap_or_default()
        })
        .clone()
}

fn unavailable(message: String) -> RpcError {
    RpcError::new("unavailable", message, "check the core log in the state directory")
}

pub fn connect_existing(paths: &Paths) -> Option<Stream> {
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return crate::machine_link::stream(paths).ok();
    }
    platform::connect(&paths.socket).ok()
}

/// The running core, None when there is none; an error when something is
/// there that is not ours to use (`platform::refusal`), never taken for none.
pub fn existing(paths: &Paths) -> Result<Option<Stream>, RpcError> {
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return Ok(crate::machine_link::stream(paths).ok());
    }
    match platform::connect(&paths.socket) {
        Ok(stream) => Ok(Some(stream)),
        Err(e) => platform::refusal(&e).map_or(Ok(None), Err),
    }
}

/// Connects to this session's core, starting it if nobody is listening.
pub fn connect_or_start(paths: &Paths) -> Result<Stream, RpcError> {
    connect_starting(paths, false)
}

pub fn connect_or_start_explicit(paths: &Paths) -> Result<Stream, RpcError> {
    connect_starting(paths, true)
}

/// `connect_or_start` for a person at this terminal (attach): on another
/// machine (`-m`) a connection of its own that stays in front.
pub fn connect_interactive(paths: &Paths) -> Result<Stream, RpcError> {
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return crate::machine_link::interactive(paths);
    }
    connect_starting(paths, false)
}

fn connect_starting(paths: &Paths, explicit: bool) -> Result<Stream, RpcError> {
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return crate::machine_link::stream(paths);
    }
    match platform::connect(&paths.socket) {
        Ok(stream) => return Ok(stream),
        Err(e) => {
            if let Some(error) = platform::connect_error(&e, false) {
                return Err(error);
            }
        }
    }
    if let Some(err) = listening_elsewhere(paths) {
        return Err(err);
    }
    platform::may_autostart(explicit)?;
    paths.create_dirs().map_err(|e| unavailable(format!("cannot start core: {e}")))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.state.join("core.lock"))
        .map_err(|e| unavailable(format!("cannot open core lock: {e}")))?;
    let start = Instant::now();
    loop {
        if let Ok(stream) = platform::connect(&paths.socket) {
            return Ok(stream);
        }
        // A closing connection does not mean serve has released its lock yet.
        // Starting its replacement early would make that process exit immediately.
        if platform::try_lock(&lock) {
            break;
        }
        if start.elapsed() > START_WAIT {
            #[cfg(all(feature = "nearshell", not(feature = "managed")))]
            if std::fs::symlink_metadata(&paths.socket).is_err() {
                return Err(crate::remote_build::socket_lost(&paths.socket));
            }
            return Err(unavailable(format!("core did not stop or start within {} s", START_WAIT.as_secs())));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(lock);
    spawn_core(paths)?;
    wait_for_socket(&paths.socket, "core").map_err(unavailable)
}

pub fn require_existing(paths: &Paths) -> Result<Stream, RpcError> {
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return crate::machine_link::stream(paths);
    }
    platform::connect(&paths.socket)
        .map_err(|e| platform::connect_error(&e, true).unwrap_or_else(|| unavailable(e.to_string())))
}

/// This session's core runs, but on a socket this env doesn't point at.
fn listening_elsewhere(paths: &Paths) -> Option<RpcError> {
    let actual = std::path::PathBuf::from(std::fs::read_to_string(paths.state.join("core.lock")).ok()?);
    if actual == paths.socket || platform::connect(&actual).is_err() {
        return None;
    }
    Some(RpcError::new(
        "unavailable",
        format!("the core listens at {}, but this shell looks at {}", actual.display(), paths.socket.display()),
        "XDG_RUNTIME_DIR or HC_SOCKET differs from where the core started; set HC_SOCKET to the first path",
    ))
}

#[cfg(target_os = "linux")]
fn running_build_id() -> Option<String> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open("/proc/self/exe").ok()?.take(64 << 10).read_to_end(&mut head).ok()?;
    elf_build_id(&head)
}

/// The GNU build-id note of a 64-bit little-endian ELF, from its first bytes.
#[cfg(target_os = "linux")]
fn elf_build_id(elf: &[u8]) -> Option<String> {
    let int = |at: usize, len: usize| {
        let bytes = elf.get(at..at.checked_add(len)?)?;
        Some(bytes.iter().rev().fold(0usize, |n, &b| n << 8 | b as usize))
    };
    if elf.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let (table, size) = (int(0x20, 8)?, int(0x36, 2)?);
    (0..int(0x38, 2)?).find_map(|i| {
        let header = table.checked_add(i.checked_mul(size)?)?;
        if int(header, 4)? != 4 {
            return None; // not PT_NOTE
        }
        let mut at = int(header + 8, 8)?;
        let end = at.checked_add(int(header + 0x20, 8)?)?;
        while at.checked_add(12)? <= end {
            let (name, desc, kind) = (int(at, 4)?, int(at + 4, 4)?, int(at + 8, 4)?);
            let desc_at = (at + 12).checked_add(name.next_multiple_of(4))?;
            if kind == 3 && elf.get(at + 12..at + 12 + name)? == b"GNU\0" {
                let id = elf.get(desc_at..desc_at.checked_add(desc)?)?;
                return Some(id.iter().map(|b| format!("{b:02x}")).collect());
            }
            at = desc_at.checked_add(desc.next_multiple_of(4))?;
        }
        None
    })
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn the_build_is_named_by_the_linkers_build_id() {
    let elf = std::fs::read("/proc/self/exe").unwrap();
    let id = elf_build_id(&elf).expect("the linker stamps a build id");
    assert_eq!(build_id(), format!("elf:{id}"));
    let note = elf.windows(16).position(|w| w[12..] == *b"GNU\0" && w[8..12] == [3, 0, 0, 0]).unwrap() + 16;
    assert_eq!(id.len() / 2, elf[note - 12] as usize);
    assert_eq!(&id[..2], format!("{:02x}", elf[note]));
    assert_eq!(elf_build_id(b"#!/bin/sh\n"), None);
}

pub fn spawn_core(paths: &Paths) -> Result<(), RpcError> {
    start_core(paths, false)
}

/// A holder starting the core again: as [`spawn_core`], but it checks no
/// ConPTY: the file it runs may be a newer build than the holder, with a
/// ConPTY of its own the holder knows nothing of. The new core checks it
/// (`platform::core_preflight`); a refused core leaves its reason in
/// core.log, and the holder backs off as after any core that did not come up.
pub fn respawn_core(paths: &Paths) -> Result<(), RpcError> {
    start_core(paths, true)
}

fn start_core(paths: &Paths, by_holder: bool) -> Result<(), RpcError> {
    // A managed core is its launch agent's to start. A test build without one
    // starts only on an explicit `server start` (as fixtures do), never here.
    #[cfg(feature = "managed")]
    let _ = (paths, by_holder);
    #[cfg(feature = "managed")]
    return match crate::platform::macos_agent::label() {
        Some(label) => crate::platform::macos_agent::kickstart(&label, false),
        None => Err(crate::platform::macos_agent::not_registered()),
    };
    #[cfg(not(feature = "managed"))]
    {
        // Who may start one (Windows Nearshell): at once, not after waiting for a core.
        if let Some(refused) = platform::start_refusal() {
            return Err(refused);
        }
        let exe = EXE.get().cloned().map_or_else(std::env::current_exe, Ok);
        if let Ok(exe) = exe {
            beside_core(&platform::core_executable(&exe), by_holder)?;
        }
        spawn_detached(paths, &["serve"], "core.log").map_err(|e| unavailable(format!("cannot start core: {e}")))
    }
}

/// What must sit beside the core `exe` before it is started: a client checks
/// the ConPTY against its own build's pins; a holder checks nothing.
#[cfg_attr(feature = "managed", allow(dead_code))]
fn beside_core(exe: &std::path::Path, by_holder: bool) -> Result<(), RpcError> {
    if by_holder { Ok(()) } else { platform::conpty_ready(exe) }
}

/// A start refused for good: the start rule said no to who this process
/// runs as, which does not change. Anything else (a job that ends the core,
/// a token or job that could not be read) may pass on a later try.
pub fn refused_for_good(e: &RpcError) -> bool {
    e.kind == "core_unavailable"
}

/// Starts `herdr-core <args>` on its own (Linux: as a user service), logging
/// to the state dir.
pub fn spawn_detached(paths: &Paths, args: &[&str], log: &str) -> std::io::Result<()> {
    paths.create_dirs()?;
    let log = paths.state.join(log);
    let exe = EXE.get().cloned().map_or_else(std::env::current_exe, Ok)?;
    let exe = if args.first() == Some(&"serve") { platform::core_executable(&exe) } else { exe };
    let mut cmd = Command::new(exe);
    #[cfg(not(feature = "managed"))]
    if args.first() == Some(&"serve") {
        platform::core_environment(&mut cmd, &paths.state);
    }
    #[cfg(feature = "managed")]
    if args.first() == Some(&"serve") {
        cmd.env_clear().envs(crate::owner::launch_env(paths).map_err(|e| std::io::Error::other(e.kind))?);
    }
    // Remote: nothing of the user's hc, a login profile's or a terminal's.
    #[cfg(all(feature = "nearshell", not(feature = "managed")))]
    for key in crate::remote_build::launch_removals(
        std::env::vars_os().map(|(k, _)| k).chain(cmd.get_envs().map(|(k, _)| k.to_owned())),
    ) {
        cmd.env_remove(key);
    }
    // A core or holder started from inside a terminal is not that terminal's:
    // ending the terminal must not end them.
    cmd.args(args).env_remove(crate::sweep::VAR).env(crate::sweep::RUNTIME, "1");
    #[cfg(target_os = "linux")]
    if let Some(started) = platform::systemd::spawn(&cmd, &log) {
        return started;
    }
    if platform::spawn_core_job(&mut cmd, &log) {
        return Ok(());
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    platform::spawn_detached(cmd, log)
}

/// How long a handover waits for the holder: its restarts back off from its
/// grace (3 s) up to 60 s apart, and the new core then has to come up.
pub const HANDOVER_WAIT: Duration = Duration::from_secs(75);

/// What came of a core here handing over (`server.restart`) from where this
/// process may not start one: the holder starts the next core, with its own
/// token, from where it was started.
#[derive(Debug, PartialEq)]
pub enum Handover {
    /// A new core answers: its `server.status`.
    Back(Value),
    /// No holder stayed to start one (none was connected, or every one has
    /// exited): the next connection from where a core may start starts it.
    NoHolder,
    /// A holder is still there but brought none back in time.
    NotBack,
}

/// After a handover: a new core (another pid than the one in `before`, its
/// `server.status` from before the handover) that `probe` finds answering,
/// for at most `wait`, while any holder `before` listed is still running
/// (`gone`: its pid has exited). A person at a terminal sees how long so far.
pub fn await_handover(
    before: &Value,
    wait: Duration,
    mut probe: impl FnMut() -> Result<Option<Value>, RpcError>,
    gone: impl Fn(u32) -> bool,
) -> Result<Handover, RpcError> {
    let old = before["pid"].as_u64();
    let holders: Vec<u32> = before["holders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["pid"].as_u64().and_then(|p| u32::try_from(p).ok()))
        .collect();
    let mut new = || -> Result<Option<Value>, RpcError> {
        Ok(probe()?.filter(|status| status["pid"].as_u64().is_some_and(|pid| Some(pid) != old)))
    };
    let start = Instant::now();
    let mut told = Duration::ZERO;
    let tell = std::io::IsTerminal::is_terminal(&std::io::stderr());
    loop {
        // Whether any holder is left, asked before the core is: one that
        // started a core and then left is not missed.
        let left = holders.iter().all(|pid| gone(*pid));
        if let Some(status) = new()? {
            return Ok(Handover::Back(status));
        }
        if left {
            return Ok(Handover::NoHolder);
        }
        let waited = start.elapsed();
        if waited >= wait {
            return Ok(Handover::NotBack);
        }
        if tell && waited >= told + Duration::from_secs(5) {
            told = waited;
            eprintln!(
                "waiting for the core's holder to start it again: {} s of at most {} s",
                waited.as_secs(),
                wait.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(100).min(wait / 4));
    }
}

/// How long one status probe may take: a core that took the connection but
/// does not answer yet is not back yet (Windows pipes have no read timeout).
const PROBE_WAIT: Duration = Duration::from_secs(5);

/// Asks the core here for its `server.status`, one question at a time: each
/// call returns at once, with its answer once there is one. A core that is
/// not ours to use is an error; none there, one going away mid-call or one
/// that has not answered within [`PROBE_WAIT`] is none yet.
pub fn status_probe(paths: &Paths) -> impl FnMut() -> Result<Option<Value>, RpcError> + '_ {
    status_probe_with(move || existing(paths), PROBE_WAIT)
}

fn status_probe_with<S: std::io::Read + std::io::Write + Send + 'static>(
    mut connect: impl FnMut() -> Result<Option<S>, RpcError>,
    patience: Duration,
) -> impl FnMut() -> Result<Option<Value>, RpcError> {
    let mut asked: Option<(Instant, std::sync::mpsc::Receiver<Option<Value>>)> = None;
    move || {
        if asked.is_none() {
            let Some(stream) = connect()? else { return Ok(None) };
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(ask(stream, "server.status").ok());
            });
            asked = Some((Instant::now(), rx));
        }
        let (since, rx) = asked.as_ref().expect("asked");
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(answer) => {
                asked = None;
                Ok(answer)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if since.elapsed() < patience => Ok(None),
            // Given up on (its thread ends with the process), or gone.
            Err(_) => {
                asked = None;
                Ok(None)
            }
        }
    }
}

/// One call on any stream: what [`call`] does on a core's.
fn ask(mut stream: impl std::io::Read + std::io::Write, method: &str) -> Result<Value, RpcError> {
    let lost = |e: std::io::Error| unavailable(format!("lost the core: {e}"));
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}});
    stream.write_all(format!("{req}\n").as_bytes()).map_err(lost)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(lost)?;
    let reply: Value = serde_json::from_str(&line).map_err(|e| unavailable(e.to_string()))?;
    match reply.get("error") {
        Some(err) => Err(RpcError::from_json(err)),
        None => Ok(reply["result"].clone()),
    }
}

/// How long a starting core or holder may take to answer. A busy machine (or
/// one right after an update) can need well over 5 s; giving up early reports
/// a failure while the program is still coming up.
const START_WAIT: Duration = Duration::from_secs(15);

pub fn wait_for_socket(path: &std::path::Path, what: &str) -> Result<Stream, String> {
    let start = Instant::now();
    loop {
        if let Ok(stream) = platform::connect(path) {
            return Ok(stream);
        }
        if start.elapsed() > START_WAIT {
            return Err(format!("{what} did not start within {} s", START_WAIT.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) const CLOSED: &str = "the core closed the connection";

/// A call the core cut off: if a core answers again soon it was a restart
/// (an update, usually) and the command can simply run again. On another
/// machine (`-m`): why its stream ended.
pub fn explain_closed(paths: &Paths, err: RpcError) -> RpcError {
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return if crate::machine_link::lost(&err) { crate::machine_link::ended() } else { err };
    }
    if err.message != CLOSED {
        return err;
    }
    // A loaded machine can take seconds to bring the new core up (seen on CI
    // at over 3 s); only a core that really stopped waits this out.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if connect_existing(paths).is_some() {
            return RpcError::new(
                "unavailable",
                "the core restarted while this ran (an update?)",
                "run the command again; terminals kept running",
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    RpcError::new(
        "unavailable",
        "the core stopped while this ran",
        "run the command again to start it; see core.log in the state directory if it keeps stopping",
    )
}

/// One plain-mode call. Returns the result, the core's error, or `unavailable`.
pub fn call(stream: &Stream, method: &str, params: Value) -> Result<Value, RpcError> {
    let lost = |e: std::io::Error| unavailable(format!("lost the core: {e}"));
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    (&*stream).write_all(format!("{req}\n").as_bytes()).map_err(lost)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(lost)?;
    if line.is_empty() {
        return Err(unavailable(CLOSED.into()));
    }
    let reply: Value = serde_json::from_str(&line).map_err(|e| unavailable(e.to_string()))?;
    match reply.get("error") {
        Some(err) => Err(RpcError::from_json(err)),
        None => Ok(reply["result"].clone()),
    }
}

/// The hc terminal we run in, if it belongs to the core we talk to: its id
/// means nothing to another session's core.
pub fn terminal_id() -> Option<String> {
    // A terminal here means nothing to another machine's core.
    #[cfg(all(unix, feature = "nearshell"))]
    if crate::machine_link::name().is_some() {
        return None;
    }
    let own_core = std::env::var_os("HC_TERMINAL_SOCKET")
        .is_none_or(|s| Paths::from_env().is_ok_and(|p| p.socket.as_os_str() == s));
    std::env::var("HC_TERMINAL_ID").ok().filter(|_| own_core)
}

#[cfg(test)]
mod handover_tests {
    use super::*;

    /// The status a core gave before its handover: its pid and its holders'.
    fn before(pid: u64, holders: &[u64], live: u64) -> Value {
        json!({"pid": pid, "live": live, "holders": holders.iter().map(|h| json!({"pid": h})).collect::<Vec<_>>()})
    }

    const RUNNING: fn(u32) -> bool = |_| false;

    #[test]
    fn a_handover_waits_for_the_holder_to_bring_a_core_back() {
        let mut tries = 0;
        let came = await_handover(
            &before(5, &[6], 1),
            Duration::from_secs(10),
            || {
                tries += 1;
                Ok((tries == 3).then(|| json!({"pid": 7})))
            },
            RUNNING,
        );
        assert_eq!((came, tries), (Ok(Handover::Back(json!({"pid": 7}))), 3));
    }

    /// The core that handed over, still answering (its exit took a while),
    /// is not the one its holder brings back.
    #[test]
    fn the_core_that_handed_over_is_not_taken_for_the_next() {
        let mut tries = 0;
        let came = await_handover(
            &before(5, &[6], 1),
            Duration::from_secs(10),
            || {
                tries += 1;
                Ok(Some(json!({"pid": if tries < 3 { 5 } else { 7 }})))
            },
            RUNNING,
        );
        assert_eq!((came, tries), (Ok(Handover::Back(json!({"pid": 7}))), 3));
    }

    /// Whether a core comes back is the holders' doing, not the terminals':
    /// live terminals with no holder connected bring none back (nothing to
    /// wait for), and a holder with no live terminal left (it still holds
    /// exited ones) may.
    #[test]
    fn what_is_waited_for_is_the_holders_not_the_live_terminals() {
        let mut asked = 0;
        let came = await_handover(
            &before(5, &[], 3),
            Duration::from_secs(10),
            || {
                asked += 1;
                Ok(None)
            },
            RUNNING,
        );
        assert_eq!((came, asked), (Ok(Handover::NoHolder), 1), "asked once, then no holder to wait for");
        let mut tries = 0;
        let came = await_handover(
            &before(5, &[6], 0),
            Duration::from_secs(10),
            || {
                tries += 1;
                Ok((tries == 4).then(|| json!({"pid": 8})))
            },
            RUNNING,
        );
        assert_eq!(came, Ok(Handover::Back(json!({"pid": 8}))));
    }

    /// Once every holder listed has exited, none is coming: the wait ends
    /// there, not at its limit.
    #[test]
    fn holders_that_all_left_end_the_wait_early() {
        let started = Instant::now();
        let mut tries = 0;
        let left = std::cell::Cell::new(false);
        let came = await_handover(
            &before(5, &[6, 9], 2),
            Duration::from_secs(30),
            || {
                tries += 1;
                left.set(tries >= 3);
                Ok(None)
            },
            |pid| pid == 6 || left.get(),
        );
        assert_eq!(came, Ok(Handover::NoHolder));
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn a_holder_that_brings_none_back_is_waited_for_only_so_long() {
        let started = Instant::now();
        assert_eq!(
            await_handover(&before(5, &[6], 2), Duration::from_millis(300), || Ok(None), RUNNING),
            Ok(Handover::NotBack)
        );
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(5), "{took:?}");
    }

    #[test]
    fn a_core_that_is_not_ours_ends_the_wait() {
        let theirs = RpcError::new("pipe_name_taken", "taken", "");
        assert_eq!(
            await_handover(&before(5, &[6], 1), Duration::from_secs(10), || Err(theirs.clone()), RUNNING),
            Err(theirs)
        );
    }

    /// A core that took the connection but does not answer is not back yet,
    /// and does not hold up the wait: the probe returns at once, gives up on
    /// that question after its patience and asks again.
    #[test]
    fn a_core_that_does_not_answer_holds_up_no_probe() {
        struct Silent;
        impl std::io::Read for Silent {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                std::thread::sleep(Duration::from_secs(3600));
                Ok(0)
            }
        }
        impl std::io::Write for Silent {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let connects = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = connects.clone();
        let mut probe = status_probe_with(
            move || {
                counted.set(counted.get() + 1);
                Ok(Some(Silent))
            },
            Duration::from_millis(300),
        );
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(1) {
            let asked = Instant::now();
            assert_eq!(probe(), Ok(None));
            assert!(asked.elapsed() < Duration::from_secs(1), "{:?}", asked.elapsed());
        }
        assert!((2..=5).contains(&connects.get()), "asked again after its patience: {}", connects.get());
    }

    /// A start refused by the rule is refused for good (a holder stops
    /// trying); one that could not read the token or job, or a job that
    /// would end the core, may pass later.
    #[test]
    fn only_the_start_rule_refuses_for_good() {
        let e = |kind: &str| RpcError::new(kind, "", "");
        assert!(refused_for_good(&e("core_unavailable")));
        for kind in ["start_context_unreadable", "core_job_bound", "conpty_missing", "unavailable"] {
            assert!(!refused_for_good(&e(kind)), "{kind}");
        }
    }

    /// Unix starts its core wherever it runs: every restart and install there
    /// takes the direct route, as before.
    #[cfg(unix)]
    #[test]
    fn unix_refuses_no_start() {
        assert!(platform::start_refusal().is_none() && platform::serve_refusal().is_none());
    }

    /// A holder's restart checks no ConPTY: the file it starts may be a newer
    /// build's, beside a ConPTY that build pins (or lays out) and it does not.
    /// The new core checks its own.
    #[cfg(all(windows, feature = "nearshell"))]
    #[test]
    fn a_holder_starts_a_core_beside_a_conpty_its_own_build_does_not_pin() {
        let dir =
            std::env::temp_dir().join(format!("ns-beside-{}-{}", std::process::id(), &platform::random_hex()[..8]));
        std::fs::create_dir_all(dir.join(r"conpty\x64")).unwrap();
        let exe = dir.join("nhc.exe");
        for (file, _) in crate::remote_build::CONPTY {
            std::fs::write(dir.join(file), "a newer build's ConPTY").unwrap();
        }
        assert_eq!(beside_core(&exe, false).unwrap_err().kind, "conpty_missing", "a client checks its pins");
        beside_core(&exe, true).unwrap();
        std::fs::remove_dir_all(dir.join("conpty")).unwrap();
        beside_core(&exe, true).expect("laid out otherwise");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
