//! A scratch root of the remote build (`--features nearshell-test`), as
//! `<home>/.local/share/nearshell/<bundle>` is on a machine: empty, or with a
//! core that `serve` runs here.
#![allow(dead_code)] // Each test binary uses part of it.
use super::{guardian, os};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const NHC: &str = env!("CARGO_BIN_EXE_nhc");

/// The root, the build that runs commands in it, and the core `serve` runs.
pub struct World {
    pub dir: PathBuf,
    pub root: PathBuf,
    pub bin: PathBuf,
    serve: Option<Child>,
    pub guardian: guardian::Guardian,
}

/// Starts a program just copied into place. Another test's fork may hold the
/// copy open for writing for a moment longer (Linux: ETXTBSY).
pub fn unbusy<T>(mut start: impl FnMut() -> std::io::Result<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match start() {
            Err(e) if cfg!(target_os = "linux") && e.raw_os_error() == Some(26) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            r => return r.unwrap(),
        }
    }
}

pub fn build_info(bin: &Path) -> Value {
    value(unbusy(|| os::clear_env(&mut Command::new(bin)).args(["build-info", "--json"]).output()))
}

impl World {
    /// A root no core runs in yet.
    pub fn empty(bin: &Path) -> World {
        let dir = os::scratch("nm");
        let root = dir.join("r");
        std::fs::create_dir_all(&root).unwrap();
        // Stops the core whatever build runs there (the installed binary changes).
        let stop = dir.join(os::exe("stop-nhc"));
        std::fs::copy(NHC, &stop).unwrap();
        let env = os::env_json(json!({"NEARSHELL_HC_TEST_ROOT": root}));
        let guardian = guardian::Guardian::with_command(&root, &[stop.to_str().unwrap(), "server", "stop"], env);
        World { dir, root, bin: bin.into(), serve: None, guardian }
    }

    /// A root whose core `bin` serves, started here.
    pub fn new(bin: &Path) -> World {
        World::with_config(bin, "")
    }

    /// With `config` in its config file.
    pub fn with_config(bin: &Path, config: &str) -> World {
        let mut world = World::empty(bin);
        if !config.is_empty() {
            let file = world.root.join("config/herdr-core/config.toml");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, config).unwrap();
        }
        let log = std::fs::File::create(world.dir.join("core.log")).unwrap();
        let serve = os::clear_env(&mut Command::new(bin))
            .arg("serve")
            .env("HOME", world.dir.join("home"))
            .env("XDG_RUNTIME_DIR", world.dir.join("run"))
            .env("NEARSHELL_HC_TEST_ROOT", &world.root)
            .env("NEARSHELL_TEST_SESSION_ID", &world.guardian.nonce)
            .env("HC_RUNTIME", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        world.serve = Some(serve);
        eventually("the core", || herdr_core::platform::connect(&world.socket()).ok());
        world
    }

    pub fn socket(&self) -> PathBuf {
        #[cfg(unix)]
        return self.root.join("run/c.sock");
        #[cfg(windows)]
        return herdr_core::paths::test_socket(&self.root).unwrap();
    }

    pub fn rpc(&self, method: &str, params: Value) -> Result<Value, herdr_core::rpc::RpcError> {
        let stream = herdr_core::platform::connect(&self.socket()).unwrap();
        herdr_core::client::call(&stream, method, params)
    }

    /// `<bin>` as a person's shell there runs it (a core it needs starts on its own).
    pub fn command(&self, bin: &Path) -> Command {
        let mut c = Command::new(bin);
        os::clear_env(&mut c)
            .env("HOME", self.dir.join("home"))
            .env("NEARSHELL_HC_TEST_ROOT", &self.root)
            .env("NEARSHELL_TEST_SESSION_ID", &self.guardian.nonce)
            .stdin(Stdio::null());
        c
    }

    /// `<bin> --json <args>`.
    pub fn cli_as(&self, bin: &Path, args: &[&str]) -> Output {
        unbusy(|| self.command(bin).arg("--json").args(args).output())
    }

    pub fn cli(&self, args: &[&str]) -> Output {
        self.cli_as(&self.bin, args)
    }

    pub fn cli_error(&self, args: &[&str]) -> Value {
        error(self.cli(args))
    }

    /// Where the core is installed in the root.
    pub fn installed(&self) -> PathBuf {
        self.root.join("bin").join(os::exe("nhc"))
    }

    /// Puts `bin` (a build, or anything else) where the core is installed, swapped in whole.
    pub fn place(&self, bin: &Path) {
        let staged = self.root.join("bin/.staged");
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::copy(bin, &staged).unwrap();
        herdr_core::platform::make_executable(&staged).unwrap();
        std::fs::rename(&staged, self.installed()).unwrap();
    }

    /// Stops whatever core runs there, as its own stop does.
    pub fn stop(&self) {
        let out = os::clear_env(&mut Command::new(self.dir.join(os::exe("stop-nhc"))))
            .args(["--json", "server", "stop"])
            .env("NEARSHELL_HC_TEST_ROOT", &self.root)
            .output()
            .unwrap();
        value(out);
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let clean = self.guardian.finish();
        if let Some(mut serve) = self.serve.take() {
            let _ = serve.kill();
            let _ = serve.wait();
        }
        if clean {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
        assert!(clean || std::thread::panicking(), "test_guardian_cleanup_unconfirmed");
    }
}

pub fn value(out: Output) -> Value {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

pub fn error(out: Output) -> Value {
    assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let text = String::from_utf8_lossy(&out.stderr);
    let last = text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or_default();
    serde_json::from_str::<Value>(last).unwrap_or_else(|_| panic!("{text}"))["error"].clone()
}

pub fn eventually<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(found) = f() {
            return found;
        }
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The builds scripts/check-remote.sh froze: this one (`cur`), an older
/// release, another build of the same release, one built for another bundle.
pub fn variants() -> [(PathBuf, Value); 4] {
    let dir = PathBuf::from(std::env::var("NEARSHELL_REMOTE_TEST_BINS").expect("run scripts/check-remote.sh"));
    ["cur", "old", "fork", "other"].map(|name| {
        let bin = dir.join(os::exe(&format!("nhc-{name}")));
        let build = build_info(&bin);
        (bin, build)
    })
}
