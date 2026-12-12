//! Who a connection acts for (Nearshell): the host node, or the Mac app for a
//! phone it relays, declares a device before the other side's first byte.
use super::*;

/// The first request of a plain connection may declare who it acts for;
/// nothing can change that afterwards, in either mode.
pub(super) async fn connection_declare(call: Ctx<'_>, p: Declared) -> Result<Declared, RpcError> {
    let valid_device = p.device.len() == 64 && p.device.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !valid_device {
        return Err(RpcError::invalid_params("device is a key's fingerprint: 64 lower-case hex digits"));
    }
    if !matches!(p.role.as_str(), "admin" | "member") {
        return Err(RpcError::invalid_params("role is admin or member"));
    }
    let declared = call.plain.and_then(|plain| plain.declared.get()).or(call.conn.and_then(|c| c.declared.get()));
    if declared.is_some() {
        return Err(RpcError::new(
            "already_declared",
            "this connection already declared who it acts for",
            "open a new connection",
        ));
    }
    let too_late = || {
        RpcError::new(
            "declare_first",
            "a connection declares who it acts for in its first request",
            "open a new connection and declare before anything else",
        )
    };
    let Some(plain) = call.plain else { return Err(too_late()) };
    if plain.answered.load(std::sync::atomic::Ordering::Relaxed) || plain.declared.set(p.clone()).is_err() {
        return Err(too_late());
    }
    Ok(p)
}

impl Call<'_> {
    /// The device this connection acts for; None for this machine's own user.
    #[allow(dead_code)] // Ownership checks (H2c) read it.
    pub(crate) fn declared(&self) -> Option<&Declared> {
        self.plain.and_then(|plain| plain.declared.get()).or(self.conn.and_then(|c| c.declared.get()))
    }
}
