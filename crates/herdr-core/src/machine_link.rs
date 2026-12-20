//! `-m <machine>`: one command on another machine's core. The stream comes
//! from a configured command (`machine_connect` in the config): an argv
//! whose `{machine}` is replaced by the machine's name, run directly (never
//! through a shell) with one end of a socket pair as its stdin and stdout;
//! the other end is this command's connection, as a core's socket would be.
//!
//! The connect command's contract: it relays bytes until either side ends.
//! When it cannot (no such machine, not reachable, refused), it exits with a
//! non-zero status, and its last line on stderr may be an error as
//! `hc --json` prints one: `{"error": {"kind", "message", "hint"}}`. Its
//! stderr is kept and shown only when it failed, after the terminal is
//! restored. Exit codes follow the kind, as for any error: `machine_unknown`
//! 4, a connection that ended while the command ran (`unavailable`) 5, any
//! other reason it could not be reached 1 (`unreachable` when the connect
//! command gave none).

use crate::paths::Paths;
use crate::platform::Stream;
use crate::rpc::RpcError;
use serde_json::{Value, json};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The machine this command runs on; unset: this machine's own core.
static TARGET: OnceLock<String> = OnceLock::new();

/// The command's plain connection, shared by its calls (one connect command
/// for a whole command, however many calls it makes).
static SHARED: Mutex<Option<Stream>> = Mutex::new(None);

/// Every connect command this process started, to report on and to reap.
static CHILDREN: Mutex<Vec<Spawned>> = Mutex::new(Vec::new());

/// The most of a connect command's stderr kept (its end).
const STDERR_KEPT: usize = 16 * 1024;

/// How long a connect command has to end once its stream ended.
const ENDING: Duration = Duration::from_secs(5);

struct Spawned {
    child: Child,
    stderr: Arc<Mutex<Vec<u8>>>,
    reader: Option<std::thread::JoinHandle<()>>,
    status: Option<std::process::ExitStatus>,
}

/// From now on this command runs on `name` (checked: a machine's name).
pub fn set(name: &str) -> Result<(), RpcError> {
    crate::addr::check_machine_name(name)?;
    let _ = TARGET.set(name.into());
    Ok(())
}

/// The machine this command runs on, if not here.
pub fn name() -> Option<&'static str> {
    TARGET.get().map(String::as_str)
}

/// The configured connect command, if any.
pub fn configured(paths: &Paths) -> Option<Vec<String>> {
    crate::config::load(&paths.config).ok()?.machine_connect.filter(|a| a.first().is_some_and(|p| !p.is_empty()))
}

/// The connect command for `name`: each `{machine}` in its arguments
/// replaced inside that argument, so the name is never more than part of
/// one argument; the program (argv[0]) is taken as written.
pub fn argv(template: &[String], name: &str) -> Result<Vec<String>, RpcError> {
    crate::addr::check_machine_name(name)?;
    let Some((program, args)) = template.split_first().filter(|(p, _)| !p.is_empty()) else {
        return Err(unavailable_config());
    };
    Ok(std::iter::once(program.clone()).chain(args.iter().map(|a| a.replace("{machine}", name))).collect())
}

fn unavailable_config() -> RpcError {
    RpcError::new(
        "machines_unavailable",
        "no command to reach other machines is configured",
        "set machine_connect in the config: the command and its arguments, with {machine} for the name",
    )
}

/// A connection to the machine for this command's calls: the shared one,
/// opened (in the background) on first use.
pub fn stream(paths: &Paths) -> Result<Stream, RpcError> {
    let name = name().ok_or_else(|| RpcError::internal("no machine"))?;
    let mut shared = SHARED.lock().unwrap_or_else(|p| p.into_inner());
    if shared.is_none() {
        *shared = Some(open(paths, name, false)?);
    }
    let stream = shared.as_ref().expect("opened");
    stream.try_clone().map_err(|e| RpcError::internal(e.to_string()))
}

/// A connection of its own, for a person at this terminal (attach): it
/// stays in front.
pub fn interactive(paths: &Paths) -> Result<Stream, RpcError> {
    let name = name().ok_or_else(|| RpcError::internal("no machine"))?;
    open(paths, name, true)
}

/// Starts the connect command for `name`. `front`: a person is at this
/// terminal; otherwise the connection says first that it is in the
/// background, so a short command never counts as someone back at the
/// machine.
fn open(paths: &Paths, name: &str, front: bool) -> Result<Stream, RpcError> {
    let template = configured(paths).ok_or_else(unavailable_config)?;
    let argv = argv(&template, name)?;
    let (mine, theirs) = Stream::pair().map_err(|e| RpcError::internal(format!("socketpair: {e}")))?;
    let out = theirs.try_clone().map_err(|e| RpcError::internal(format!("socketpair: {e}")))?;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::from(std::os::fd::OwnedFd::from(out)))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            RpcError::new(
                "machines_unavailable",
                format!("cannot run the command that reaches {name}: {}", e.kind()),
                "check machine_connect in the config",
            )
        })?;
    let stderr = Arc::new(Mutex::new(Vec::new()));
    let reader = child.stderr.take().map(|mut pipe| {
        let kept = stderr.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut buf) {
                let mut kept = kept.lock().unwrap_or_else(|p| p.into_inner());
                kept.extend_from_slice(&buf[..n]);
                let over = kept.len().saturating_sub(STDERR_KEPT);
                kept.drain(..over);
            }
        })
    });
    CHILDREN.lock().unwrap_or_else(|p| p.into_inner()).push(Spawned { child, stderr, reader, status: None });
    if !front {
        // An older core has no presence: it is then in front as before.
        match crate::client::call(&mine, "layout.presence", json!({"foreground": false})) {
            Err(e) if lost(&e) => return Err(ended()),
            _ => {}
        }
    }
    Ok(mine)
}

/// Whether a call failed because the stream ended (not the core's answer).
pub fn lost(e: &RpcError) -> bool {
    e.kind == "unavailable" && (e.message == crate::client::CLOSED || e.message.starts_with("lost the core"))
}

/// Why the machine's stream ended: the connect command's own error when it
/// failed, else that the connection ended. Never that a core restarted: a
/// core here is not involved.
pub fn ended() -> RpcError {
    let name = name().unwrap_or("the machine");
    let deadline = Instant::now() + ENDING;
    let mut children = CHILDREN.lock().unwrap_or_else(|p| p.into_inner());
    // A failed one is the one whose stream ended; else wait for them to end.
    let found = loop {
        let mut alive = false;
        for s in children.iter_mut().filter(|s| s.status.is_none()) {
            match s.child.try_wait() {
                Ok(Some(status)) => s.status = Some(status),
                Ok(None) => alive = true,
                Err(_) => {}
            }
        }
        if let Some(i) = children.iter().position(|s| s.status.is_some_and(|st| !st.success())) {
            break Some(i);
        }
        if !alive || children.iter().any(|s| s.status.is_some()) || Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let Some(i) = found else {
        return RpcError::new(
            "unavailable",
            format!("the connection to {name} ended"),
            "run the command again; its terminals keep running there",
        );
    };
    let s = &mut children[i];
    if let Some(reader) = s.reader.take() {
        // The command has ended, so its stderr has too (unless it passed it on).
        let until = Instant::now() + Duration::from_millis(500);
        while !reader.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        if reader.is_finished() {
            let _ = reader.join();
        }
    }
    let text = String::from_utf8_lossy(&s.stderr.lock().unwrap_or_else(|p| p.into_inner())).into_owned();
    failure(name, s.status.and_then(|st| st.code()), &text)
}

/// The error a failed connect command reported: its last stderr line as
/// `{"error": …}`, else its exit status and last line.
pub fn failure(name: &str, code: Option<i32>, stderr: &str) -> RpcError {
    let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let last = lines.next_back();
    if let Some(e) = last.and_then(|l| serde_json::from_str::<Value>(l).ok()).map(|v| v["error"].clone())
        && let Some(kind) = e["kind"].as_str().filter(|k| !k.is_empty())
    {
        return RpcError::new(
            kind,
            e["message"].as_str().unwrap_or("the machine could not be reached"),
            e["hint"].as_str().unwrap_or_default(),
        );
    }
    // No reason given: like the reasons it gives (exit code 1), not like a
    // connection that ended while a command ran (`unavailable`, 5).
    let message = match code {
        Some(c) => format!("could not reach {name} (exit {c})"),
        None => format!("the connection to {name} was stopped"),
    };
    RpcError::new(
        "unreachable",
        message,
        last.map_or_else(
            || "check machine_connect in the config".to_string(),
            |l| l.chars().take(300).collect::<String>(),
        ),
    )
}

/// The end of the command: its connections close, and every connect command
/// it started ends (killed after a moment if it does not) and is reaped.
pub fn finish() {
    if let Some(s) = SHARED.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    let mut children = CHILDREN.lock().unwrap_or_else(|p| p.into_inner());
    let deadline = Instant::now() + Duration::from_secs(2);
    for s in children.iter_mut().filter(|s| s.status.is_none()) {
        loop {
            match s.child.try_wait() {
                Ok(Some(status)) => {
                    s.status = Some(status);
                    break;
                }
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = s.child.kill();
                    s.status = s.child.wait().ok();
                    break;
                }
            }
        }
    }
}

/// Keys whose strings are terminal addresses, at any depth (as a hub keeps
/// them for a machine's terminals).
const ADDRESS_KEYS: [&str; 5] = ["address", "parent", "terminal", "from", "removed"];

fn map_addresses(v: &mut Value, map: &dyn Fn(&str) -> Option<String>) {
    match v {
        Value::Object(o) => {
            for (k, v) in o.iter_mut() {
                match v {
                    Value::String(s) if ADDRESS_KEYS.contains(&k.as_str()) => {
                        if let Some(next) = map(s) {
                            *s = next;
                        }
                    }
                    _ => map_addresses(v, map),
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| map_addresses(v, map)),
        _ => {}
    }
}

/// A reply as people read it: the machine's own addresses as `machine/t7`,
/// ready to paste into the next command.
pub fn shown(mut v: Value) -> Value {
    if let Some(name) = name() {
        map_addresses(&mut v, &|s| (!s.contains('/')).then(|| format!("{name}/{s}")));
    }
    v
}

/// `shown` undone: the reply as the machine's core gave it, plus `machine`.
pub fn raw(mut v: Value) -> Value {
    if let Some(name) = name() {
        let prefix = format!("{name}/");
        map_addresses(&mut v, &|s| s.strip_prefix(&prefix).filter(|rest| !rest.contains('/')).map(String::from));
        if let Some(o) = v.as_object_mut() {
            o.insert("machine".into(), name.into());
        }
    }
    v
}

/// One address as people read it.
pub fn shown_address(address: &str) -> String {
    match name() {
        Some(name) if !address.contains('/') => format!("{name}/{address}"),
        _ => address.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_replaces_the_placeholder_inside_one_argument_and_only_a_good_name_does() {
        let t: Vec<String> = ["/bin/connect", "--to", "{machine}", "--x={machine}.y"].map(String::from).into();
        assert_eq!(argv(&t, "box").unwrap(), ["/bin/connect", "--to", "box", "--x=box.y"]);
        let named: Vec<String> = ["/opt/{machine}/connect", "{machine}"].map(String::from).into();
        assert_eq!(argv(&named, "box").unwrap(), ["/opt/{machine}/connect", "box"], "the program as written");
        for bad in ["a b", "x;rm", "$(id)", "-rf", "../x", "a/b", "t7", "t1b", "Box", "", &"a".repeat(33)] {
            assert!(argv(&t, bad).is_err(), "{bad:?}");
        }
        assert!(argv(&t, "0123456789abcdef0123456789abcdef").is_err(), "an id, not a name");
        assert_eq!(argv(&[], "box").unwrap_err().kind, "machines_unavailable");
        assert_eq!(argv(&["".into()], "box").unwrap_err().kind, "machines_unavailable");
    }

    #[test]
    fn a_failed_connect_command_reports_its_own_error() {
        let json = r#"{"error":{"kind":"machine_unknown","message":"no machine named nosuch","hint":"see the list"}}"#;
        let e = failure("nosuch", Some(4), &format!("some noise\n{json}\n\n"));
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.hint.as_str()),
            ("machine_unknown", "no machine named nosuch", "see the list")
        );
        assert_eq!(e.exit_code(), 4);
        for kind in ["machine_revoked", "node_offline", "busy"] {
            let line = json!({"error": {"kind": kind, "message": "m"}}).to_string();
            assert_eq!(failure("box", Some(1), &line).kind, kind);
        }
        let e = failure("box", Some(2), "connect: something broke\n");
        assert_eq!(
            (e.kind.as_str(), e.message.as_str(), e.hint.as_str()),
            ("unreachable", "could not reach box (exit 2)", "connect: something broke")
        );
        assert_eq!(e.exit_code(), 1, "as the reasons a connect command gives");
        assert!(!e.message.contains("restarted"));
        assert_eq!(failure("box", None, "").message, "the connection to box was stopped");
    }
}
