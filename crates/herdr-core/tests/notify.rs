// Nearshell: agent notifications kept by the core, read, marked read and
// muted over its socket, and watch-only connections. Runs as the hub's build
// on macOS (managed-test) and as a machine's on Linux (nearshell-test).
#![cfg(feature = "nearshell-test")]

#[allow(dead_code)] // Each build uses part of it.
#[path = "common/guardian.rs"]
mod guardian;
#[path = "common/os.rs"]
mod os;
#[cfg(feature = "managed")]
#[path = "common/managed.rs"]
mod scratch;

use herdr_core::platform::Stream;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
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
        let root = os::scratch("nr");
        std::fs::create_dir_all(root.join("home")).unwrap();
        let env = os::env_json(json!({"HOME": root.join("home"), "NEARSHELL_HC_TEST_ROOT": root}));
        let guardian = guardian::Guardian::with_command(&root, &[env!("CARGO_BIN_EXE_nhc"), "server", "stop"], env);
        let core = Core(root, guardian);
        core.json(&["server", "start"]);
        core
    }
    fn root(&self) -> &Path {
        &self.0
    }
    fn socket(&self) -> PathBuf {
        herdr_core::paths::test_socket(&self.0).unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        let out = os::clear_env(&mut std::process::Command::new(env!("CARGO_BIN_EXE_nhc")))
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
        os::named(&self.root().join("bin"), name, to)
    }
    fn wait_for(&self, name: &str) -> String {
        format!("while [ ! -e {} ]; do sleep 0.02; done", os::sh_path(&self.file(name)))
    }
    fn touch(&self, name: &str) {
        std::fs::write(self.file(name), "").unwrap();
    }
    fn file(&self, name: &str) -> PathBuf {
        self.root().join(format!("go-{name}"))
    }
    /// A plain connection, declared for `device` (watching only, if `watch`).
    fn plain(&self, declare: Option<(&str, bool)>) -> Plain {
        let stream = herdr_core::platform::connect(&self.socket()).unwrap();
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

struct Plain(BufReader<Stream>, u64);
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
fn an_agent_past_the_ninth_terminal_is_an_activity() {
    let core = Core::new();
    let mut c = core.plain(None);
    read_all(&mut c);
    // Past t9 addresses take letters: the twentieth terminal is t1b.
    for _ in 0..19 {
        core.run(&[if cfg!(windows) { "sh" } else { "/bin/sh" }, "-c", "exit 0"]);
    }
    let claude = core.named("claude", "/bin/sh");
    let t = core.run(&[&claude, "-c", "read x"]);
    assert_eq!(t, "t1b");
    wait_until("the agent named", || core.json(&["get", &t])["foreground"]["agent"] == "claude");
    wait_until("its activity", || {
        read_all(&mut c)["activities"].as_array().unwrap().iter().any(|a| a["terminal"] == t && a["agent"] == "claude")
    });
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

/// A question asked before the agent's session reports anything (a blocked
/// record, no root) is a request for input, withdrawn once that record goes.
#[test]
fn a_blocked_record_with_no_root_asks_for_input_until_it_is_cleared() {
    let core = Core::new();
    let mut c = core.plain(None);
    let claude = core.named("claude", "/bin/sh");
    let script = format!(
        "{}; printf '\\033]7501;state=blocked:id=startup/trust:kind=permission\\033\\\\'; {}; \
         printf '\\033]7501;state=clear:id=startup/trust\\033\\\\'; sleep 100",
        core.wait_for("ask"),
        core.wait_for("answer")
    );
    let t = core.run(&[&claude, "-c", &script]);
    let status = |c: &mut Plain| {
        let page = read_all(c);
        let activity = page["activities"].as_array().unwrap().iter().find(|a| a["terminal"] == t).cloned();
        activity.map(|a| a["status"].clone())
    };
    let requests = |c: &mut Plain| {
        let page = read_all(c);
        let all = page["records"].as_array().unwrap().iter().filter(|r| r["kind"] == "needsInput");
        all.map(|r| (r["state"].clone(), r["alert_ready"].clone())).collect::<Vec<_>>()
    };
    wait_until("the agent seen, saying nothing", || status(&mut c) == Some(json!("unknown")));
    assert!(requests(&mut c).is_empty());
    core.touch("ask");
    wait_until("the request, ready to alert", || requests(&mut c) == [(json!("pending"), json!(true))]);
    assert_eq!(status(&mut c), Some(json!("blocked")));
    core.touch("answer");
    wait_until("the request withdrawn", || requests(&mut c).iter().map(|r| &r.0).eq([&json!("ended")]));
    assert_eq!(status(&mut c), Some(json!("unknown")));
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
    let stream = herdr_core::platform::connect(&core.socket()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut c = BufReader::new(stream);
    writeln!(c.get_mut(), "{}", json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"framed": true}}))
        .unwrap();
    let mut reply = String::new();
    c.read_line(&mut reply).unwrap();
    let call = |c: &mut BufReader<Stream>, method: &str| {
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
fn a_watch_connection_reaches_notifications_and_the_list_only() {
    let core = Core::new();
    let mut watch = core.plain(Some((PHONE, true)));
    let hello = watch.result("hello", json!({}));
    let allowed = ["hello", "notify.read", "notify.apply", "notify.subscribe", "layout.get"];
    let methods: Vec<String> = serde_json::from_value(hello["methods"].clone()).unwrap();
    assert!(methods.len() > 30, "{hello}");
    for method in methods.iter().filter(|m| !allowed.contains(&m.as_str())) {
        let reply = watch.call(method, json!({}));
        assert_eq!(reply["error"]["data"]["kind"], "watch_only", "{method}: {reply}");
    }
    assert!(watch.call("notify.read", json!({}))["result"].is_object());
    // subscribe needs framing; on a plain connection that is its own refusal.
    assert_eq!(watch.call("notify.subscribe", json!({}))["error"]["data"]["kind"], "needs_framed");
    // The list is read as every client of this core reads it, or not at all.
    assert_eq!(watch.call("layout.get", json!({}))["error"]["data"]["kind"], "client_outdated");
    assert!(watch.call("layout.get", json!({"items": true}))["result"]["items"].is_array());
}

#[test]
fn a_watch_hears_that_the_list_changed_and_reads_names_folders_and_projects() {
    let core = Core::new();
    let mut watch = Framed::open(&core, Some((PHONE, true)));
    let subscribed = watch.call("notify.subscribe", json!({}))["result"].clone();
    let (channel, list) = (subscribed["channel"].as_u64().unwrap() as u32, subscribed["list"].as_u64().unwrap());
    let read =
        |watch: &mut Framed| watch.call("layout.get", json!({"items": true, "terminals": true}))["result"].clone();
    let first = read(&mut watch);
    assert_eq!((&first["terminals"], first["list"].as_u64()), (&json!([]), Some(list)), "{first}");

    // A terminal started in a repository of its own making.
    let repo = core.root().join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let run = json!({"argv": ["sh", "-c", "sleep 100"], "cwd": repo});
    let t = core.plain(None).result("terminal.run", run)["address"].as_str().unwrap().to_string();
    let mut latest = list;
    let mut told = |watch: &mut Framed, wait: u64| {
        let lines = watch.notifies(channel, Instant::now() + Duration::from_millis(wait));
        latest = lines.iter().filter_map(|(_, n)| n["list"].as_u64()).fold(latest, u64::max);
        latest
    };
    assert!(told(&mut watch, 3000) > list, "the list changed");
    let listed =
        |watch: &mut Framed| read(watch)["terminals"].as_array().unwrap().iter().find(|e| e["address"] == t).cloned();
    wait_until("its project in the list", || listed(&mut watch).is_some_and(|e| e["project"]["branch"] == "main"));
    let entry = listed(&mut watch).unwrap();
    let keys: Vec<&str> =
        entry.as_object().unwrap().keys().map(String::as_str).filter(|k| *k != "foreground").collect();
    assert_eq!(keys, ["address", "created_ms", "cwd", "project", "state"], "{entry}");
    assert!(entry["foreground"].as_object().is_none_or(|front| front.keys().eq(["cwd"])), "{entry}");
    let folder = |path: &Value| std::fs::canonicalize(path.as_str().unwrap()).unwrap();
    assert_eq!(folder(&entry["project"]["root"]), std::fs::canonicalize(&repo).unwrap(), "{entry}");
    assert_eq!(folder(&entry["cwd"]), std::fs::canonicalize(&repo).unwrap(), "{entry}");
    // Once nothing moves, the count it was told is the count of what it reads.
    wait_until("the count told to be the count read", || {
        let told = told(&mut watch, 300);
        read(&mut watch)["list"].as_u64() == Some(told)
    });
    // The terminal saw none of it, and its device is no nearer: it took no seat.
    assert_eq!(core.json(&["get", &t])["state"], "live");
    assert_eq!(read(&mut watch)["owners"], json!({}));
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

/// A framed connection: a thread reads its frames (granting credit for
/// stream data) and hands them over with when they came.
struct Framed {
    write: Stream,
    frames: std::sync::mpsc::Receiver<(Instant, u32, u8, Vec<u8>)>,
    id: u64,
}
impl Framed {
    fn open(core: &Core, declare: Option<(&str, bool)>) -> Framed {
        let mut plain = core.plain(declare);
        plain.result("hello", json!({"framed": true}));
        let stream = plain.0.into_inner();
        stream.set_read_timeout(None).unwrap();
        let write = stream.try_clone().unwrap();
        let (tx, frames) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut read = stream;
            let mut credit = read.try_clone().unwrap();
            loop {
                let mut header = [0; herdr_core::wire::HEADER];
                if read.read_exact(&mut header).is_err() {
                    return;
                }
                let (channel, kind, len) = herdr_core::wire::decode_header(&header).unwrap();
                let mut payload = vec![0; len];
                if read.read_exact(&mut payload).is_err() {
                    return;
                }
                if kind == herdr_core::wire::DATA && channel != 0 {
                    let grant = (len as u32).to_le_bytes();
                    let _ = credit.write_all(&herdr_core::wire::encode(channel, herdr_core::wire::CREDIT, &grant));
                }
                if tx.send((Instant::now(), channel, kind, payload)).is_err() {
                    return;
                }
            }
        });
        Framed { write, frames, id: 100 }
    }
    fn send(&mut self, channel: u32, kind: u8, payload: &[u8]) {
        self.write.write_all(&herdr_core::wire::encode(channel, kind, payload)).unwrap();
    }
    /// A call's reply; `notify` lines that come meanwhile are dropped.
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let line = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        self.send(0, herdr_core::wire::DATA, line.to_string().as_bytes());
        loop {
            let (_, channel, kind, payload) = self.frames.recv_timeout(Duration::from_secs(20)).expect("a reply");
            if channel == 0 && kind == herdr_core::wire::DATA {
                let reply: Value = serde_json::from_slice(&payload).unwrap();
                if reply["id"] == self.id {
                    return reply;
                }
            }
        }
    }
    /// `notify` events on `channel` until `until`, with when each came.
    fn notifies(&mut self, channel: u32, until: Instant) -> Vec<(Instant, Value)> {
        let mut events = Vec::new();
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            let Ok((at, ch, kind, payload)) = self.frames.recv_timeout(left) else { break };
            if ch != channel || kind != herdr_core::wire::DATA {
                continue;
            }
            for line in payload.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
                let event: Value = serde_json::from_slice(line).unwrap();
                assert_eq!(event["method"], "notify", "{event}");
                events.push((at, event["params"].clone()));
            }
        }
        events
    }
}

#[test]
fn a_framed_watch_reaches_notifications_only_and_its_channels_do_nothing() {
    let core = Core::new();
    let t = core.run(&["sh", "-c", "sleep 100"]);
    let mut watch = Framed::open(&core, Some((PHONE, true)));
    for (method, params) in [
        ("terminal.attach", json!({"terminal": t})),
        ("$/orphaned", json!({})),
        ("events.subscribe", json!({})),
        ("terminal.send", json!({"terminal": t, "text": "x"})),
        ("file.list", json!({"path": "/"})),
        ("file.resolve", json!({"candidates": ["/"]})),
        ("file.stream", json!({"path": "/etc/hosts"})),
        ("git.status", json!({"path": "/"})),
        ("connection.declare", json!({"device": PHONE, "role": "admin"})),
    ] {
        let reply = watch.call(method, params);
        assert_eq!(reply["error"]["data"]["kind"], "watch_only", "{method}: {reply}");
    }
    // Frames on channels it was never given, of every kind: nothing happens.
    for channel in [1, 2, 7, 1000] {
        for kind in [
            herdr_core::wire::DATA,
            herdr_core::wire::AUTOMATIC_INPUT,
            herdr_core::wire::RESIZE,
            herdr_core::wire::FOCUS,
            herdr_core::wire::FACTS,
            herdr_core::wire::CREDIT,
            herdr_core::wire::CLOSE,
        ] {
            watch.send(channel, kind, &[1, 0, 1, 0]);
        }
    }
    // A device that is not watching only may look at files, whoever has the terminals.
    let listed = Framed::open(&core, Some((PHONE, false))).call("file.list", json!({"path": "/"}));
    // On Windows it is the root of a drive.
    assert!(
        listed["result"]["path"].as_str().is_some_and(|p| p == "/" || (cfg!(windows) && p.ends_with(":\\"))),
        "{listed}"
    );
    let subscribed = watch.call("notify.subscribe", json!({}));
    assert!(subscribed["result"]["channel"].is_u64(), "{subscribed}");
    let again = watch.call("notify.subscribe", json!({}));
    assert_eq!(again["error"]["data"]["kind"], "capacity", "one subscription a connection: {again}");
    assert!(watch.call("notify.read", json!({}))["result"].is_object());
    // The terminal saw none of it.
    let terminal = core.json(&["get", &t]);
    assert_eq!(terminal["state"], "live", "{terminal}");
}

#[test]
fn a_spinning_title_is_not_told_and_a_changing_one_at_most_once_a_second() {
    let core = Core::new();
    let mut c = core.plain(None);
    let mut sub = Framed::open(&core, Some((PHONE, true)));
    let channel = sub.call("notify.subscribe", json!({}))["result"]["channel"].as_u64().unwrap() as u32;
    let claude = core.named("claude", "/bin/sh");
    let script = format!(
        "printf '\\033]7501;state=working\\033\\\\\\033]0;Fixing build\\007'; {spin}; i=0; \
         while [ $i -lt 30 ]; do for c in ⠋ ⠙ ⠹ ⠸ ⠼; do printf '\\033]0;%s Fixing build\\007' $c; sleep 0.02; done; \
         i=$((i+1)); done; : > {spun}; {steps}; i=0; \
         while [ $i -lt 60 ]; do printf '\\033]0;step %s\\007' $i; i=$((i+1)); sleep 0.05; done; : > {stepped}; sleep 100",
        spin = core.wait_for("spin"),
        spun = os::sh_path(&core.file("spun")),
        steps = core.wait_for("steps"),
        stepped = os::sh_path(&core.file("stepped")),
    );
    let t = core.run(&[&claude, "-c", &script]);
    let activity = |c: &mut Plain| {
        let page = read_all(c);
        page["activities"].as_array().unwrap().iter().find(|a| a["terminal"] == t).cloned()
    };
    wait_until("the activity working", || activity(&mut c).is_some_and(|a| a["status"] == "working"));
    // Whatever was due for the start is out.
    sub.notifies(channel, Instant::now() + Duration::from_millis(1500));
    let before = activity(&mut c);
    core.touch("spin");
    let start = Instant::now();
    if cfg!(windows) {
        // ConPTY passes a title on only when it next draws: the first one
        // arrives with the spinner, and is told once.
        wait_until("the title", || activity(&mut c).is_some_and(|a| a["title"] == "Fixing build"));
        sub.notifies(channel, Instant::now() + Duration::from_millis(1500));
    }
    wait_until("the spinner done", || core.file("spun").exists());
    let spun = sub.notifies(channel, Instant::now() + Duration::from_millis(300));
    assert!(start.elapsed() > Duration::from_secs(2), "the spinner ran");
    assert_eq!(spun.len(), 0, "a spinner frame is no change: {spun:?} ({before:?} then {:?})", activity(&mut c));
    assert_eq!(activity(&mut c).unwrap()["title"], "Fixing build");
    core.touch("steps");
    let start = Instant::now();
    wait_until("the steps done", || core.file("stepped").exists());
    let ran = start.elapsed();
    let told = sub.notifies(channel, Instant::now() + Duration::from_millis(1200));
    let bound = ran.as_secs() as usize + 3;
    assert!(told.len() >= 2 && told.len() <= bound, "{} notify for 60 titles in {ran:?}", told.len());
    for pair in told.windows(2) {
        let gap = pair[1].0 - pair[0].0;
        assert!(gap > Duration::from_millis(800), "activity alone at most once a second: {gap:?}");
    }
    assert_eq!(activity(&mut c).unwrap()["title"], "step 59", "the last one is told");
}

#[test]
fn a_connection_that_closed_its_subscription_may_subscribe_again_and_hears() {
    let core = Core::new();
    let mut sub = Framed::open(&core, Some((PHONE, true)));
    let first = sub.call("notify.subscribe", json!({}))["result"]["channel"].as_u64().unwrap() as u32;
    sub.send(first, herdr_core::wire::CLOSE, b"");
    let again = sub.call("notify.subscribe", json!({}));
    assert!(again["result"]["channel"].is_u64(), "a closed subscription no longer counts: {again}");
    let channel = again["result"]["channel"].as_u64().unwrap() as u32;
    assert_ne!(channel, first);
    let revision = again["result"]["revision"].as_u64().unwrap();
    core.agent_turn();
    core.touch("idle");
    let told = sub.notifies(channel, Instant::now() + Duration::from_secs(15));
    assert!(told.iter().any(|(_, n)| n["revision"].as_u64().unwrap() > revision), "it hears: {told:?}");
}
