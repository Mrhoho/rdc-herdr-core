//! `-m <machine>`: commands on another machine's core through the configured
//! connect command. Two scratch cores: `mac`, whose CLI runs the commands,
//! and `box`, reached by a connect command that runs box's `connect` for a
//! device, as a host node does.
#![cfg(all(unix, feature = "nearshell"))]

#[path = "common/guardian.rs"]
#[allow(dead_code)]
mod guardian;

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const NHC: &str = env!("CARGO_BIN_EXE_nhc");
/// The device box sees: a key's fingerprint.
const DEVICE: &str = "d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0";

/// A scratch core: managed-test on macOS (started by `server start`), the
/// remote build on Linux (its `serve`, started here).
struct Core {
    root: PathBuf,
    guardian: guardian::Guardian,
    serve: Option<Child>,
}

impl Core {
    fn new(config: &str) -> Core {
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
            let env = json!({"PATH": "/usr/bin:/bin", "NEARSHELL_HC_TEST_ROOT": root});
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
    fn socket(&self) -> PathBuf {
        self.root.join("run/c.sock")
    }

    /// This core's CLI, as a person's shell runs it.
    fn cmd(&self) -> Command {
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

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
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

fn value(out: Output) -> Value {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stdout)))
}

/// A failed command's error (`--json`) and exit code.
fn error(out: Output) -> (Value, i32) {
    assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let text = String::from_utf8_lossy(&out.stderr);
    let line = text.lines().rev().find(|l| l.starts_with('{')).unwrap_or_else(|| panic!("{text}"));
    (serde_json::from_str::<Value>(line).unwrap()["error"].clone(), out.status.code().unwrap_or(-1))
}

fn eventually<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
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
struct World {
    dir: PathBuf,
    boxed: Core,
    mac: Core,
}

impl World {
    fn new() -> World {
        World::with_box("")
    }

    /// With `config` in box's core's config.
    fn with_box(config: &str) -> World {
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
    fn human(&self, args: &[&str]) -> String {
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

    fn spawned(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("spawned.log")).unwrap_or_default();
        text.lines().map(String::from).collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn addresses(list: &Value) -> Vec<String> {
    list["terminals"].as_array().unwrap().iter().map(|t| t["address"].as_str().unwrap().to_string()).collect()
}

/// The core keeps no machines (Nearshell's node service does): every
/// machine method and `nhc machine`, whatever follows it, say where they
/// went, and a machines.json left in the state is never read, so nothing
/// dials it.
#[test]
fn this_core_keeps_no_machines() {
    let mac = Core::new("");
    let mark = mac.root.join("dialed");
    let via = mac.root.join("via.sh");
    std::fs::write(&via, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", mark.display())).unwrap();
    std::fs::set_permissions(&via, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let state = find(&mac.root, "core.json").expect("the core's state").parent().unwrap().to_path_buf();
    let rohan = json!([{"name": "rohan", "target": via, "via": true, "session": null,
        "id": "0123456789abcdef0123456789abcdef", "host": "rohan", "version": "0"}]);
    std::fs::write(state.join("machines.json"), rohan.to_string()).unwrap();
    value(mac.cmd().args(["--json", "server", "restart"]).output().unwrap());
    let calls = [
        ("machine.add", json!({"target": "rohan"})),
        ("machine.connect", json!({"machine": "rohan"})),
        ("machine.rename", json!({"machine": "rohan", "new_name": "gondor"})),
        ("machine.rm", json!({"machine": "rohan"})),
    ];
    for (method, params) in calls {
        let stream = eventually("the core back", || herdr_core::platform::connect(&mac.root.join("run/c.sock")).ok());
        let e = herdr_core::client::call(&stream, method, params).unwrap_err();
        assert_eq!(e.kind, "machines_moved", "{method}: {}", e.message);
        assert!(e.hint.contains("nearshell-node --mac machine") && e.hint.contains("nhc -m"), "{}", e.hint);
    }
    // 526's `nhc -m` names terminals from `machine.list` before every space,
    // tab and pane command: as it read them, there are none.
    let stream = herdr_core::platform::connect(&mac.root.join("run/c.sock")).unwrap();
    let here = herdr_core::client::call(&stream, "server.status", json!({})).unwrap()["core"]["id"].clone();
    assert!(here.is_string(), "{here}");
    let listed = herdr_core::client::call(&stream, "machine.list", json!({})).unwrap();
    assert_eq!(listed, json!({"machines": []}));
    for args in [&["machine", "ls"][..], &["machine", "add", "rohan", "--install", "--hold"], &["machine"]] {
        let (e, code) = error(mac.run(&[&["--json"][..], args].concat()));
        assert_eq!((e["kind"].as_str(), code), (Some("machines_moved"), 1), "{args:?}: {e}");
    }
    let help = String::from_utf8(mac.run(&["--help"]).stdout).unwrap();
    assert!(!help.contains("machine add"), "{help}");
    // Unfiltered subscribers hear of no machine, and none is dialed.
    let stream = herdr_core::platform::connect(&mac.root.join("run/c.sock")).unwrap();
    let snapshot = herdr_core::client::call(&stream, "events.subscribe", json!({})).unwrap();
    assert!(snapshot["machines"].as_array().is_none_or(|m| m.is_empty()), "{snapshot}");
    std::thread::sleep(Duration::from_secs(1));
    assert!(!mark.exists(), "the old machines.json was dialed");
}

fn find(dir: &std::path::Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
        if entry.file_type().ok()?.is_dir()
            && let Some(found) = find(&path, name)
        {
            return Some(found);
        }
    }
    None
}

#[test]
fn commands_run_on_the_machine_with_its_addresses() {
    let w = World::new();
    // More than ten terminals there: t10 and t1b (the twentieth) are not decimal past t9.
    for i in 1..=21 {
        let program: &[&str] = if i == 20 { &["cat"] } else { &["sleep", "300"] };
        let name = format!("n{i}");
        let name = if i == 11 { "ta" } else { name.as_str() };
        w.boxed.json(&[&["run", "--bg", "--name", name][..], program].concat());
    }
    let here = w.mac.json(&["ls"]);
    assert_eq!(addresses(&here), Vec::<String>::new(), "mac's own core has none");

    // --json: the machine's core as it answered, and which machine.
    let there = w.mac.json(&["-m", "box", "ls"]);
    assert_eq!(there["machine"], "box");
    let all = addresses(&there);
    assert_eq!(all.len(), 21);
    assert!(all.contains(&"t10".into()) && all.contains(&"t1b".into()) && !all.iter().any(|a| a.contains('/')));
    // For people: box's addresses as they go into the next command.
    let human = w.human(&["-m", "box", "ls"]);
    assert!(human.contains("box/t1b") && human.contains("box/t10") && !human.contains(" t1b "), "{human}");
    // -m after the command, and by name (`ta`, not an id) and by address.
    let got = w.mac.json(&["get", "-m", "box", "ta"]);
    assert_eq!((got["address"].clone(), got["machine"].clone()), (json!("t11"), json!("box")));

    // send by `box/t1b` (routed by its prefix), then read it back.
    let sent = w.mac.json(&["send", "box/t1b", "hello from mac"]);
    assert_eq!(sent["machine"], "box");
    eventually("the text there", || {
        let read = String::from_utf8(w.mac.run(&["-m", "box", "read", "t1b"]).stdout).unwrap();
        read.contains("hello from mac").then_some(())
    });
    // run there: in its home, not this folder; --on is -m.
    // From a folder of this machine's: it means nothing there and is not sent.
    let ran = value(
        w.mac
            .cmd()
            .current_dir(&w.dir)
            .args(["--json", "run", "--on", "box", "--bg", "sleep", "300"])
            .output()
            .unwrap(),
    );
    assert_eq!((ran["address"].clone(), ran["machine"].clone()), (json!("t1d"), json!("box")));
    let human = w.human(&["-m", "box", "run", "--bg", "sleep", "300"]);
    assert!(human.contains("box/t1f started"), "{human}");
    let cwd = w.boxed.json(&["get", "t1d"])["cwd"].clone();
    assert_ne!(cwd, json!(w.dir), "the core's own start, not the caller's folder");

    // put: a file here goes beside the terminal there.
    let file = w.dir.join("note.txt");
    std::fs::write(&file, "put across").unwrap();
    let put = w.mac.json(&["-m", "box", "put", "t1b", file.to_str().unwrap()]);
    let landed = put["path"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(landed).unwrap(), "put across");

    // Spaces there: a new one is this device's; prefixes for people, raw JSON.
    let space = w.mac.json(&["space", "new", "--on", "box", "--name", "far-work", "sleep", "300"]);
    assert_eq!(space["machine"], "box");
    assert_eq!(space["owners"].as_object().unwrap().values().next().unwrap(), DEVICE);
    let ls = w.human(&["-m", "box", "space", "ls"]);
    assert!(ls.contains("far-work") && ls.contains("box/t1g"), "{ls}");
    assert!(w.mac.run(&["-m", "box", "pane", "rename", "box/t1g", "logs"]).status.success());

    // One connect command per command, however many calls it makes.
    let before = w.spawned().len();
    w.mac.json(&["-m", "box", "space", "ls"]);
    assert_eq!(w.spawned().len(), before + 1);
}

#[test]
fn a_space_that_is_not_this_devices_takes_typing_only_once_taken() {
    let w = World::new();
    // Box's own user makes the Space: theirs.
    w.boxed.json(&["space", "new", "--name", "theirs", "cat"]);
    let t = "t1";
    let (e, _) = error(w.mac.cmd().args(["--json", "-m", "box", "send", t, "x"]).output().unwrap());
    assert_eq!(e["kind"], "not_owner");
    assert!(e["hint"].as_str().unwrap().contains("-m box space take"), "{e}");
    let taken = w.mac.json(&["-m", "box", "space", "take", "theirs"]);
    assert_eq!(taken["owners"].as_object().unwrap().values().next().unwrap(), DEVICE);
    w.mac.json(&["-m", "box", "send", t, "now mine"]);
    // Here there is nothing to take.
    let (e, _) = error(w.mac.cmd().args(["--json", "space", "take", "theirs"]).output().unwrap());
    assert_eq!(e["kind"], "only_devices");
}

#[test]
fn a_failed_connect_command_says_why_and_never_that_a_core_restarted() {
    let w = World::new();
    for (name, kind, code) in [
        ("nosuch", "machine_unknown", 4),
        ("revoked", "machine_revoked", 1),
        ("offline", "node_offline", 1),
        ("busy", "busy", 1),
    ] {
        let (e, exit) = error(w.mac.cmd().args(["--json", "-m", name, "ls"]).output().unwrap());
        assert_eq!((e["kind"].as_str().unwrap(), exit), (kind, code), "{e}");
        assert_eq!(e["message"], format!("{kind} for {name}"));
    }
    let out = w.mac.run(&["-m", "nosuch", "ls"]);
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("machine_unknown for nosuch") && !text.contains("restarted"), "{text}");
    // Not our format: its exit status and what it said.
    // Its exit code is the kind's, as for the reasons a connect command gives.
    let (e, code) = error(w.mac.cmd().args(["--json", "-m", "plain", "ls"]).output().unwrap());
    assert_eq!((e["kind"].clone(), code), (json!("unreachable"), 1));
    assert_eq!(e["message"], "could not reach plain (exit 3)");
    // Without --json: the same code.
    let out = w.mac.run(&["-m", "nosuch", "ls"]);
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(e["hint"], "connect: cannot get there");
}

#[test]
fn bad_names_are_never_run_and_nothing_goes_through_a_shell() {
    let w = World::new();
    for bad in ["a;touch x", "$(id)", "-rf", "Box", "t7", "a/b", "0123456789abcdef0123456789abcdef"] {
        let (e, _) = error(w.mac.cmd().args(["--json", &format!("--machine={bad}"), "ls"]).output().unwrap());
        assert_eq!(e["kind"], "invalid_params", "{bad}");
    }
    assert_eq!(w.spawned(), Vec::<String>::new(), "nothing ran");
    // Two machines in one command.
    let (e, _) = error(w.mac.cmd().args(["--json", "-m", "box", "send", "far/t1", "x"]).output().unwrap());
    assert_eq!(e["kind"], "cross_machine");
    let (e, _) = error(w.mac.cmd().args(["--json", "pane", "swap", "box/t1", "far/t1"]).output().unwrap());
    assert_eq!(e["kind"], "cross_machine");
    // A command needing an address takes none from the terminal it runs in.
    let (e, _) = error(w.mac.cmd().args(["--json", "-m", "box", "read"]).env("HC_TERMINAL_ID", "t1").output().unwrap());
    assert_eq!(e["kind"], "address_required");
    // This machine's own commands are refused.
    let (e, _) = error(w.mac.cmd().args(["--json", "-m", "box", "server", "stop"]).output().unwrap());
    assert_eq!(e["kind"], "usage");
    assert!(w.spawned().is_empty());

    // The argv is run as it is: a recorder sees `{machine}` inside its argument.
    let record = w.dir.join("record");
    std::fs::write(&record, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}/argv.log\nexit 1\n", w.dir.display()))
        .unwrap();
    herdr_core::platform::make_executable(&record).unwrap();
    let config = w.mac.root.join("config/herdr-core/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let text = text.lines().filter(|l| !l.starts_with("machine_connect")).collect::<Vec<_>>().join("\n");
    std::fs::write(&config, format!("{text}\nmachine_connect = ['{}', 'at {{machine}} $HOME;x']\n", record.display()))
        .unwrap();
    error(w.mac.run(&["--json", "-m", "box", "ls"]));
    let argv = std::fs::read_to_string(w.dir.join("argv.log")).unwrap();
    assert_eq!(argv, "at box $HOME;x\n");
}

#[test]
fn without_a_connect_command_machines_are_as_before() {
    let mac = Core::new("");
    let (e, _) = error(mac.cmd().args(["--json", "-m", "box", "ls"]).output().unwrap());
    assert_eq!(e["kind"], "machines_unavailable");
    // An address of a machine this core doesn't know: its own answer.
    let (e, _) = error(mac.cmd().args(["--json", "send", "box/t1", "x"]).output().unwrap());
    assert_eq!(e["kind"], "machine_unknown");
}

#[test]
fn a_command_says_first_that_it_is_in_the_background_and_attach_does_not() {
    let w = World::new();
    w.boxed.json(&["run", "--bg", "sleep", "300"]);
    w.mac.json(&["-m", "tee", "ls"]);
    let sent = std::fs::read_to_string(w.dir.join("sent.log")).unwrap();
    let first: Value = serde_json::from_str(sent.lines().next().unwrap()).unwrap();
    assert_eq!(
        (first["method"].clone(), first["params"].clone()),
        (json!("layout.presence"), json!({"foreground": false}))
    );
    assert_eq!(sent.lines().count(), 2, "then the command's one call: {sent}");
    // An attach (a person at this terminal) starts with its hello.
    std::fs::remove_file(w.dir.join("sent.log")).unwrap();
    let mut pty = Pty::new(80, 24);
    let mut child = w
        .mac
        .cmd()
        .args(["-m", "tee", "attach", "t1"])
        .stdin(pty.tty())
        .stdout(pty.tty())
        .stderr(pty.tty())
        .spawn()
        .unwrap();
    eventually("its first bytes there", || std::fs::metadata(w.dir.join("sent.log")).ok().filter(|m| m.len() > 0));
    pty.master.write_all(b"\x1c").unwrap();
    pty.until(&mut Vec::new(), "[detached from tee/t1]");
    assert!(child.wait().unwrap().success());
    // Its hello line, then frames.
    let sent = std::fs::read(w.dir.join("sent.log")).unwrap();
    let line = sent.split(|b| *b == b'\n').next().unwrap();
    let first: Value = serde_json::from_slice(line).unwrap();
    assert_eq!(first["method"], "hello");
}

/// A pseudo-terminal: its master end, and its slave's path (held open).
struct Pty {
    master: std::fs::File,
    slave: PathBuf,
    held: std::fs::File,
}

impl Pty {
    fn new(cols: u16, rows: u16) -> Pty {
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

    fn tty(&self) -> std::fs::File {
        std::fs::OpenOptions::new().read(true).write(true).open(&self.slave).unwrap()
    }

    fn resize(&self, cols: u16, rows: u16) {
        use std::os::fd::AsRawFd;
        let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCSWINSZ reads a winsize we own.
        assert_eq!(unsafe { libc::ioctl(self.held.as_raw_fd(), libc::TIOCSWINSZ as _, &size) }, 0);
    }

    /// Whatever is there to read now.
    fn drain(&mut self, seen: &mut Vec<u8>) {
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
    fn until(&mut self, seen: &mut Vec<u8>, want: &str) {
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
    fn cooked(&self) -> bool {
        use std::os::fd::AsRawFd;
        // SAFETY: tcgetattr writes a termios we own.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(self.held.as_raw_fd(), &mut t) }, 0);
        t.c_lflag & libc::ICANON != 0 && t.c_lflag & libc::ECHO != 0
    }
}

fn attach_in(w: &World, pty: &Pty, terminal: &str) -> Child {
    w.mac
        .cmd()
        .args(["-m", "box", "attach", terminal])
        .stdin(pty.tty())
        .stdout(pty.tty())
        .stderr(pty.tty())
        .spawn()
        .unwrap()
}

fn connect_pid(w: &World) -> i32 {
    eventually("the connect command", || std::fs::read_to_string(w.dir.join("connect.pid")).ok()?.trim().parse().ok())
}

fn gone(pid: i32) -> bool {
    // SAFETY: signal 0 only checks.
    unsafe { libc::kill(pid, 0) != 0 }
}

#[test]
fn attach_types_resizes_and_ends_cleanly_on_the_machine() {
    let w = World::new();
    w.boxed.json(&["run", "--bg", "sh"]);
    let mut pty = Pty::new(80, 24);
    let mut child = attach_in(&w, &pty, "t1");
    let mut seen = Vec::new();
    pty.master.write_all(b"echo typed-$((40+2))\r").unwrap();
    pty.until(&mut seen, "typed-42");
    // A new window size reaches the terminal there.
    pty.resize(100, 30);
    std::thread::sleep(Duration::from_millis(300));
    pty.master.write_all(b"stty size\r").unwrap();
    pty.until(&mut seen, "30 100");
    // Detach: the connect command is reaped, the terminal keeps running there.
    let pid = connect_pid(&w);
    pty.master.write_all(b"\x1c").unwrap();
    pty.until(&mut seen, "[detached from box/t1]");
    assert!(child.wait().unwrap().success());
    eventually("the connect command gone", || gone(pid).then_some(()));
    assert!(pty.cooked());
    assert_eq!(w.boxed.json(&["get", "t1"])["state"], "live");

    // The connect command killed under it: the terminal comes back, then why.
    std::fs::remove_file(w.dir.join("connect.pid")).unwrap();
    let mut seen = Vec::new();
    let mut child = attach_in(&w, &pty, "t1");
    pty.master.write_all(b"echo again-$((1+1))\r").unwrap();
    pty.until(&mut seen, "again-2");
    // SAFETY: the test's own child's child.
    unsafe { libc::kill(connect_pid(&w), libc::SIGKILL) };
    pty.until(&mut seen, "connection lost");
    let _ = child.wait().unwrap();
    let text = String::from_utf8_lossy(&seen);
    assert!(text.contains("it keeps box/t1 running there") && !text.contains("restarted"), "{text}");
    assert!(pty.cooked(), "the terminal is restored");
}

/// Bare `nhc -m box` at a terminal: "new" starts box's own shell there and
/// attaches to it; picking a terminal attaches to that one. Nothing else is
/// started there.
#[test]
fn bare_m_starts_a_shell_there_or_attaches_to_the_one_picked() {
    let w = World::new();
    let mut pty = Pty::new(100, 30);
    let bare = |pty: &Pty| {
        w.mac.cmd().args(["-m", "box"]).stdin(pty.tty()).stdout(pty.tty()).stderr(pty.tty()).spawn().unwrap()
    };
    // "new" is on top.
    let mut child = bare(&pty);
    let mut seen = Vec::new();
    pty.until(&mut seen, "new");
    pty.master.write_all(b"\r").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    pty.master.write_all(b"echo bare-$((40+2))\r").unwrap();
    pty.until(&mut seen, "bare-42");
    pty.master.write_all(b"\x1c").unwrap();
    pty.until(&mut seen, "[detached from box/t1]");
    assert!(child.wait().unwrap().success(), "{}", String::from_utf8_lossy(&seen));
    assert_eq!(addresses(&w.boxed.json(&["ls"])), ["t1"]);

    // The one below "new": the shell started above.
    let mut child = bare(&pty);
    let mut seen = Vec::new();
    pty.until(&mut seen, "new");
    pty.master.write_all(b"\x1b[B").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    pty.master.write_all(b"\r").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    pty.master.write_all(b"echo picked-$((1+1))\r").unwrap();
    pty.until(&mut seen, "picked-2");
    pty.master.write_all(b"\x1c").unwrap();
    pty.until(&mut seen, "[detached from box/t1]");
    assert!(child.wait().unwrap().success(), "{}", String::from_utf8_lossy(&seen));
    assert_eq!(addresses(&w.boxed.json(&["ls"])), ["t1"], "nothing else started there");
    assert!(pty.cooked());
}

/// A command keeps the device in the background for every reply, not just
/// the first: a Space the device owns there goes back once it has been away
/// long enough, counted from when it left, however many commands it ran
/// there since.
#[test]
fn commands_never_bring_the_device_back_to_the_front() {
    let w = World::with_box("test_away_ms = 3000\n");
    w.mac.json(&["-m", "box", "space", "new", "--name", "s"]);
    let left = Instant::now();
    let owned = || !w.boxed.json(&["space", "ls"])["owners"].as_object().unwrap().is_empty();
    assert!(owned(), "the device that made it has it");
    // Halfway: commands of several calls each (space ls: layout, status, machines).
    std::thread::sleep(Duration::from_millis(1500));
    for _ in 0..3 {
        w.mac.json(&["-m", "box", "space", "ls"]);
        w.mac.json(&["-m", "box", "ls"]);
    }
    assert!(owned(), "not away long enough yet");
    // Back to box's user at 3 s from leaving; had a command counted as coming
    // back, not before 3 s after the last one.
    let last = Instant::now();
    loop {
        if !owned() {
            break;
        }
        assert!(Instant::now() < last + Duration::from_millis(2500), "still owned {:?} after leaving", left.elapsed());
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(left.elapsed() < Duration::from_millis(4300), "went back {:?} after leaving", left.elapsed());
}
