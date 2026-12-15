//! A managed core's launch environment: its private XDG roots and none of a
//! terminal's HC fields. Its launch agent is its only starter
//! (`platform::macos_agent`); there is no owner capability.
use crate::{paths::Paths, rpc::RpcError};
use std::path::Path;

pub fn denied() -> RpcError {
    RpcError::new(
        "managed_launch",
        "this core's launch environment is not its own",
        "open Nearshell, which starts its core",
    )
}

pub fn root(paths: &Paths) -> Result<&Path, RpcError> {
    paths.config.parent().and_then(Path::parent).and_then(Path::parent).ok_or_else(denied)
}

/// Start/restart never inherit a terminal's HC fields or user XDG roots.
/// All other launcher values remain available as the base for programs.
pub fn launch_env(paths: &Paths) -> Result<std::collections::BTreeMap<String, String>, RpcError> {
    let mut env: std::collections::BTreeMap<_, _> = crate::platform::utf8_vars()
        .filter(|(k, _)| {
            !k.starts_with("HC_") && !k.starts_with("XDG_") && !crate::api::IDENTITY_VARS.contains(&k.as_str())
        })
        .collect();
    let root = root(paths)?;
    env.insert("XDG_CONFIG_HOME".into(), root.join("config").display().to_string());
    env.insert("XDG_STATE_HOME".into(), root.join("state").display().to_string());
    Ok(env)
}

/// The hidden serve entry point also fails closed: it cannot bypass the clean
/// launcher by inheriting a shell's routing or task metadata.
pub fn check_launch_env(paths: &Paths) -> Result<(), RpcError> {
    let expected = launch_env(paths)?;
    if crate::platform::utf8_vars().any(|(k, v)| {
        (k.starts_with("HC_") && !(k == crate::sweep::RUNTIME && v == "1"))
            || (k.starts_with("XDG_") && expected.get(&k) != Some(&v))
    }) {
        return Err(denied());
    }
    for k in ["XDG_CONFIG_HOME", "XDG_STATE_HOME"] {
        if std::env::var(k).ok().as_ref() != expected.get(k) {
            return Err(denied());
        }
    }
    Ok(())
}
