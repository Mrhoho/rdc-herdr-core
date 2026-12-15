//! A managed core's lifecycle. Its launch agent starts it, restarts it after a
//! crash and on `server restart` (SIGTERM hands the terminals over to the next
//! core); `server stop` ends it for good (it exits 0, which the agent does not
//! relaunch). Nearshell replaces the installed copy: `update` is refused.
use super::*;
use crate::platform::macos_agent;
use std::path::Path;
use std::time::{Duration, Instant};
mod shutdown;

/// `serve`: a product core runs only from its launch agent. A test build may
/// also be started directly (fixtures start their own cores).
pub(super) fn enter_serve(launchd: bool, via: Option<&Path>) -> Result<(), RpcError> {
    if launchd {
        return macos_agent::enter(via);
    }
    if cfg!(feature = "nearshell-test") { Ok(()) } else { Err(macos_agent::not_launched()) }
}

/// A launch agent's core gives up for good on a permanent failure (exit 0).
pub(super) fn launch_failed(error: RpcError) -> Result<(), RpcError> {
    if macos_agent::info().is_some() {
        macos_agent::give_up(&error.message);
    }
    Err(error)
}

pub(super) fn command(paths: &Paths, cmd: &Cmd) -> Result<Option<Out>, RpcError> {
    let action = match cmd {
        Cmd::Update { .. } => return crate::branding::upstream_distribution().map(|()| None),
        Cmd::Server { action: action @ (ServerCmd::Start | ServerCmd::Stop | ServerCmd::Restart { .. }) } => action,
        _ => return Ok(None),
    };
    let out = match action {
        ServerCmd::Restart { fresh: true } => {
            return Err(RpcError::invalid_params("a managed core's environment comes from its launch agent"));
        }
        ServerCmd::Stop => {
            let result = match client::connect_existing(paths) {
                Some(stream) => shutdown::request(paths, &stream, "server.stop", json!({}))?,
                None => {
                    shutdown::require_absent(paths)?;
                    json!({"stopped":false})
                }
            };
            Out { human: "managed core stopped".into(), json: result }
        }
        ServerCmd::Restart { .. } => Out { human: "managed core restarted".into(), json: restart(paths)? },
        _ => {
            let stream = match client::connect_existing(paths) {
                Some(stream) => stream,
                None => {
                    start(paths)?;
                    client::wait_for_socket(&paths.socket, "managed core")
                        .map_err(|e| RpcError::new("unavailable", e, "see core.log in the state directory"))?
                }
            };
            Out { human: "managed core running".into(), json: client::call(&stream, "server.status", json!({}))? }
        }
    };
    Ok(Some(out))
}

/// The launch agent starts the core; a test build without one starts it directly.
fn start(paths: &Paths) -> Result<(), RpcError> {
    match macos_agent::label() {
        Some(_) => client::spawn_core(paths),
        None => client::spawn_detached(paths, &["serve"], "core.log")
            .map_err(|e| RpcError::new("unavailable", format!("cannot start core: {e}"), "see core.log")),
    }
}

/// How long a restart may take: the old core's handover (holders saying
/// goodbye, sweeps) and the new one adopting the terminals.
const RESTART_WAIT: Duration = Duration::from_secs(60);

/// A core started since the restart was asked: another pid than before, and
/// when the old pid could not be read, one whose uptime fits in that time.
fn restarted(status: &Value, before: Option<u64>, since: Duration) -> bool {
    let Some(pid) = status["pid"].as_u64() else { return false };
    match before {
        Some(old) => pid != old,
        None => status["uptime_ms"].as_u64().is_some_and(|up| u128::from(up) <= since.as_millis()),
    }
}

/// Under the launch agent: `launchctl kickstart -k`, then the new core's status.
/// A test core started directly hands over and is started again directly.
fn restart(paths: &Paths) -> Result<Value, RpcError> {
    let asked = Instant::now();
    let before = client::connect_existing(paths)
        .and_then(|stream| client::call(&stream, "server.status", json!({})).ok())
        .and_then(|status| status["pid"].as_u64());
    match macos_agent::label() {
        Some(label) => macos_agent::kickstart(&label, true)?,
        None => {
            if let Some(stream) = client::connect_existing(paths) {
                shutdown::request(paths, &stream, "server.restart", json!({}))?;
            }
            start(paths)?;
        }
    }
    let deadline = Instant::now() + RESTART_WAIT;
    loop {
        if let Some(stream) = client::connect_existing(paths)
            && let Ok(status) = client::call(&stream, "server.status", json!({}))
            && restarted(&status, before, asked.elapsed())
        {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(RpcError::new(
                "unavailable",
                "the core did not restart in time",
                "see core.log in the state directory",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod restart_tests {
    use super::*;

    #[test]
    fn an_unreadable_old_core_is_not_taken_for_the_restarted_one() {
        let old = json!({"pid": 10, "uptime_ms": 600_000});
        let new = json!({"pid": 11, "uptime_ms": 200});
        assert!(!restarted(&old, Some(10), Duration::from_secs(5)));
        assert!(restarted(&new, Some(10), Duration::from_secs(5)));
        // The old pid was not read: only a core younger than the restart counts.
        assert!(!restarted(&old, None, Duration::from_secs(5)));
        assert!(restarted(&new, None, Duration::from_secs(5)));
    }
}
