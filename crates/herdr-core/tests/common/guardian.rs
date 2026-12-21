//! Test support only. A detached guardian survives SIGKILL of the test binary
//! (Unix). Windows has no such guardian: the test stops its core itself
//! when it ends, and a test binary that hangs stops them all before it
//! aborts ([`stop_all`]).
#[cfg(unix)]
use std::io::Write;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(unix)]
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/test_session_guardian.py");

#[cfg(unix)]
pub struct Guardian {
    root: PathBuf,
    pub nonce: String,
}
#[cfg(unix)]
impl Guardian {
    /// `managed`: stop the core as a managed one (`server stop` with its scratch root).
    pub fn new(root: &Path, binary: &Path, managed: bool) -> Self {
        let nonce = Self::register(root, binary, managed);
        Self { root: root.into(), nonce }
    }
    pub fn register(root: &Path, binary: &Path, managed: bool) -> String {
        let python = "/usr/bin/python3";
        let cleanup = vec![
            python.to_string(),
            SCRIPT.into(),
            if managed { "managed-stop".into() } else { "upstream-stop".into() },
            root.display().to_string(),
            binary.display().to_string(),
        ];
        Self::register_spec(root, cleanup, serde_json::json!({"PATH":std::env::var("PATH").unwrap_or_default()}))
    }
    /// A cleanup command of the caller's own, run with exactly `environment`
    /// (plus the marker): for a build the script has no stop mode for.
    #[allow(dead_code)] // Only the remote-build tests stop their core this way.
    pub fn with_command(root: &Path, cleanup: &[&str], environment: serde_json::Value) -> Self {
        let cleanup = cleanup.iter().map(|s| s.to_string()).collect();
        let nonce = Self::register_spec(root, cleanup, environment);
        Self { root: root.into(), nonce }
    }
    fn register_spec(root: &Path, cleanup: Vec<String>, environment: serde_json::Value) -> String {
        let python = "/usr/bin/python3";
        let spec = serde_json::json!({"root":root, "owner":std::process::id(), "cleanup":cleanup,
            "marked":true, "environment":environment});
        let mut child = Command::new(python)
            .args(["-B", SCRIPT, "register"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("guardian spawn");
        child.stdin.take().unwrap().write_all(spec.to_string().as_bytes()).expect("guardian registration");
        let output = child.wait_with_output().expect("guardian readiness");
        assert!(output.status.success(), "test_guardian_registration_failed");
        String::from_utf8(output.stdout).unwrap().trim().strip_prefix("READY ").expect("guardian READY").into()
    }
    pub fn finish(&self) -> bool {
        Command::new("/usr/bin/python3")
            .args(["-B", SCRIPT, "finish"])
            .arg(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Record only PIDs observed from this test's private core. launchd may
    /// restore its environment after exec, hiding the nonce from procargs.
    #[allow(dead_code)] // This helper is also included by the managed test binary.
    pub fn observe(&self, pids: &[i64]) {
        assert!(
            Command::new("/usr/bin/python3")
                .args(["-B", SCRIPT, "observe"])
                .arg(&self.root)
                .args(pids.iter().map(ToString::to_string))
                .status()
                .is_ok_and(|status| status.success()),
            "test_guardian_observation_failed"
        );
    }
}

/// The core of one test, stopped when it ends: its stop command and the
/// environment that reaches it.
#[cfg(windows)]
pub struct Guardian {
    cleanup: Vec<String>,
    environment: serde_json::Value,
    pub nonce: String,
}

/// Every guardian not yet finished, for [`stop_all`].
#[cfg(windows)]
static LIVE: std::sync::Mutex<Vec<(Vec<String>, serde_json::Value)>> = std::sync::Mutex::new(Vec::new());

#[cfg(windows)]
impl Guardian {
    /// An upstream core of `root` (`managed` cores are macOS only).
    pub fn new(root: &Path, binary: &Path, managed: bool) -> Self {
        assert!(!managed, "managed cores are macOS only");
        let environment = super::os::env_json(serde_json::json!({
            "HOME": root, "HC_SESSION": "test", "HC_SOCKET": super::os::upstream_socket(root),
            "XDG_CONFIG_HOME": root.join("config"), "XDG_STATE_HOME": root.join("state"),
            "XDG_RUNTIME_DIR": root.join("run"),
        }));
        let cleanup = vec![binary.display().to_string(), "server".into(), "stop".into()];
        Self::with_spec(cleanup, environment)
    }
    /// A cleanup command of the caller's own, run with exactly `environment`.
    #[allow(dead_code)] // Only the remote-build tests stop their core this way.
    pub fn with_command(_root: &Path, cleanup: &[&str], environment: serde_json::Value) -> Self {
        Self::with_spec(cleanup.iter().map(|s| s.to_string()).collect(), environment)
    }
    fn with_spec(cleanup: Vec<String>, environment: serde_json::Value) -> Self {
        LIVE.lock().unwrap().push((cleanup.clone(), environment.clone()));
        Self { cleanup, environment, nonce: herdr_core::platform::random_hex() }
    }
    /// Stops the core; true once its stop succeeded.
    pub fn finish(&self) -> bool {
        LIVE.lock().unwrap_or_else(|p| p.into_inner()).retain(|(c, e)| (c, e) != (&self.cleanup, &self.environment));
        stop(&self.cleanup, &self.environment)
    }
    #[allow(dead_code)] // This helper is also included by the managed test binary.
    pub fn observe(&self, _pids: &[i64]) {}
}

/// Stops every core a guardian still has (a hung test binary, before it aborts).
#[cfg(windows)]
#[allow(dead_code)] // Only binaries with a watchdog call it.
pub fn stop_all() {
    let live = LIVE.lock().unwrap_or_else(|p| p.into_inner()).clone();
    for (cleanup, environment) in live {
        stop(&cleanup, &environment);
    }
}

/// Runs `cleanup` with exactly `environment`, 40 s at most (a core's stop is
/// bounded but not quick).
#[cfg(windows)]
fn stop(cleanup: &[String], environment: &serde_json::Value) -> bool {
    let mut cmd = Command::new(&cleanup[0]);
    cmd.args(&cleanup[1..]).env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for (k, v) in environment.as_object().into_iter().flatten() {
        cmd.env(k, v.as_str().map_or_else(|| v.to_string(), str::to_string));
    }
    let Ok(mut child) = cmd.spawn() else { return false };
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(40) {
        if let Ok(Some(status)) = child.try_wait() {
            return status.success();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    false
}
