// Nearshell: agent notifications kept by the core, read, marked read and
// muted over its socket, and watch-only connections. Runs as the hub's build
// on macOS (managed-test) and as a machine's on Linux (nearshell-test).
#![cfg(all(unix, feature = "nearshell-test"))]

#[allow(dead_code)] // Each build uses part of it.
#[path = "common/guardian.rs"]
mod guardian;
#[cfg(feature = "managed")]
#[path = "common/managed.rs"]
mod scratch;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// An isolated core that samples foregrounds every 50 ms.
#[cfg(feature = "managed")]
struct Core(scratch::Scratch);
#[cfg(feature = "managed")]
impl Core {
    fn new() -> Core {
        let s = scratch::Scratch::new();
        s.config(&format!("socket = '{}'", s.socket().display()));
        let core = Core(s);
        core.json(&["server", "start"]);
        core
    }
    fn root(&self) -> &Path {
        &self.0.0
    }
    fn socket(&self) -> PathBuf {
        self.0.socket()
    }
    fn json(&self, args: &[&str]) -> Value {
        scratch::value(self.0.cmd().env("HC_FOREGROUND_MS", "50").arg("--json").args(args).output().unwrap())
    }
}

/// An isolated remote core: a private root, a cleared environment.
#[cfg(not(feature = "managed"))]
struct Core(PathBuf, guardian::Guardian);
#[cfg(not(feature = "managed"))]
impl Core {
    fn new() -> Core {
        let root = PathBuf::from(format!("/var/tmp/nr-{}", &herdr_core::platform::random_hex()[..12]));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let env = json!({"PATH": "/usr/bin:/bin", "HOME": root.join("home"), "NEARSHELL_HC_TEST_ROOT": root});
        let guardian = guardian::Guardian::with_command(&root, &[env!("CARGO_BIN_EXE_nhc"), "server", "stop"], env);
        let core = Core(root, guardian);
        core.json(&["server", "start"]);
        core
    }
    fn root(&self) -> &Path {
        &self.0
    }
    fn socket(&self) -> PathBuf {
        self.0.join("run/c.sock")
    }
    fn json(&self, args: &[&str]) -> Value {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_nhc"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("NEARSHELL_HC_TEST_ROOT", &self.0)
            .env("NEARSHELL_TEST_SESSION_ID", &self.1.nonce)
            .env("HOME", self.0.join("home"))
            .env("XDG_RUNTIME_DIR", self.0.join("xdg/run"))
            .env("HC_FOREGROUND_MS", "50")
            .stdin(std::process::Stdio::null())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}
#[cfg(not(feature = "managed"))]
impl Drop for Core {
    fn drop(&mut self) {
        let clean = self.1.finish();
        if clean {
            let _ = std::fs::remove_dir_all(&self.0);
        }
        assert!(clean || std::thread::panicking(), "test_guardian_cleanup_unconfirmed");
    }
}

impl Core {
    fn run(&self, args: &[&str]) -> String {
        self.json(&[&["run", "--bg"], args].concat())["address"].as_str().unwrap().into()
    }
    /// `<root>/bin/<name>`, a link to `to`: a process the OS names `name`.
    fn named(&self, name: &str, to: &str) -> String {
        let bin = self.root().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join(name);
        std::os::unix::fs::symlink(to, &path).unwrap();
        path.to_str().unwrap().into()
    }
    fn wait_for(&self, name: &str) -> String {
        format!("while [ ! -e {} ]; do sleep 0.02; done", self.file(name).display())
    }
    fn touch(&self, name: &str) {
        std::fs::write(self.file(name), "").unwrap();
    }
    fn file(&self, name: &str) -> PathBuf {
        self.root().join(format!("go-{name}"))
    }
    /// A plain connection, declared for `device` (watching only, if `watch`).
    fn plain(&self, declare: Option<(&str, bool)>) -> Plain {
        let stream = UnixStream::connect(self.socket()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let mut plain = Plain(BufReader::new(stream), 0);
        if let Some((device, watch)) = declare {
            let reply = plain.call("connection.declare", json!({"device": device, "role": "admin", "watch": watch}));
            assert!(reply["result"].is_object(), "{reply}");
        }
        plain
    }
    /// A claude (a shell under that name) that reports working, then idle
    /// once `go-idle` exists.
    fn agent_turn(&self) -> String {
        let claude = self.named("claude", "/bin/sh");
        let script = format!(
            "printf '\\033]7501;state=working\\033\\\\'; {}; printf '\\033]7501;state=idle\\033\\\\'; sleep 100",
            self.wait_for("idle")
        );
        let t = self.run(&[&claude, "-c", &script]);
        wait_until("the agent named", || self.json(&["get", &t])["foreground"]["agent"] == "claude");
        t
    }
}

struct Plain(BufReader<UnixStream>, u64);
impl Plain {
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.1 += 1;
        let line = json!({"jsonrpc": "2.0", "id": self.1, "method": method, "params": params});
        writeln!(self.0.get_mut(), "{line}").unwrap();
        loop {
            let mut reply = String::new();
            assert!(self.0.read_line(&mut reply).unwrap() > 0, "the connection ended");
            let reply: Value = serde_json::from_str(&reply).unwrap();
            if reply["id"] == self.1 {
                return reply;
            }
        }
    }
    fn result(&mut self, method: &str, params: Value) -> Value {
        let reply = self.call(method, params);
        assert!(reply["error"].is_null(), "{method}: {reply}");
        reply["result"].clone()
    }
    /// True once the core has closed it.
    fn ended(&mut self) -> bool {
        let mut rest = Vec::new();
        self.0.read_to_end(&mut rest).is_ok()
    }
}

/// Devices are keys' fingerprints.
const PHONE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const TABLET: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reads every page from the start.
fn read_all(c: &mut Plain) -> Value {
    let mut page = c.result("notify.read", json!({}));
    let mut records = page["records"].as_array().unwrap().clone();
    while page["more"] == true {
        page = c.result("notify.read", json!({"after": {"epoch": page["epoch"], "revision": page["revision"]}}));
        records.extend(page["records"].as_array().unwrap().iter().cloned());
    }
    page["records"] = Value::Array(records);
    page
}

#[test]
fn hello_says_the_core_keeps_notifications() {
    let core = Core::new();
    let hello = core.plain(None).result("hello", json!({}));
    assert!(hello["features"].as_array().unwrap().contains(&json!("notify")), "{hello}");
}

#[test]
fn a_turn_ended_is_recorded_read_and_kept_across_a_restart() {
    let core = Core::new();
    let mut c = core.plain(None);
    let t = core.agent_turn();
    wait_until("the activity working", || {
        let page = read_all(&mut c);
        page["activities"].as_array().unwrap().iter().any(|a| a["terminal"] == t && a["status"] == "working")
    });
    let before = c.result("notify.read", json!({}));
    core.touch("idle");
    wait_until("the turn recorded and ready", || {
        let page = read_all(&mut c);
        page["records"].as_array().unwrap().iter().any(|r| r["kind"] == "turnEnded" && r["alert_ready"] == true)
    });
    // Only what changed after a cursor, and nothing more once read.
    let changed = c.result("notify.read", json!({"after": {"epoch": before["epoch"], "revision": before["revision"]}}));
    assert_eq!(changed["reset"], false, "{changed}");
    let record = changed["records"].as_array().unwrap().iter().find(|r| r["kind"] == "turnEnded").unwrap().clone();
    assert_eq!(record["activity"]["agent"], "claude");
    assert_eq!(record["activity"]["status"], "idle");
    assert_eq!(record["read"], false);
    let caught_up = json!({"after": {"epoch": changed["epoch"], "revision": changed["revision"]}});
    assert_eq!(c.result("notify.read", caught_up.clone())["records"], json!([]));
    // Read twice: the second changes nothing.
    let id = record["id"].clone();
    let applied = c.result("notify.apply", json!({"reads": [id]}));
    assert_eq!(applied["reads_accepted"], true);
    let read = c.result("notify.read", caught_up);
    assert_eq!(read["records"][0]["read"], true, "{read}");
    c.result("notify.apply", json!({"reads": [id]}));
    let again = c.result("notify.read", json!({"after": {"epoch": read["epoch"], "revision": read["revision"]}}));
    assert_eq!(again["records"], json!([]), "{again}");
    // A clean stop keeps the epoch, the records and what was read.
    let epoch = read["epoch"].clone();
    drop(c);
    core.json(&["server", "stop"]);
    core.json(&["server", "start"]);
    let mut c = core.plain(None);
    let after = read_all(&mut c);
    assert_eq!(after["epoch"], epoch);
    let kept = after["records"].as_array().unwrap().iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(kept["read"], true);
}

#[test]
fn a_mute_applies_only_against_the_policy_it_was_chosen_from() {
    let core = Core::new();
    let mut c = core.plain(None);
    let t = core.agent_turn();
    wait_until("the activity", || {
        let page = read_all(&mut c);
        page["activities"].as_array().unwrap().iter().any(|a| a["terminal"] == t)
    });
    let page = read_all(&mut c);
    let target = page["activities"][0]["target"].clone();
    let policy = page["policy"].clone();
    let expect = json!({"epoch": policy["epoch"], "revision": policy["revision"]});
    let muted = c.result("notify.apply", json!({"mute": [{"scope": target, "muted": true}], "expect_policy": expect}));
    assert_eq!(muted["policy_accepted"], true, "{muted}");
    assert_eq!(muted["policy"]["scopes"][0]["muted"], true);
    let stale = c.result("notify.apply", json!({"mute": [{"scope": target, "muted": false}], "expect_policy": expect}));
    assert_eq!((stale["policy_accepted"].clone(), stale["rejection"].clone()), (json!(false), json!("conflict")));
    // A reader that has the policy is not sent it again.
    let known = json!({"epoch": muted["policy"]["epoch"], "revision": muted["policy"]["revision"]});
    assert!(c.result("notify.read", json!({"policy": known}))["policy"].is_null());
    let bad =
        c.call("notify.apply", json!({"mute": [{"scope": "not base64", "muted": true}], "expect_policy": expect}));
    assert_eq!(bad["error"]["data"]["kind"], "invalid_params", "{bad}");
}

#[test]
fn a_subscriber_hears_the_latest_revision() {
    let core = Core::new();
    let stream = UnixStream::connect(core.socket()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut c = BufReader::new(stream);
    writeln!(c.get_mut(), "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"framed": true}}))
        .unwrap();
    let mut reply = String::new();
    c.read_line(&mut reply).unwrap();
    let call = |c: &mut BufReader<UnixStream>, method: &str| {
        let line = json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": {}});
        c.get_mut()
            .write_all(&herdr_core::wire::encode(0, herdr_core::wire::DATA, line.to_string().as_bytes()))
            .unwrap();
    };
    call(&mut c, "notify.subscribe");
    let mut frame = || {
        let mut header = [0; herdr_core::wire::HEADER];
        c.read_exact(&mut header).unwrap();
        let (channel, kind, len) = herdr_core::wire::decode_header(&header).unwrap();
        let mut payload = vec![0; len];
        c.read_exact(&mut payload).unwrap();
        if kind == herdr_core::wire::DATA && channel != 0 {
            c.get_mut()
                .write_all(&herdr_core::wire::encode(channel, herdr_core::wire::CREDIT, &(len as u32).to_le_bytes()))
                .unwrap();
        }
        (channel, kind, payload)
    };
    let (_, _, payload) = frame();
    let subscribed: Value = serde_json::from_slice(&payload).unwrap();
    let channel = subscribed["result"]["channel"].as_u64().unwrap() as u32;
    let first = subscribed["result"]["revision"].as_u64().unwrap();
    let t = core.agent_turn();
    core.touch("idle");
    let _ = t;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(Instant::now() < deadline, "no notify with a new revision");
        let (ch, kind, payload) = frame();
        if ch != channel || kind != herdr_core::wire::DATA {
            continue;
        }
        for line in payload.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            let event: Value = serde_json::from_slice(line).unwrap();
            assert_eq!(event["method"], "notify", "{event}");
            assert_eq!(event["params"]["epoch"], subscribed["result"]["epoch"]);
            if event["params"]["revision"].as_u64().unwrap() > first {
                return;
            }
        }
    }
}

#[test]
fn a_watch_connection_reaches_notifications_only() {
    let core = Core::new();
    let mut watch = core.plain(Some((PHONE, true)));
    let hello = watch.result("hello", json!({}));
    let allowed = ["hello", "notify.read", "notify.apply", "notify.subscribe"];
    let methods: Vec<String> = serde_json::from_value(hello["methods"].clone()).unwrap();
    assert!(methods.len() > 30, "{hello}");
    for method in methods.iter().filter(|m| !allowed.contains(&m.as_str())) {
        let reply = watch.call(method, json!({}));
        assert_eq!(reply["error"]["data"]["kind"], "watch_only", "{method}: {reply}");
    }
    assert!(watch.call("notify.read", json!({}))["result"].is_object());
    // subscribe needs framing; on a plain connection that is its own refusal.
    assert_eq!(watch.call("notify.subscribe", json!({}))["error"]["data"]["kind"], "needs_framed");
}

#[test]
fn a_devices_new_watch_ends_its_previous_one() {
    let core = Core::new();
    let mut first = core.plain(Some((PHONE, true)));
    first.result("notify.read", json!({}));
    let mut other = core.plain(Some((TABLET, true)));
    let mut second = core.plain(Some((PHONE, true)));
    assert!(first.ended(), "the device's older watch ends");
    second.result("notify.read", json!({}));
    other.result("notify.read", json!({}));
    // A declared connection that only watches takes no seat: a full one still may.
    let mut full = core.plain(Some((PHONE, false)));
    full.result("terminal.list", json!({}));
    second.result("notify.read", json!({}));
}
