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
    if call.declared().is_some() {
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
    if plain.answered.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(too_late());
    }
    let mut st = call.lock();
    let seat = st.owners.seat(&p.device, crate::platform::clock_ms());
    let declaration = Declaration { device: p.device.clone(), role: p.role.clone(), seat };
    if plain.declared.set(declaration).is_err() {
        st.owners.leave(seat, crate::platform::clock_ms());
        return Err(too_late());
    }
    drop(st);
    // Its device may be back from away.
    call.layout_due.notify_one();
    Ok(p)
}

/// Ends a connection's seat among the owners when the connection ends,
/// however it ends.
pub(crate) struct Seated<'a>(pub &'a Arc<Core>, pub &'a Plain);

impl Drop for Seated<'_> {
    fn drop(&mut self) {
        if let Some(d) = self.1.declared.get() {
            self.0.lock().owners.leave(d.seat, crate::platform::clock_ms());
            self.0.layout_due.notify_one();
        }
    }
}

impl Call<'_> {
    /// The device this connection acts for; None for this machine's own user.
    pub(crate) fn declared(&self) -> Option<&Declaration> {
        self.plain.and_then(|plain| plain.declared.get()).or(self.conn.and_then(|c| c.declared.get()))
    }
}
