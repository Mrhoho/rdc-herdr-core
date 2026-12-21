//! `hc server …`: starting, stopping and restarting the core.

use super::*;

#[derive(Subcommand)]
pub(super) enum ServerCmd {
    Start,
    Stop,
    Status,
    /// Restart the core (e.g. after an update); programs keep running.
    Restart {
        /// Take this shell's environment for new terminals; run from a terminal outside Herdr.
        #[arg(long)]
        fresh: bool,
    },
}

/// Restarts the core here. Where this process may not start one (Windows
/// Nearshell: ssh, an administrator window), the core hands over to its
/// holder and this waits for it: the result is returned. `--fresh` is refused
/// there before anything: it would give the next core this shell's environment.
pub(super) fn restart(paths: &Paths, fresh: bool) -> Result<Option<Out>, RpcError> {
    let refused = crate::platform::start_refusal();
    if fresh && let Some(refused) = &refused {
        return Err(RpcError {
            message: format!(
                "--fresh gives the next core this shell's environment, and from here: {}",
                refused.message
            ),
            hint: format!("run {CLI_NAME} server restart --fresh in a normal window on the desktop"),
            ..refused.clone()
        });
    }
    if fresh && std::env::var_os("HC_TERMINAL_ID").is_some() {
        eprintln!(
            "hc: this shell carries Herdr's environment; run --fresh from a terminal outside Herdr or unset unwanted variables first"
        );
    }
    let environment: std::collections::BTreeMap<_, _> =
        crate::platform::utf8_vars().filter(|(k, _)| !k.starts_with('=')).collect();
    let Some(stream) = client::existing(paths)? else {
        if fresh {
            crate::restart::prepare_start(paths, environment).map_err(|e| {
                RpcError::new("unavailable", e.to_string(), "retry hc server restart --fresh once the core is running")
            })?;
        }
        return Ok(None);
    };
    // What it runs, before it goes: with no live terminal no holder stays to bring it back.
    let before = if refused.is_some() { Some(client::call(&stream, "server.status", json!({}))?) } else { None };
    let params = if fresh {
        let hello = client::call(&stream, "hello", json!({}))?;
        if !hello["features"].as_array().is_some_and(|f| f.contains(&json!("restart_environment"))) {
            return Err(RpcError::new(
                "refused",
                "--fresh needs a newer running core",
                "run hc update, then retry hc server restart --fresh",
            ));
        }
        json!({"environment": environment})
    } else {
        json!({})
    };
    client::call(&stream, "server.restart", params)?;
    wait_closed(&stream);
    let Some(before) = before else { return Ok(None) };
    match client::await_handover(
        &before,
        client::HANDOVER_WAIT,
        client::status_probe(paths),
        crate::platform::pid_gone,
    )? {
        client::Handover::Back(status) => Ok(Some(super::status_out(status))),
        client::Handover::NoHolder => Ok(Some(Out {
            json: json!({"stopped": true, "starts_on_next_connection": true}),
            human:
                "core stopped; no holder stayed to start it again, so the next connection from the desktop starts it"
                    .into(),
        })),
        client::Handover::NotBack => Err(RpcError::new(
            "unavailable",
            format!(
                "the core stopped, and its holder did not start it again within {} s",
                client::HANDOVER_WAIT.as_secs()
            ),
            format!("terminals kept running; run {CLI_NAME} server start in a normal window on the desktop"),
        )),
    }
}

/// Stops the core and returns once it has exited (its connection closes).
pub(super) fn stop(paths: &Paths) -> Result<Out, RpcError> {
    let Some(stream) = client::existing(paths)? else {
        crate::restart::discard_if_stopped(paths);
        return Ok(Out { json: json!({"stopped": false}), human: "no core running".into() });
    };
    let r = client::call(&stream, "server.stop", json!({}))?;
    wait_closed(&stream);
    Ok(Out { json: r, human: "core stopped".into() })
}

/// The core closes every connection when its process exits.
pub(super) fn wait_closed(stream: &crate::platform::Stream) {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30))).ok();
    let _ = (&*stream).read_to_end(&mut Vec::new());
}
