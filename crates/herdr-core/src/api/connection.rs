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
    if p.watch {
        let watch = call.notify.watch(&p.device);
        let declaration =
            Declaration { device: p.device.clone(), role: p.role.clone(), seat: None, watch: Some(watch) };
        if let Err(declaration) = plain.declared.set(declaration) {
            let (id, _) = declaration.watch.expect("a watch");
            call.notify.unwatch(&p.device, id);
            return Err(too_late());
        }
        return Ok(p);
    }
    let mut st = call.lock();
    let seat = st.owners.seat(&p.device, crate::platform::clock_ms());
    let declaration = Declaration { device: p.device.clone(), role: p.role.clone(), seat: Some(seat), watch: None };
    if plain.declared.set(declaration).is_err() {
        st.owners.leave(seat, crate::platform::clock_ms());
        return Err(too_late());
    }
    drop(st);
    // Its device may be back from away.
    call.layout_due.notify_one();
    Ok(p)
}

/// What a watch connection may call, and nothing else: notifications, and
/// the list as `layout.get` gives it. Nothing that reaches what a terminal
/// shows or takes, that changes anything but its own reads and mutes, or
/// that goes on to another machine.
const WATCH_METHODS: &[&str] = &["hello", "notify.read", "notify.apply", "notify.subscribe", "layout.get"];

/// A watch connection's call to anything else, refused before it is routed.
pub(crate) fn watch_refuses(call: &Call<'_>, method: &str) -> Option<RpcError> {
    let watch = call.declared().is_some_and(|d| d.watch.is_some());
    (watch && !WATCH_METHODS.contains(&method)).then(|| {
        // Said once a minute at most, with how many since: a client that
        // keeps trying cannot fill the log.
        static REFUSED: std::sync::Mutex<(Option<std::time::Instant>, u64)> = std::sync::Mutex::new((None, 0));
        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        refused.1 += 1;
        if refused.0.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
            crate::notify::log("watch_refused", &[("count", crate::notify::F::N(refused.1))]);
            *refused = (Some(std::time::Instant::now()), 0);
        }
        RpcError::new(
            "watch_only",
            "this connection only watches notifications and the list",
            "open another connection",
        )
    })
}

/// Ends when a watch connection is replaced by its device's newer one;
/// never for any other connection.
pub(crate) async fn watch_replaced(declared: Option<&Declaration>) {
    match declared.and_then(|d| d.watch.as_ref()) {
        Some((_, end)) => end.notified().await,
        None => std::future::pending().await,
    }
}

/// Ends a connection's seat among the owners when the connection ends,
/// however it ends.
pub(crate) struct Seated<'a>(pub &'a Arc<Core>, pub &'a Plain);

impl Drop for Seated<'_> {
    fn drop(&mut self) {
        let Some(d) = self.1.declared.get() else { return };
        if let Some(seat) = d.seat {
            self.0.lock().owners.leave(seat, crate::platform::clock_ms());
            self.0.layout_due.notify_one();
        }
        if let Some((id, _)) = &d.watch {
            self.0.notify.unwatch(&d.device, *id);
        }
    }
}

impl Call<'_> {
    /// The device this connection acts for; None for this machine's own user.
    pub(crate) fn declared(&self) -> Option<&Declaration> {
        self.plain.and_then(|plain| plain.declared.get()).or(self.conn.and_then(|c| c.declared.get()))
    }
}
