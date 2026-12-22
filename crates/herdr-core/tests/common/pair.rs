//! Two scratch cores side by side, and a terminal for a person's commands.
#![allow(dead_code)] // Each test binary uses part of it.
use super::guardian;
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

pub const NHC: &str = env!("CARGO_BIN_EXE_nhc");
/// The device box sees: a key's fingerprint.
pub const DEVICE: &str = "d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0";

/// A scratch core: managed-test on macOS (started by `server start`), the
/// remote build on Linux (its `serve`, started here).
pub struct Core {
    pub root: PathBuf,
    pub guardian: guardian::Guardian,
    pub serve: Option<Child>,
}

impl Core {
    pub fn new(config: &str) -> Core {
        let root = PathBuf::from(format!("/var/tmp/nc-{}", &herdr_core::platform::random_hex()[..12]));
        std::fs::create_dir_all(root.join("config/herdr-core")).unwrap();
        let socket = root.join("run/c.sock");
        let text = format!("socket = '{}'\n{config}", socket.display());
        std::fs::write(root.join("config/herdr-core/config.toml"), text).unwrap();
        #[cfg(feature = "managed")]
        {
            let guardian = guardian::Guardian::new(&root, std::path::Path::new(NHC), true);
            let core = Core { root, guardian, serve: None };
            let out = core.cmd().args(["server", "start"]).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            core
        }
        #[cfg(not(feature = "managed"))]
        {
            let env = serde_json::json!({"PATH": "/usr/bin:/bin", "NEARSHELL_HC_TEST_ROOT": root});
            let guardian = guardian::Guardian::with_command(&root, &[NHC, "server", "stop"], env);
            let serve = Command::new(NHC)
                .arg("serve")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.join("home"))
                .env("NEARSHELL_HC_TEST_ROOT", &root)
                .env("NEARSHELL_TEST_SESSION_ID", &guardian.nonce)
                .env("HC_RUNTIME", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let core = Core { root, guardian, serve: Some(serve) };
            eventually("the core", || herdr_core::platform::connect(&core.socket()).ok());
            core
        }
    }

    #[cfg(not(feature = "managed"))]
    pub fn socket(&self) -> PathBuf {
        self.root.join("run/c.sock")
    }

    /// This core's CLI, as a person's shell runs it.
    pub fn cmd(&self) -> Command {
        let mut c = Command::new(NHC);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("HC_SETTLE_MS", "0")
            .env("NEARSHELL_HC_TEST_ROOT", &self.root)
            .env("NEARSHELL_TEST_SESSION_ID", &self.guardian.nonce)
            .stdin(Stdio::null());
        c
    }

    /// A call of this machine's own user.
    pub fn rpc(&self, method: &str, params: Value) -> Result<Value, herdr_core::rpc::RpcError> {
        let stream = herdr_core::platform::connect(&self.root.join("run/c.sock")).unwrap();
        herdr_core::client::call(&stream, method, params)
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    pub fn json(&self, args: &[&str]) -> Value {
        value(self.cmd().arg("--json").args(args).output().unwrap())
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let clean = self.guardian.finish();
        if let Some(mut serve) = self.serve.take() {
            let _ = serve.kill();
            let _ = serve.wait();
        }
        if clean {
            let _ = std::fs::remove_dir_all(&self.root);
        }
        assert!(clean || std::thread::panicking(), "test_guardian_cleanup_unconfirmed");
    }
}

pub fn value(out: Output) -> Value {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stdout)))
}

/// A failed command's error (`--json`) and exit code.
pub fn error(out: Output) -> (Value, i32) {
    assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let text = String::from_utf8_lossy(&out.stderr);
    let line = text.lines().rev().find(|l| l.starts_with('{')).unwrap_or_else(|| panic!("{text}"));
    (serde_json::from_str::<Value>(line).unwrap()["error"].clone(), out.status.code().unwrap_or(-1))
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

/// Box, and mac whose connect command reaches it as `box` (or as `tee`,
/// keeping what mac sends in `sent.log`); other names fail as a host node's
/// command does, with its error on stderr.
pub struct World {
    pub dir: PathBuf,
    pub boxed: Core,
    pub mac: Core,
}

impl World {
    pub fn new() -> World {
        World::with_box("")
    }

    /// With `config` in box's core's config.
    pub fn with_box(config: &str) -> World {
        let boxed = Core::new(config);
        let dir = PathBuf::from(format!("/var/tmp/nc-w{}", &herdr_core::platform::random_hex()[..10]));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("connect");
        let connect = format!(
            "env -i PATH=/usr/bin:/bin HC_SETTLE_MS=0 NEARSHELL_HC_TEST_ROOT={root} NEARSHELL_TEST_SESSION_ID={nonce} \
             {NHC} connect --device {DEVICE} --role admin",
            root = boxed.root.display(),
            nonce = boxed.guardian.nonce
        );
        let fail = |kind: &str, code: u8| {
            format!(
                r#"echo '{{"error":{{"kind":"{kind}","message":"{kind} for '"$1"'","hint":"h"}}}}' >&2; exit {code}"#
            )
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$1\" >> {d}/spawned.log\necho $$ > {d}/connect.pid\ncase \"$1\" in\n  \
                 box) exec {connect} ;;\n  \
                 tee) tee -a {d}/sent.log | {connect} ;;\n  \
                 revoked) {revoked} ;;\n  offline) {offline} ;;\n  busy) {busy} ;;\n  \
                 plain) echo 'connect: cannot get there' >&2; exit 3 ;;\n  \
                 *) {unknown} ;;\nesac\n",
                d = dir.display(),
                revoked = fail("machine_revoked", 1),
                offline = fail("node_offline", 1),
                busy = fail("busy", 1),
                unknown = fail("machine_unknown", 4),
            ),
        )
        .unwrap();
        herdr_core::platform::make_executable(&script).unwrap();
        let mac = Core::new(&format!("machine_connect = ['{}', '{{machine}}']\n", script.display()));
        World { dir, boxed, mac }
    }

    /// What mac's CLI prints for people (at a terminal).
    pub fn human(&self, args: &[&str]) -> String {
        let mut pty = Pty::new(200, 50);
        let mut child = self.mac.cmd().args(args).stdin(pty.tty()).stdout(pty.tty()).stderr(pty.tty()).spawn().unwrap();
        // Read as it prints: a pty holds little, and a full one stops the writer.
        let mut seen = Vec::new();
        let status = loop {
            pty.drain(&mut seen);
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
        };
        pty.drain(&mut seen);
        let text = String::from_utf8_lossy(&seen).into_owned();
        assert!(status.success(), "{text}");
        text
    }

    pub fn spawned(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("spawned.log")).unwrap_or_default();
        text.lines().map(String::from).collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A pseudo-terminal: its master end, and its slave's path (held open).
pub struct Pty {
    pub master: std::fs::File,
    pub slave: PathBuf,
    pub held: std::fs::File,
}

impl Pty {
    pub fn new(cols: u16, rows: u16) -> Pty {
        use std::os::fd::FromRawFd;
        // SAFETY: plain libc calls on a descriptor we own; ptsname's buffer is copied at once.
        unsafe {
            let fd = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(fd >= 0 && libc::grantpt(fd) == 0 && libc::unlockpt(fd) == 0);
            let slave: PathBuf = std::ffi::CStr::from_ptr(libc::ptsname(fd)).to_string_lossy().into_owned().into();
            let held = std::fs::OpenOptions::new().read(true).write(true).open(&slave).unwrap();
            let pty = Pty { master: std::fs::File::from_raw_fd(fd), slave, held };
            pty.resize(cols, rows);
            pty
        }
    }

    pub fn tty(&self) -> std::fs::File {
        std::fs::OpenOptions::new().read(true).write(true).open(&self.slave).unwrap()
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        use std::os::fd::AsRawFd;
        let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCSWINSZ reads a winsize we own.
        assert_eq!(unsafe { libc::ioctl(self.held.as_raw_fd(), libc::TIOCSWINSZ as _, &size) }, 0);
    }

    /// Whatever is there to read now.
    pub fn drain(&mut self, seen: &mut Vec<u8>) {
        use std::os::fd::AsRawFd;
        loop {
            let mut poll = libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one pollfd we own.
            if unsafe { libc::poll(&mut poll, 1, 200) } <= 0 {
                return;
            }
            let mut buf = [0u8; 4096];
            match self.master.read(&mut buf) {
                Ok(n @ 1..) => seen.extend_from_slice(&buf[..n]),
                _ => return,
            }
        }
    }

    /// Reads until `want` has come (answering the attach's display questions).
    pub fn until(&mut self, seen: &mut Vec<u8>, want: &str) {
        use std::os::fd::AsRawFd;
        let end = Instant::now() + Duration::from_secs(15);
        let fd = self.master.as_raw_fd();
        while !String::from_utf8_lossy(seen).contains(want) {
            assert!(Instant::now() < end, "timed out waiting for {want:?} in {:?}", String::from_utf8_lossy(seen));
            let mut poll = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: one pollfd we own.
            if unsafe { libc::poll(&mut poll, 1, 100) } <= 0 {
                continue;
            }
            let mut buf = [0u8; 4096];
            match self.master.read(&mut buf) {
                Ok(n @ 1..) => seen.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
    }

    /// The slave's line discipline is a person's again: canonical, echoing.
    pub fn cooked(&self) -> bool {
        use std::os::fd::AsRawFd;
        // SAFETY: tcgetattr writes a termios we own.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(self.held.as_raw_fd(), &mut t) }, 0);
        t.c_lflag & libc::ICANON != 0 && t.c_lflag & libc::ECHO != 0
    }
}
