#![allow(dead_code)]

pub mod framed;
pub mod guardian;
pub mod os;

use herdr_core::platform::Stream;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[cfg(not(feature = "nearshell-test"))]
pub const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");
#[cfg(feature = "nearshell-test")]
pub const BIN: &str = env!("CARGO_BIN_EXE_nhc");

/// What tells a core from others: its session, or (then empty) its root.
#[cfg(not(feature = "nearshell-test"))]
const ROOT: (&str, &str) = ("HC_SESSION", "test");
#[cfg(feature = "nearshell-test")]
const ROOT: (&str, &str) = ("NEARSHELL_HC_TEST_ROOT", "");

/// A program that prints every byte it receives as hex, one at a time
/// (GNU and BSD alike; plain od waits for 16 bytes).
pub const BYTES: &str = "stty raw -echo; while :; do dd bs=1 count=1 2>/dev/null | od -An -tx1; done";

/// The folder tests put their scratch data in: `HC_TEST_TMPDIR` if set, else
/// /var/tmp, whose short path keeps socket paths under the macOS limit
/// (Windows: the temp folder).
pub fn test_tmp() -> PathBuf {
    let here = if cfg!(windows) { std::env::temp_dir() } else { "/var/tmp".into() };
    std::env::var_os("HC_TEST_TMPDIR").map_or(here, Into::into)
}

/// An isolated core: its own HC_SESSION and XDG dirs under [`test_tmp`]. In
/// the builds that take no session, its own root there.
pub struct Session {
    pub root: PathBuf,
    pub env: Vec<(String, String)>,
    pub bin: PathBuf,
    pub guardian: guardian::Guardian,
}

impl Session {
    pub fn new() -> Session {
        static N: AtomicU32 = AtomicU32::new(0);
        static WATCHDOG: std::sync::Once = std::sync::Once::new();
        // A hung test should fail in seconds, not stall the suite.
        WATCHDOG.call_once(|| {
            std::thread::spawn(|| {
                // Allow slower hosts the same budget as CI; keep an override for hang diagnosis.
                let limit = std::env::var("HC_TEST_WATCHDOG_S").ok().and_then(|s| s.parse().ok()).unwrap_or(120);
                std::thread::sleep(Duration::from_secs(limit));
                eprintln!("test binary still running after {limit} s: cleaning up and aborting");
                // The detached guardian owns cleanup, even if this binary is SIGKILLed.
                #[cfg(windows)]
                guardian::stop_all();
                std::process::abort();
            });
        });
        let root = test_tmp().join(format!("hc-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["run", "state", "config"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        // These builds make their socket's folder, private.
        #[cfg(feature = "nearshell-test")]
        std::fs::remove_dir(root.join("run")).unwrap();
        // Sends don't wait for fake agents to settle unless a test asks.
        #[cfg(not(feature = "nearshell-test"))]
        let guardian = guardian::Guardian::new(&root, std::path::Path::new(BIN), false);
        #[cfg(feature = "nearshell-test")]
        let guardian = {
            #[cfg(feature = "managed")]
            {
                let config = root.join("config/herdr-core");
                std::fs::create_dir_all(&config).unwrap();
                let socket = format!("socket = '{}'", os::core_socket(&root).display());
                std::fs::write(config.join("config.toml"), socket).unwrap();
            }
            let env = os::env_json(serde_json::json!({"HOME": root, "NEARSHELL_HC_TEST_ROOT": root}));
            guardian::Guardian::with_command(&root, &[BIN, "server", "stop"], env)
        };
        let mut env = vec![("HC_SETTLE_MS".to_string(), "0".to_string())];
        // Windows: pipe names are machine-wide, so each core gets its own.
        if cfg!(all(windows, not(feature = "nearshell-test"))) {
            env.push(("HC_SOCKET".into(), os::upstream_socket(&root).display().to_string()));
        }
        Session { root, env, bin: BIN.into(), guardian }
    }

    pub fn cmd(&self) -> Command {
        self.program(&self.bin)
    }

    /// Any program with this session's environment (its HOME, XDG dirs, env).
    pub fn program(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        let path = std::env::var("PATH").unwrap_or_default();
        // Windows: the Unix tools the tests' scripts use come first.
        #[cfg(windows)]
        let path = format!("{};{path}", os::unix_tools().display());
        os::clear_env(&mut cmd)
            .env("PATH", path)
            .env("HOME", &self.root)
            .env(ROOT.0, if ROOT.1.is_empty() { self.root.as_os_str() } else { ROOT.1.as_ref() })
            .env("NEARSHELL_TEST_SESSION_ID", &self.guardian.nonce)
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .envs(self.env.iter().cloned());
        cmd
    }

    pub fn hc(&self, args: &[&str]) -> Output {
        self.try_hc(args).unwrap()
    }

    /// Runs `hc`, retrying while a binary copied by a test is briefly held open by
    /// a process another test thread is starting ("text file busy").
    #[cfg(unix)]
    fn try_hc(&self, args: &[&str]) -> std::io::Result<Output> {
        let mut tries = 0;
        loop {
            match self.cmd().args(args).stdin(Stdio::null()).output() {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }

    /// Runs `hc` (Windows has no "text file busy").
    #[cfg(windows)]
    fn try_hc(&self, args: &[&str]) -> std::io::Result<Output> {
        self.cmd().args(args).stdin(Stdio::null()).output()
    }

    /// Runs `hc` with `input` piped into it.
    pub fn hc_input(&self, args: &[&str], input: &[u8]) -> Output {
        let mut cmd = self.cmd();
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let feed = std::thread::spawn(move || drop(stdin.write_all(&input)));
        let out = child.wait_with_output().unwrap();
        feed.join().unwrap();
        out
    }

    /// Runs a command that must succeed and returns its JSON stdout.
    pub fn json(&self, args: &[&str]) -> Value {
        let out = self.hc(&[&["--json"], args].concat());
        assert!(out.status.success(), "hc {args:?} failed: {}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("hc {args:?}: bad json ({e}): {}", String::from_utf8_lossy(&out.stdout)))
    }

    /// Runs a command that must fail; returns (exit code, JSON error from stderr).
    pub fn err(&self, args: &[&str]) -> (i32, Value) {
        let out = self.hc(args);
        assert!(!out.status.success(), "hc {args:?} unexpectedly succeeded");
        let err = serde_json::from_slice(&out.stderr)
            .unwrap_or_else(|e| panic!("hc {args:?}: bad json error ({e}): {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap_or(-1), err)
    }

    pub fn socket(&self) -> PathBuf {
        os::core_socket(&self.root)
    }

    pub fn connect_ok(&self) -> bool {
        herdr_core::platform::connect(&self.socket()).is_ok()
    }

    /// A raw plain-mode connection to an already running core.
    pub fn connect(&self) -> Conn {
        let stream = herdr_core::platform::connect(&self.socket()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        Conn { reader: BufReader::new(stream.try_clone().unwrap()), writer: stream }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Do not remove identity/config before stop and process departure.
        let clean = self.guardian.finish();
        if clean {
            let _ = std::fs::remove_dir_all(&self.root);
        }
        assert!(clean || std::thread::panicking(), "test_guardian_cleanup_unconfirmed");
    }
}

/// Reads plain-mode messages until one matches.
pub fn next_event(conn: &mut Conn, mut want: impl FnMut(&Value) -> bool) -> Value {
    loop {
        let mut line = String::new();
        conn.reader.read_line(&mut line).expect("a message");
        let msg: Value = serde_json::from_str(&line).unwrap();
        if want(&msg) {
            return msg;
        }
    }
}

pub struct Conn {
    pub reader: BufReader<Stream>,
    pub writer: Stream,
}

impl Conn {
    pub fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        let req = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.writer, "{req}").unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

/// The env that points `local`'s core at a fake `ssh`: a target containing a host's name
/// runs the remote command as that session's machine would (its own HOME and
/// XDG dirs, `herdr-core` on PATH, nothing else from here); `nohc` is a
/// machine without hc; anything else can't be reached. `otp-` targets need a
/// login first (`<target> exit` asks for code 123456; ssh's master then lets
/// later calls in); `noisy-` targets print a banner before anything. While
/// `<local root>/down` exists, nothing can be reached. HC_TEST_SSH_DELAY
/// (seconds) makes every login take that long, like a real one.
#[cfg(unix)]
pub fn fake_ssh(local: &Session, hosts: &[(&str, &Session)]) -> (String, String) {
    let mut cases = String::new();
    for (host, s) in hosts {
        let r = s.root.display();
        let nonce = &s.guardian.nonce;
        // `<root>/fakebin` first: a test can give a machine its own `uname`.
        let bin_dir = format!("{r}/fakebin:{}", s.bin.parent().unwrap().display());
        cases.push_str(&format!(
            "  *{host}*) exec env -i HOME={r} PATH={bin_dir}:/usr/bin:/bin HC_SESSION=test HC_SETTLE_MS=0 NEARSHELL_TEST_SESSION_ID={nonce} \
             XDG_RUNTIME_DIR={r}/run XDG_STATE_HOME={r}/state XDG_CONFIG_HOME={r}/config sh -c \"$*\" ;;\n"
        ));
    }
    let script = format!(
        "#!/bin/sh\ntarget=$1; shift\nok={root}/otp-ok\nsleep ${{HC_TEST_SSH_DELAY:-0}}\n\
         [ -e {root}/down ] && {{ echo \"ssh: connect to host $target port 22: Connection refused\" >&2; exit 255; }}\ncase \"$target\" in otp-*)\n  \
         if [ \"$*\" = exit ]; then printf 'Verification code: '; read c; [ \"$c\" = 123456 ] || exit 255; touch $ok; exit 0; fi\n  \
         [ -e $ok ] || {{ echo \"$target: Permission denied (keyboard-interactive).\" >&2; exit 255; }} ;;\nesac\n\
         case \"$target\" in noisy-*) echo 'Welcome to rohan!' ;; esac\ncase \"$target\" in\n{cases}  *nohc*) exec env -i HOME=/nonexistent PATH=/usr/bin:/bin sh -c \"$*\" ;;\n  \
         *) echo \"ssh: Could not resolve hostname $target: Name or service not known\" >&2; exit 255 ;;\nesac\n",
        root = local.root.display()
    );
    let path = local.root.join("fake-ssh");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    ("HC_SSH".into(), path.display().to_string())
}

/// On a runner too loaded to keep fixed timings (CI): timing-only checks skip.
pub fn slow_runner() -> bool {
    std::env::var_os("HC_TEST_SLOW_RUNNER").is_some()
}

/// `hc run --bg <args>`: started, not waited on; returns the address.
pub fn run(s: &Session, args: &[&str]) -> String {
    #[cfg(feature = "managed")] // It starts only when told to.
    s.json(&["server", "start"]);
    s.json(&[&["run", "--bg"], args].concat())["address"].as_str().unwrap().to_string()
}

pub fn get(s: &Session, t: &str) -> Value {
    s.json(&["get", t])
}

/// Its text, with up to 100 lines of history.
pub fn text(s: &Session, t: &str) -> String {
    s.json(&["read", t, "--lines", "100"])["text"].as_str().unwrap().to_string()
}

/// A shell script with `r <report>` to send OSC 7501 and `w <name>` to wait for a file.
pub fn script(s: &Session, body: &str) -> String {
    format!(
        "r(){{ printf '\\033]7501;%s\\033\\\\' \"$1\"; }}; w(){{ while [ ! -e {}/$1 ]; do sleep 0.02; done; }}; {body}",
        s.root.display()
    )
}

#[cfg(unix)]
/// A named executable fixture, so reporting agents are distinct from root shells.
pub fn executable(s: &Session, source: &str) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let path = s.root.join(format!("program-{}", N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, source).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    path.to_str().unwrap().into()
}

/// Creates the file a script's `w <name>` waits for.
pub fn touch(s: &Session, name: &str) {
    std::fs::write(s.root.join(name), "").unwrap();
}

#[cfg(unix)]
/// Writes hc to `to` as another build, the way an update brings one: on Linux
/// a copy is the same build, so the copy gets another linker build id.
pub fn write_new_build(to: &std::path::Path) {
    let mut exe = std::fs::read(BIN).unwrap();
    if let Some(note) = exe.windows(16).position(|w| w[12..] == *b"GNU\0" && w[8..12] == [3, 0, 0, 0]) {
        exe[note + 16] ^= 0xff;
    }
    std::fs::write(to, exe).unwrap();
    std::fs::set_permissions(to, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
}

pub fn wait_until(what: &str, ok: impl FnMut() -> bool) {
    wait_until_for(what, Duration::from_secs(10), ok);
}

pub fn wait_until_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
pub fn pid_alive(pid: i64) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// A program on this machine's PATH (the core's cleared one lacks these).
#[cfg(windows)]
pub fn tool(name: &str) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(format!("{name}.exe")))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name}.exe is not on PATH"))
        .display()
        .to_string()
}
