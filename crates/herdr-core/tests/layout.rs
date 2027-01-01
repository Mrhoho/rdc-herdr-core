// Windows: the test build (its root's own pipe).
#![cfg(all(feature = "nearshell", any(unix, feature = "nearshell-test")))]

#[path = "common/declared.rs"]
mod declared;
#[cfg(not(feature = "managed"))]
#[path = "common/guardian.rs"]
#[allow(dead_code)] // Its stop modes are for other builds.
mod guardian;
#[cfg(feature = "managed-test")]
#[path = "common/guardian.rs"]
mod guardian;
#[cfg(not(feature = "managed"))]
#[path = "common/os.rs"]
mod os;
#[cfg(not(feature = "managed"))]
#[path = "common/remote.rs"]
mod remote;
#[cfg(feature = "managed-test")]
#[path = "common/managed.rs"]
mod scratch;
use declared::Framed;

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

/// A scratch core: the App-owned one on macOS, the remote build on Linux.
#[cfg(feature = "managed-test")]
struct Core(scratch::Scratch);

#[cfg(feature = "managed-test")]
impl Core {
    fn start() -> Core {
        Core::configured("")
    }
    fn configured(config: &str) -> Core {
        let s = scratch::Scratch::new();
        s.config(&format!("{config}socket = '{}'", s.socket().display()));
        s.start();
        Core(s)
    }
    fn socket(&self) -> PathBuf {
        self.0.socket()
    }
    fn cli(&self, args: &[&str]) -> Value {
        scratch::value(self.0.cmd().arg("--json").args(args).output().unwrap())
    }
    fn restart(&self) {
        scratch::value(self.0.cmd().args(["server", "restart"]).output().unwrap());
    }
    fn command(&self) -> std::process::Command {
        self.0.cmd()
    }
}

#[cfg(not(feature = "managed"))]
struct Core(remote::World);

#[cfg(not(feature = "managed"))]
impl Core {
    fn start() -> Core {
        Core::configured("")
    }
    fn configured(config: &str) -> Core {
        Core(remote::World::with_config(std::path::Path::new(remote::NHC), config))
    }
    fn socket(&self) -> PathBuf {
        self.0.socket()
    }
    fn cli(&self, args: &[&str]) -> Value {
        remote::value(self.0.cli(args))
    }
    fn restart(&self) {
        remote::value(self.0.cli(&["server", "restart"]));
        remote::eventually("the core back", || herdr_core::platform::connect(&self.socket()).ok());
    }
    fn command(&self) -> std::process::Command {
        self.0.command(&self.0.bin)
    }
}

/// One plain connection: calls answered in order, then events after a subscribe.
struct Conn(BufReader<herdr_core::platform::Stream>);

impl Conn {
    fn new(s: &Core) -> Conn {
        Conn(BufReader::new(herdr_core::platform::connect(&s.socket()).unwrap()))
    }
    fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.0.get_mut(), "{line}").unwrap();
        loop {
            let reply = self.next();
            if reply["id"] == id {
                return reply;
            }
        }
    }
    fn next(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn event(&mut self, want: impl Fn(&Value) -> bool) -> Value {
        loop {
            let m = self.next();
            if m["method"] == "event" && want(&m) {
                return m;
            }
        }
    }
}

const ITEM: &str = "00000000-0000-4000-8000-000000000002";
const PANE: &str = "00000000-0000-4000-8000-000000000003";

fn new_item(identity: &Value) -> Value {
    json!({"operation": {"newItem": {"item": ITEM, "name": "work", "pane": PANE, "identity": identity}}})
}

/// What `layout.get` takes.
fn list() -> Value {
    json!({"items": true})
}

#[test]
fn the_layout_places_terminals_retries_safely_and_survives_a_restart() {
    let s = Core::start();
    s.cli(&["run", "--bg", "sleep", "100"]);
    let mut c = Conn::new(&s);
    let empty = c.call(1, "layout.get", list())["result"].clone();
    assert_eq!((empty["version"].clone(), empty["items"].clone()), (json!(0), json!([])));
    let identity = empty["background"][0].clone();
    assert_eq!(identity["address"], "t1");
    let mut layout = Conn::new(&s);
    layout.call(1, "events.subscribe", json!({"layout": true}));
    let mut all = Conn::new(&s);
    let seq = all.call(1, "events.subscribe", json!({}))["result"]["seq"].as_u64().unwrap();

    // Lower-case ids are the same ids: they are stored as the app writes them.
    let mut edit = new_item(&identity);
    edit["operation"]["newItem"]["pane"] = PANE.to_lowercase().into();
    let placed = c.call(2, "layout.apply", json!({"edits": [edit]}))["result"].clone();
    assert_eq!(placed["version"], 1);
    assert_eq!(placed["items"][0]["root"], json!({"id": PANE, "terminal": identity, "children": [], "weights": []}));
    assert_eq!(placed["background"], json!([]));
    // (Before it, possibly one saying the background changed.)
    let event = layout.event(|m| m["params"]["type"] == "layout" && m["params"]["data"]["version"] != 0);
    assert_eq!(event["params"]["data"], json!({"version": 1}));

    // A lost reply's retry finds its creation done.
    let again = c.call(3, "layout.apply", json!({"edits": [new_item(&identity)]}))["result"].clone();
    assert_eq!(again["version"], 1);
    // Edits name the generation they change; a stale one changes nothing.
    let stale =
        json!({"operation": {"renameItem": {"item": ITEM, "name": "x"}}, "expected": [{"id": ITEM, "generation": 0}]});
    assert_eq!(c.call(4, "layout.apply", json!({"edits": [stale]}))["error"]["data"]["kind"], "conflict");
    let bad =
        json!({"operation": {"renameItem": {"item": "t1", "name": "x"}}, "expected": [{"id": "t1", "generation": 1}]});
    assert_eq!(c.call(5, "layout.apply", json!({"edits": [bad]}))["error"]["data"]["kind"], "invalid_params");

    // Subscribers that did not ask for the layout never hear of it, and its
    // changes take no place in their sequence.
    assert!(event["params"].get("seq").is_none());
    c.call(6, "doc.set", json!({"name": "marker", "value": 1, "version": 0}));
    // (Before it, possibly the terminal's own events, as its program starts.)
    for place in seq + 1.. {
        let next = all.event(|_| true)["params"].clone();
        assert_eq!(next["seq"], place, "{next}");
        assert_ne!(next["type"], "layout");
        if next["type"] == "doc" {
            break;
        }
    }

    s.restart();
    let after = Conn::new(&s).call(7, "layout.get", list())["result"].clone();
    assert_eq!((after["version"].clone(), after["items"].clone()), (json!(1), placed["items"].clone()));
}

#[test]
fn a_layout_shows_this_cores_terminals_only() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    // A run elsewhere is not this layout's: nothing starts.
    let edit = json!({"operation": {"newItem": {"item": ITEM, "name": "work", "pane": PANE}}});
    let elsewhere = c.call(1, "layout.create", json!({"edit": edit, "run": {"argv": ["sleep", "100"], "on": "box"}}));
    assert_eq!(elsewhere["error"]["data"]["kind"], "invalid_params", "{elsewhere}");
    assert!(live(&mut c).is_empty());
    let made = c.call(2, "layout.create", json!({"edit": edit, "run": {"argv": ["sleep", "100"]}}))["result"].clone();
    let here = made["items"][0]["root"].clone();
    let far = json!({"coreID": "0123456789abcdef0123456789abcdef", "address": "t1b", "createdMs": 7});
    // A layout file with another core's pane and close (none is ever written
    // so; the guard is on reading): both go when the core reads it.
    let file = state(&s).join("items.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    saved["items"][0]["root"] = json!({"id": BRANCH, "axis": "horizontal", "weights": [1, 1],
        "children": [here, {"id": SPLIT, "terminal": far, "children": [], "weights": []}]});
    saved["closing"] = json!([far]);
    std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
    s.restart();
    let mut c = Conn::new(&s);
    let read = c.call(3, "layout.get", list())["result"].clone();
    assert_eq!(read["items"][0]["root"]["id"], here["id"], "{read}");
    assert_eq!(read["items"][0]["root"]["terminal"], here["terminal"]);
}

#[test]
fn closing_checks_what_the_caller_saw_and_ends_terminals_no_pane_shows() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let mut layout = Conn::new(&s);
    layout.call(1, "events.subscribe", json!({"layout": true, "docs": ["none"]}));
    let sleep = json!({"argv": ["sleep", "100"]});
    let edit = json!({"operation": {"newItem": {"item": ITEM, "name": "work", "pane": PANE}}});
    let made = c.call(1, "layout.create", json!({"edit": edit, "run": sleep}))["result"].clone();
    let version = made["version"].clone();
    layout.event(|m| m["params"]["data"]["version"] == version);

    // A terminal started outside the layout: subscribers hear the layout
    // changed (its terminals no pane shows), at the same version.
    c.call(2, "terminal.run", json!({"argv": ["sleep", "100"]}));
    let heard = layout.event(|m| m["params"]["type"] == "layout");
    assert_eq!(heard["params"]["data"]["version"], version);
    let loose = c.call(3, "layout.get", list())["result"]["background"][0].clone();
    assert_eq!(loose["address"], "t2");

    // An item that changed since is not closed blind.
    let stale = c.call(4, "layout.close", json!({"items": [ITEM], "expected": [{"id": ITEM, "generation": 0}]}));
    assert_eq!(stale["error"]["data"]["kind"], "conflict", "{stale}");
    let closed = c.call(
        5,
        "layout.close",
        json!({"items": [ITEM], "expected": [{"id": ITEM, "generation": 1}], "terminals": [loose]}),
    )["result"]
        .clone();
    assert_eq!((closed["items"].clone(), closed["background"].clone()), (json!([]), json!([])));
    soon("both terminals ended", || live(&mut c).iter().all(|t| t["state"] != "live").then_some(()));
    // Done already: closing again changes nothing.
    let again = c.call(6, "layout.close", json!({"items": [ITEM], "terminals": [loose]}))["result"].clone();
    assert_eq!(again["version"], closed["version"]);
}

const SPLIT: &str = "00000000-0000-4000-8000-000000000004";
const BRANCH: &str = "00000000-0000-4000-8000-000000000005";
const ITEM2: &str = "00000000-0000-4000-8000-000000000006";
const PANE3: &str = "00000000-0000-4000-8000-000000000007";

fn live(c: &mut Conn) -> Vec<Value> {
    c.call(90, "terminal.list", json!({}))["result"]["terminals"].as_array().unwrap().clone()
}

#[test]
fn creating_and_closing_panes_starts_and_ends_their_terminals() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let sleep = json!({"argv": ["sleep", "100"]});
    let edit = json!({"operation": {"newItem": {"item": ITEM, "name": "work", "pane": PANE}}});
    let made = c.call(1, "layout.create", json!({"edit": edit, "run": sleep}))["result"].clone();
    assert_eq!(made["items"][0]["root"]["terminal"]["address"], "t1");
    assert_eq!(live(&mut c)[0]["labels"]["nearshell.pane"], PANE);
    // A retry finds its pane: nothing more starts.
    assert_eq!(c.call(2, "layout.create", json!({"edit": edit, "run": sleep}))["result"]["version"], made["version"]);
    assert_eq!(live(&mut c).len(), 1);

    let split = |generation: u64| {
        json!({"operation": {"split": {"item": ITEM, "pane": PANE, "newPane": SPLIT, "axis": "horizontal", "branch": BRANCH}},
            "expected": [{"id": ITEM, "generation": generation}]})
    };
    // A stale edit starts nothing.
    assert_eq!(
        c.call(3, "layout.create", json!({"edit": split(7), "run": sleep}))["error"]["data"]["kind"],
        "conflict"
    );
    assert_eq!(live(&mut c).len(), 1);
    let root =
        c.call(4, "layout.create", json!({"edit": split(1), "run": sleep}))["result"]["items"][0]["root"].clone();
    assert_eq!(root["children"][1]["terminal"]["address"], "t2");

    // A terminal already started for a pane (its reply lost) is the one placed.
    c.call(5, "terminal.run", json!({"argv": ["sleep", "100"], "labels": {"nearshell.pane": PANE3}}));
    let other = json!({"operation": {"newItem": {"item": ITEM2, "name": "more", "pane": PANE3}}, "insertAfter": ITEM});
    let placed = c.call(6, "layout.create", json!({"edit": other, "run": sleep}))["result"].clone();
    assert_eq!(placed["items"][1]["root"]["terminal"]["address"], "t3");
    assert_eq!(live(&mut c).len(), 3);

    // Closing a pane ends its terminal; ids already gone, or not of a pane, close nothing more.
    let closed =
        c.call(7, "layout.close", json!({"panes": [SPLIT, "00000000-0000-4000-8000-0000000000ff", BRANCH]}))["result"]
            .clone();
    assert_eq!(closed["items"][0]["root"]["id"], PANE);
    let gone = |c: &mut Conn, t: &str| {
        c.call(8, "terminal.get", json!({"terminal": t}))["error"]["data"]["kind"] == "not_found"
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !gone(&mut c, "t2") {
        assert!(std::time::Instant::now() < deadline, "t2 never went");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let again = c.call(9, "layout.close", json!({"panes": [SPLIT]}))["result"].clone();
    assert_eq!(again["version"], closed["version"], "{closed}\n{again}");
    // Whole items go with their terminals.
    assert_eq!(c.call(10, "layout.close", json!({"items": [ITEM, ITEM2]}))["result"]["items"], json!([]));
    while !(gone(&mut c, "t1") && gone(&mut c, "t3")) {
        assert!(std::time::Instant::now() < deadline, "t1 and t3 never went");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn until(c: &mut Conn, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let layout = c.call(80, "layout.get", list())["result"].clone();
        if ok(&layout) {
            return layout;
        }
        assert!(std::time::Instant::now() < deadline, "{what}: {layout}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn panes_follow_their_terminals() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let edit = json!({"operation": {"newItem": {"item": ITEM, "name": "", "pane": PANE}}});
    // A folder outside home is named by its path's end (Unix: the root, "/").
    let (cwd, name) = if cfg!(windows) { (r"C:\Windows", "Windows") } else { ("/", "/") };
    c.call(1, "layout.create", json!({"edit": edit, "run": {"argv": ["sleep", "100"], "cwd": cwd}}));
    // An automatic name follows the first terminal's folder.
    until(&mut c, "named after its folder", |l| l["items"][0]["name"] == name);
    // A helper started from it joins its item.
    c.call(2, "terminal.run", json!({"argv": ["sleep", "100"], "parent": "t1"}));
    let joined =
        until(&mut c, "the helper joined", |l| l["items"][0]["root"]["children"][1]["terminal"]["address"] == "t2");
    assert_eq!(joined["background"], json!([]));
    // A terminal of its own is left for a person to place.
    c.call(3, "terminal.run", json!({"argv": ["sleep", "100"], "no_parent": true}));
    until(&mut c, "a terminal in the background", |l| l["background"][0]["address"] == "t3");
    // A pane whose terminal ended goes.
    c.call(4, "terminal.kill", json!({"terminal": "t2"}));
    until(&mut c, "the ended pane went", |l| l["items"][0]["root"]["terminal"]["address"] == "t1");
}

const DEVICE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn a_declared_device_cannot_stop_or_restart_the_core() {
    let s = Core::start();
    let kind = |reply: &Value| reply["error"]["data"]["kind"].clone();
    let declare = json!({"device": DEVICE, "role": "admin"});
    for method in ["server.stop", "server.restart"] {
        let mut c = Conn::new(&s);
        c.call(1, "connection.declare", declare.clone());
        assert_eq!(kind(&c.call(2, method, json!({}))), "local_only", "{method}");
    }
    // The core still answers this machine's own user.
    assert!(Conn::new(&s).call(1, "server.status", json!({}))["result"]["pid"].is_u64());
}

#[test]
fn a_connection_declares_who_it_acts_for_first_and_once() {
    let s = Core::start();
    let kind = |reply: &Value| reply["error"]["data"]["kind"].clone();
    let declare = json!({"device": DEVICE, "role": "admin"});
    let mut c = Conn::new(&s);
    assert_eq!(c.call(1, "connection.declare", declare.clone())["result"], declare);
    assert_eq!(kind(&c.call(2, "connection.declare", declare.clone())), "already_declared");
    // Only the first request may declare.
    let mut late = Conn::new(&s);
    late.call(1, "layout.get", list());
    assert_eq!(kind(&late.call(2, "connection.declare", declare.clone())), "declare_first");
    for bad in [json!({"device": DEVICE.to_uppercase(), "role": "admin"}), json!({"device": DEVICE, "role": "owner"})] {
        assert_eq!(kind(&Conn::new(&s).call(1, "connection.declare", bad)), "invalid_params");
    }

    // A declaration stays with the connection after it switches to frames.
    use herdr_core::wire;
    use std::io::Read;
    let mut framed = Conn::new(&s);
    framed.call(1, "connection.declare", declare.clone());
    assert!(framed.call(2, "hello", json!({"framed": true}))["result"].is_object());
    let again = json!({"jsonrpc": "2.0", "id": 3, "method": "connection.declare", "params": declare});
    framed.0.get_mut().write_all(&wire::encode(0, wire::DATA, again.to_string().as_bytes())).unwrap();
    let mut header = [0; wire::HEADER];
    framed.0.read_exact(&mut header).unwrap();
    let (_, _, len) = wire::decode_header(&header).unwrap();
    let mut payload = vec![0; len];
    framed.0.read_exact(&mut payload).unwrap();
    assert_eq!(kind(&serde_json::from_slice(&payload).unwrap()), "already_declared");

    // The host node's connect declares before the other side's first byte.
    let mut connect = s
        .command()
        .args(["connect", "--device", DEVICE, "--role", "member"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let theirs = json!({"jsonrpc": "2.0", "id": 1, "method": "connection.declare", "params": {"device": DEVICE, "role": "admin"}});
    writeln!(connect.stdin.take().unwrap(), "{theirs}").unwrap();
    let out = connect.wait_with_output().unwrap();
    let replies: Vec<Value> = out
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(kind(&replies[0]), "already_declared");
}

#[test]
fn an_item_a_device_took_over_takes_typing_and_size_from_it_alone() {
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let s = Core::start();
    s.cli(&["run", "--bg", "cat"]);
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let identity = phone.call("layout.get", list())["result"]["background"][0].clone();
    let t = identity["address"].as_str().unwrap().to_string();
    // An item a device creates is that device's.
    let placed = phone.call("layout.apply", json!({"edits": [new_item(&identity)]}))["result"].clone();
    assert_eq!(placed["owners"], json!({ITEM: DEVICE}));
    let size = || {
        let got = s.cli(&["get", &t]);
        (got["cols"].as_u64().unwrap(), got["rows"].as_u64().unwrap())
    };
    let screen = || s.cli(&["read", &t])["text"].as_str().unwrap().to_string();
    let before = size();

    // This machine's user watches: its size and typing do not count.
    let mut mac = Framed::new(&s.socket(), None);
    let on_mac = mac.attach(&t, 101, 31);
    mac.send(on_mac, herdr_core::wire::DATA, b"typed-on-mac\r");
    // Another device's typing calls are refused; this machine's programs still type.
    let mut other = Conn::new(&s);
    other.call(1, "connection.declare", json!({"device": OTHER, "role": "admin"}));
    let refused = other.call(2, "terminal.keys", json!({"terminal": t, "keys": ["a"]}));
    assert_eq!(refused["error"]["data"]["kind"], "not_owner", "{refused}");
    // The device's own viewer sizes it and types into it.
    let on_phone = phone.attach(&t, 91, 21);
    soon("the device's size", || (size() == (91, 21)).then_some(()));
    phone.send(on_phone, herdr_core::wire::DATA, b"typed-on-phone\r");
    soon("the device's typing", || screen().contains("typed-on-phone").then_some(()));
    assert!(!screen().contains("typed-on-mac"));
    assert_ne!(before, (101, 31));

    // Taken back: this machine's size, kept while the device owned the
    // item, counts without attaching again; the device's typing no longer does.
    let back = mac.call("layout.takeover", json!({"item": ITEM}))["result"].clone();
    assert_eq!(back["owners"], json!({}));
    assert!(back["version"].as_u64() > placed["version"].as_u64(), "clients hear of it");
    soon("this machine's size", || (size() == (101, 31)).then_some(()));
    phone.resize(on_phone, 92, 22);
    phone.send(on_phone, herdr_core::wire::DATA, b"late-phone\r");
    // Typed until it shows: a Windows console now and then loses the first
    // character typed right after a resize.
    soon("this machine's typing", || {
        mac.send(on_mac, herdr_core::wire::DATA, b"typed-later\r");
        screen().contains("typed-later").then_some(())
    });
    assert!(!screen().contains("late-phone"));
    assert_eq!(size(), (101, 31));

    // A device that may no longer connect loses what it took over; only
    // this machine's user says so.
    assert_eq!(phone.call("layout.takeover", json!({"item": ITEM}))["result"]["owners"], json!({ITEM: DEVICE}));
    let denied = phone.call("layout.release", json!({"device": DEVICE}));
    assert_eq!(denied["error"]["data"]["kind"], "denied");
    assert_eq!(mac.call("layout.release", json!({"device": DEVICE}))["result"]["owners"], json!({}));
}

/// The size of terminal `t`.
fn size(s: &Core, t: &str) -> (u64, u64) {
    let got = s.cli(&["get", t]);
    (got["cols"].as_u64().unwrap(), got["rows"].as_u64().unwrap())
}

#[test]
fn a_devices_terminal_keeps_its_size_when_the_device_leaves() {
    let s = Core::start();
    s.cli(&["run", "--bg", "cat"]);
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let mut mac = Framed::new(&s.socket(), None);
    let identity = mac.call("layout.get", list())["result"]["background"][0].clone();
    let t = identity["address"].as_str().unwrap().to_string();
    mac.call("layout.apply", json!({"edits": [new_item(&identity)]}));
    let headless = size(&s, &t);

    // This machine's user's: headless again once nobody types into it.
    let on_mac = mac.attach(&t, 101, 31);
    soon("this machine's size", || (size(&s, &t) == (101, 31)).then_some(()));
    mac.send(on_mac, herdr_core::wire::CLOSE, b"");
    soon("headless", || (size(&s, &t) == headless).then_some(()));

    // The device's: the size it left, whoever watches and leaves after it.
    phone.call("layout.takeover", json!({"item": ITEM}));
    phone.attach(&t, 51, 41);
    soon("the device's size", || (size(&s, &t) == (51, 41)).then_some(()));
    drop(phone);
    let mut watching = Framed::new(&s.socket(), Some(DEVICE));
    let seen = watching.attach_with(&t, 80, 24, json!({"observe": true, "marks": true}));
    let painted = watching.mark(seen, |m| m["type"] == "paint_begin");
    assert_eq!((painted["cols"].as_u64(), painted["rows"].as_u64()), (Some(51), Some(41)), "{painted}");
    watching.send(seen, herdr_core::wire::CLOSE, b"");
    let on_mac = mac.attach(&t, 101, 31);
    mac.send(on_mac, herdr_core::wire::CLOSE, b"");
    // Answered after the close was handled.
    mac.call("layout.get", list());
    assert_eq!(size(&s, &t), (51, 41));
}

#[test]
fn an_item_its_device_left_for_long_is_its_again_once_it_shows_it() {
    let s = Core::configured("test_away_ms = 700\n");
    s.cli(&["run", "--bg", "cat"]);
    let identity = Conn::new(&s).call(1, "layout.get", list())["result"]["background"][0].clone();
    let t = identity["address"].as_str().unwrap().to_string();
    Conn::new(&s).call(1, "layout.apply", json!({"edits": [new_item(&identity)]}));
    let owners = || Conn::new(&s).call(1, "layout.get", list())["result"]["owners"].clone();
    let returning = json!({"item": ITEM, "returning": true});
    // The device takes it, sizes it, leaves, and is away long enough.
    let lapse = || {
        let mut phone = Framed::new(&s.socket(), Some(DEVICE));
        phone.call("layout.takeover", json!({"item": ITEM}));
        phone.attach(&t, 51, 41);
        soon("the device's size", || (size(&s, &t) == (51, 41)).then_some(()));
        drop(phone);
        soon("back to this machine's user", || (owners() == json!({})).then_some(()));
        assert_eq!(size(&s, &t), (51, 41), "nobody else sized it");
        Framed::new(&s.socket(), Some(DEVICE))
    };
    let result = |c: &mut Framed, method: &str, params: &Value| c.call(method, params.clone())["result"].clone();

    // Connecting, attaching (an app attaches what it does not show) and
    // watching bring nothing back; it hears that it may have it.
    let mut phone = lapse();
    let on_phone = phone.attach(&t, 61, 42);
    phone.attach_with(&t, 61, 42, json!({"observe": true}));
    let seen = result(&mut phone, "layout.get", &list());
    assert_eq!((&seen["owners"], &seen["returns"]), (&json!({}), &json!([ITEM])));
    assert_eq!(size(&s, &t), (51, 41));
    // No one else hears that or gets it: not this machine's user, not another device.
    let mut other = Framed::new(&s.socket(), Some(&DEVICE.chars().rev().collect::<String>()));
    for c in [&mut other, &mut Framed::new(&s.socket(), None)] {
        let got = result(c, "layout.takeover", &returning);
        assert_eq!((&got["owners"], &got["returns"], &got["version"]), (&json!({}), &Value::Null, &seen["version"]));
    }
    // In the background it is not back.
    phone.call("layout.presence", json!({"foreground": false}));
    assert_eq!(result(&mut phone, "layout.takeover", &returning)["owners"], json!({}));
    phone.call("layout.presence", json!({"foreground": true}));
    // It shows it: its, at the size it asked for, and it types.
    let back = result(&mut phone, "layout.takeover", &returning);
    assert_eq!((&back["owners"], &back["returns"]), (&json!({ITEM: DEVICE}), &Value::Null));
    assert!(back["version"].as_u64() > seen["version"].as_u64(), "clients hear of it");
    soon("its size", || (size(&s, &t) == (61, 42)).then_some(()));
    phone.send(on_phone, herdr_core::wire::DATA, b"typed-on-phone\r");
    let screen = || s.cli(&["read", &t])["text"].as_str().unwrap().to_string();
    soon("its typing", || screen().contains("typed-on-phone").then_some(()));
    drop(phone);

    // Programs typing for this machine's user change nothing: not whose it is, nor whose it may be again.
    let mut phone = lapse();
    for typed in [["send", &t, "from-a-program"], ["keys", &t, "a"]] {
        s.cli(&typed);
        assert_eq!(result(&mut phone, "layout.get", &list())["returns"], json!([ITEM]), "{typed:?}");
    }
    soon("the program's typing", || screen().contains("from-a-program").then_some(()));
    assert_eq!(result(&mut phone, "layout.takeover", &returning)["owners"], json!({ITEM: DEVICE}));
    drop(phone);

    // Used meanwhile, it stays this machine's user's, and the device hears so.
    let used = |what: &str, by: &dyn Fn()| {
        let mut phone = lapse();
        let mut hears = Conn::new(&s);
        hears.call(1, "events.subscribe", json!({"layout": true}));
        by();
        hears.event(|e| e["params"]["type"] == "layout");
        let got = result(&mut phone, "layout.takeover", &returning);
        assert_eq!((&got["owners"], &got["returns"]), (&json!({}), &Value::Null), "{what}");
    };
    let mac = |kind: u8| {
        let mut mac = Framed::new(&s.socket(), None);
        let on_mac = mac.attach(&t, 101, 31);
        mac.send(on_mac, kind, b"x");
        mac.call("layout.get", list());
    };
    used("typed into", &|| mac(herdr_core::wire::DATA));
    used("taken over", &|| drop(s.cli(&["takeover", "work"])));
    // An emulator's own answers are nobody typing.
    let mut phone = lapse();
    mac(herdr_core::wire::AUTOMATIC_INPUT);
    // This machine's user sized it and left: headless, as theirs always is.
    soon("headless", || (size(&s, &t).0 != 51 && size(&s, &t).0 != 101).then_some(()));
    assert_eq!(result(&mut phone, "layout.takeover", &returning)["owners"], json!({ITEM: DEVICE}));
}

#[test]
fn a_terminal_past_the_ninth_is_placed_and_owned_by_its_address() {
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let s = Core::start();
    for _ in 0..20 {
        s.cli(&["run", "--bg", "sleep", "100"]);
    }
    // Addresses go t9, t10, ... t1a is not one (no vowels): the 20th is t1b.
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let background = phone.call("layout.get", list())["result"]["background"].clone();
    let addresses: Vec<&str> = background.as_array().unwrap().iter().map(|i| i["address"].as_str().unwrap()).collect();
    assert_eq!(addresses.len(), 20, "{background}");
    assert!(addresses.contains(&"t10") && !addresses.contains(&"t1a"), "{addresses:?}");
    let identity = background.as_array().unwrap().iter().find(|i| i["address"] == "t1b").unwrap().clone();
    let placed = phone.call("layout.apply", json!({"edits": [new_item(&identity)]}))["result"].clone();
    assert_eq!(placed["owners"], json!({ITEM: DEVICE}));
    assert_eq!(placed["items"][0]["root"]["terminal"], identity);
    assert_eq!(placed["background"].as_array().unwrap().len(), 19);
    // Its owner alone types into it; another device may still type into one it does not own.
    let mut other = Conn::new(&s);
    other.call(1, "connection.declare", json!({"device": OTHER, "role": "admin"}));
    let refused = other.call(2, "terminal.keys", json!({"terminal": "t1b", "keys": ["a"]}));
    assert_eq!(refused["error"]["data"]["kind"], "not_owner", "{refused}");
    assert!(other.call(3, "terminal.keys", json!({"terminal": "t10", "keys": ["a"]}))["result"].is_object());
    let typed = phone.call("terminal.keys", json!({"terminal": "t1b", "keys": ["a"]}));
    assert!(typed["result"].is_object(), "{typed}");
    // Taken back by this machine's user, by the same address.
    assert_eq!(s.cli(&["takeover", "work"])["owners"], json!({}));
    assert_eq!(s.cli(&["get", "t1b"])["state"], "live");
}

#[test]
fn a_viewer_that_may_not_size_its_terminal_is_painted_at_the_size_it_has() {
    let s = Core::start();
    s.cli(&["run", "--bg", "cat"]);
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let identity = phone.call("layout.get", list())["result"]["background"][0].clone();
    let t = identity["address"].as_str().unwrap().to_string();
    phone.call("layout.apply", json!({"edits": [new_item(&identity)]}));
    phone.attach(&t, 91, 21);
    soon("the device's size", || {
        let got = s.cli(&["get", &t]);
        (got["cols"] == 91 && got["rows"] == 21).then_some(())
    });

    // This machine's user watches with marks, at the size the terminal has.
    let mut mac = Framed::new(&s.socket(), None);
    let on_mac = mac.attach_with(&t, 101, 31, json!({"marks": true}));
    let painted = |m: &Value| m["type"] == "paint_begin";
    let first = mac.mark(on_mac, painted);
    assert_eq!((first["cols"].as_u64(), first["rows"].as_u64()), (Some(91), Some(21)), "{first}");

    // A viewer that resized its own screen waits for a paint at its new
    // size; the terminal keeps its size, so it is painted at that one.
    mac.resize(on_mac, 120, 40);
    let again = mac.mark(on_mac, painted);
    assert_eq!(again["reason"], "resync", "{again}");
    assert_eq!((again["cols"].as_u64(), again["rows"].as_u64()), (Some(91), Some(21)), "{again}");
    assert!(again["paintGen"].as_u64() > first["paintGen"].as_u64());
    let got = s.cli(&["get", &t]);
    assert_eq!((got["cols"].as_u64(), got["rows"].as_u64()), (Some(91), Some(21)));
}

#[test]
fn an_owner_change_that_cannot_be_saved_still_reaches_clients() {
    let s = Core::start();
    s.cli(&["run", "--bg", "cat"]);
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let identity = phone.call("layout.get", list())["result"]["background"][0].clone();
    let placed = phone.call("layout.apply", json!({"edits": [new_item(&identity)]}))["result"].clone();
    assert_eq!(placed["owners"], json!({ITEM: DEVICE}));
    let mut layout = Conn::new(&s);
    layout.call(1, "events.subscribe", json!({"layout": true, "docs": ["none"]}));

    // The layout can no longer be written.
    let saved = state(&s).join("items.json");
    let blocked = saved.with_extension("tmp");
    std::fs::create_dir(&blocked).unwrap();
    let before = std::fs::read(&saved).unwrap();
    let mut mac = Conn::new(&s);
    let back = mac.call(1, "layout.takeover", json!({"item": ITEM}))["result"].clone();
    assert_eq!(back["owners"], json!({}));
    let version = back["version"].as_u64().unwrap();
    assert!(version > placed["version"].as_u64().unwrap(), "{back}");
    layout.event(|m| m["params"]["type"] == "layout" && m["params"]["data"]["version"] == version);
    assert_eq!(std::fs::read(&saved).unwrap(), before, "nothing was saved");
    assert_eq!(mac.call(2, "layout.get", list())["result"]["version"].as_u64(), Some(version));

    // A change that cannot be saved is refused whole: no item, no owner for
    // it, and its terminal still in the background.
    s.cli(&["run", "--bg", "cat"]);
    let loose = phone.call("layout.get", list())["result"]["background"][0].clone();
    let edit = json!({"operation": {"newItem": {"item": ITEM2, "name": "x", "pane": PANE3, "identity": loose}}});
    let refused = phone.call("layout.apply", json!({"edits": [edit]}));
    assert_eq!(refused["error"]["data"]["kind"], "internal", "{refused}");
    let same = phone.call("layout.get", list())["result"].clone();
    assert_eq!((&same["items"], &same["owners"]), (&placed["items"], &json!({})));
    assert_eq!(same["background"], json!([loose]));

    // Saved again, the next change is newer than what clients heard.
    std::fs::remove_dir(&blocked).unwrap();
    let taken = phone.call("layout.takeover", json!({"item": ITEM}))["result"].clone();
    assert!(taken["version"].as_u64().unwrap() > version, "{taken}");
    let file: Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
    assert_eq!(file["version"], taken["version"]);
}

/// The state folder of the core under test.
fn state(s: &Core) -> PathBuf {
    fn find(dir: &std::path::Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            if entry.file_name() == "terminals.json" {
                return Some(dir.into());
            }
            if entry.file_type().ok()?.is_dir()
                && let Some(found) = find(&entry.path())
            {
                return Some(found);
            }
        }
        None
    }
    #[cfg(unix)]
    let root = s.socket().parent().unwrap().parent().unwrap().to_path_buf();
    #[cfg(windows)]
    let root = s.0.root.clone();
    find(&root).expect("the core saved its terminals")
}

fn soon<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(done) = f() {
            return done;
        }
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn panes_from_the_command_line() {
    let s = Core::start();
    let first = s.cli(&["open", "--bg", "--name", "work", "sleep", "100"])["address"].as_str().unwrap().to_string();
    // Panes by their terminal's address; the new one runs beside it.
    let split = s.cli(&["pane", "split", &first, "sleep", "100"]);
    let root = &split["items"][0]["root"];
    assert_eq!(root["axis"], "horizontal");
    let second = root["children"][1]["terminal"]["address"].as_str().unwrap().to_string();
    s.cli(&["pane", "rename", &second, "logs"]);
    let swapped = s.cli(&["pane", "swap", "logs", &first]);
    assert_eq!(swapped["items"][0]["root"]["children"][0]["displayName"], "logs");
    let zoomed = s.cli(&["pane", "zoom", "logs"]);
    assert!(zoomed["items"][0]["zoom"].is_string());
    s.cli(&["pane", "zoom", "logs", "--off"]);
    // The terminal by the start of its id.
    let id = split["items"][0]["id"].as_str().unwrap()[..8].to_string();
    assert_eq!(s.cli(&["rename", &id, "home"])["items"][0]["name"], "home");
    let one = s.cli(&["pane", "rm", "logs"]);
    assert_eq!(one["items"][0]["root"]["terminal"]["address"], first.as_str());
    assert_eq!(s.cli(&["takeover", "home"])["owners"], json!({}));
    assert_eq!(s.cli(&["close", "home"])["items"], json!([]));
    // A name that is not there says so.
    let missing = s.command().args(["--json", "close", "nowhere"]).output().unwrap();
    let error: Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "not_found");
}

#[test]
fn detached_panes_and_moves_keep_their_owner() {
    const BOTH: &str = "00000000-0000-4000-8000-000000000009";
    let s = Core::start();
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let mut mac = Framed::new(&s.socket(), None);
    let sleep = json!({"argv": ["sleep", "100"]});
    let new = |item: &str, pane: &str| json!({"operation": {"newItem": {"item": item, "name": "w", "pane": pane}}});
    phone.call("layout.create", json!({"edit": new(ITEM, PANE), "run": sleep}));
    let split = json!({"operation": {"split": {"item": ITEM, "pane": PANE, "newPane": SPLIT, "axis": "vertical", "branch": BRANCH}},
        "expected": [{"id": ITEM, "generation": 1}]});
    phone.call("layout.create", json!({"edit": split, "run": sleep}));
    mac.call("layout.create", json!({"edit": new(ITEM2, PANE3), "run": sleep}));
    // Whoever takes it out, a pane stays its item's owner's.
    let detach = json!({"operation": {"detach": {"source": ITEM, "pane": SPLIT, "item": BOTH, "name": "out"}},
        "expected": [{"id": ITEM, "generation": 2}]});
    let apart = mac.call("layout.apply", json!({"edits": [detach]}))["result"].clone();
    let order: Vec<&str> = apart["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(order, [ITEM, BOTH, ITEM2]);
    assert_eq!(apart["owners"], json!({ITEM: DEVICE, BOTH: DEVICE}));
    // Its reply lost: done already.
    assert_eq!(mac.call("layout.apply", json!({"edits": [detach]}))["result"]["version"], apart["version"]);
    // Into an item of another owner: no, and nothing of the call applies.
    let onto = |source: &str, pane: &str, g: u64, to: &str, beside: &str, h: u64| {
        json!({"operation": {"move": {"source": source, "destination": to, "pane": pane, "beside": beside,
            "axis": "vertical", "branch": BRANCH}}, "expected": [{"id": source, "generation": g}, {"id": to, "generation": h}]})
    };
    let rename = json!({"operation": {"renameItem": {"item": ITEM2, "name": "x"}}, "expected": [{"id": ITEM2, "generation": 1}]});
    let refused = phone.call("layout.apply", json!({"edits": [rename, onto(BOTH, SPLIT, 3, ITEM2, PANE3, 2)]}));
    assert_eq!(refused["error"]["data"]["kind"], "not_owner", "{refused}");
    let same = mac.call("layout.get", list())["result"].clone();
    assert_eq!((&same["version"], &same["items"]), (&apart["version"], &apart["items"]));
    let back = phone.call("layout.apply", json!({"edits": [onto(BOTH, SPLIT, 3, ITEM, PANE, 3)]}))["result"].clone();
    assert_eq!(back["owners"], json!({ITEM: DEVICE}));
    // A restart: everything is this machine's user's again.
    s.restart();
    let after = Conn::new(&s).call(1, "layout.get", list())["result"].clone();
    assert_eq!((&after["owners"], &after["items"]), (&json!({}), &back["items"]));
}

#[test]
fn a_move_that_takes_over_changes_owner_and_layout_together() {
    let s = Core::start();
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let mut mac = Framed::new(&s.socket(), None);
    let new = |item: &str, pane: &str| json!({"operation": {"newItem": {"item": item, "name": "w", "pane": pane}}});
    let run = json!({"argv": ["sleep", "100"]});
    phone.call("layout.create", json!({"edit": new(ITEM, PANE), "run": run}));
    let made = mac.call("layout.create", json!({"edit": new(ITEM2, PANE3), "run": run}))["result"].clone();
    let t = made["items"][0]["root"]["terminal"]["address"].as_str().unwrap().to_string();
    mac.attach(&t, 101, 31);
    let onto = |g: u64| {
        json!({"operation": {"move": {"source": ITEM2, "destination": ITEM, "pane": PANE3, "beside": PANE, "axis": "vertical",
            "branch": BRANCH}}, "expected": [{"id": ITEM2, "generation": 1}, {"id": ITEM, "generation": g}]})
    };
    // Refused, nobody lost anything.
    let refused = mac.call("layout.apply", json!({"edits": [onto(7)], "take_over": true}));
    assert_eq!(refused["error"]["data"]["kind"], "conflict", "{refused}");
    let same = mac.call("layout.get", list())["result"].clone();
    assert_eq!((&same["version"], &same["owners"]), (&made["version"], &json!({ITEM: DEVICE})));
    // The pane and the item it moves into are the caller's, which sizes both.
    let moved = mac.call("layout.apply", json!({"edits": [onto(1)], "take_over": true}))["result"].clone();
    assert_eq!((moved["items"].as_array().unwrap().len(), &moved["owners"]), (1, &json!({})));
    drop(phone);
    soon("the caller's size", || (s.cli(&["get", &t])["cols"] == 101).then_some(()));
}

#[test]
fn clients_that_know_only_spaces_are_told_so_and_change_nothing() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let hello = c.call(1, "hello", json!({}))["result"]["features"].as_array().unwrap().clone();
    assert!(hello.contains(&json!("flat-layout")) && !hello.contains(&json!("machine-events")), "{hello:?}");
    let sleep = json!({"argv": ["sleep", "100"]});
    let edit = json!({"operation": {"newItem": {"item": ITEM, "name": "work", "pane": PANE}}});
    let made = c.call(2, "layout.create", json!({"edit": edit, "run": sleep}))["result"].clone();
    let expected = json!([{"id": ITEM, "generation": 1}]);
    let new_space =
        json!({"operation": {"newSpace": {"space": SPLIT, "name": "", "tab": ITEM2, "tabName": "", "pane": PANE3}}});
    for (method, params) in [
        ("layout.get", json!({})),
        ("layout.own", json!({})),
        ("layout.takeover", json!({"space": ITEM})),
        ("layout.close", json!({"tabs": [ITEM]})),
        ("layout.close", json!({"panes": [PANE], "tabs": [], "spaces": [], "terminals": [], "expected": []})),
        ("layout.create", json!({"edit": new_space, "run": sleep})),
        ("layout.apply", json!({"edits": [new_space]})),
        (
            "layout.apply",
            json!({"edits": [{"operation": {"zoom": {"tab": ITEM, "pane": PANE}}, "expected": expected}]}),
        ),
        (
            "layout.apply",
            json!({"edits": [{"operation": {"renameTab": {"tab": ITEM, "name": "x"}}, "expected": expected}]}),
        ),
    ] {
        let reply = c.call(3, method, params.clone());
        assert_eq!(reply["error"]["data"]["kind"], "client_outdated", "{method} {params}: {reply}");
    }
    let after = c.call(4, "layout.get", list())["result"].clone();
    assert_eq!((&after["version"], &after["items"]), (&made["version"], &made["items"]));
    assert_eq!(live(&mut c).len(), 1);
    // The host node's calls are the same as before.
    assert!(c.call(5, "layout.release", json!({"device": DEVICE}))["result"].is_object());
}

/// The pids of the live terminals, by address.
fn pids(c: &mut Conn) -> Vec<(Value, Value)> {
    live(c).iter().filter(|t| t["state"] == "live").map(|t| (t["address"].clone(), t["pid"].clone())).collect()
}

/// An older core's layout with programs running: the next core shows each of
/// them, in an item or in the background, without touching one.
#[test]
fn an_older_layout_and_a_damaged_one_keep_every_program() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let run = |c: &mut Conn, params: Value| {
        let t = c.call(1, "terminal.run", params)["result"].clone();
        t["address"].as_str().unwrap().to_string()
    };
    for pane in [PANE, SPLIT, PANE3] {
        run(&mut c, json!({"argv": ["cat"], "no_parent": true, "labels": {"nearshell.pane": pane}}));
    }
    run(&mut c, json!({"argv": ["cat"], "no_parent": true}));
    // One the app started without a pane.
    run(&mut c, json!({"argv": ["cat"], "no_parent": true, "labels": {"nearshell.owner": "nearshell"}}));
    let before = pids(&mut c);
    assert_eq!(before.len(), 5);
    let terminals = c.call(2, "layout.get", list())["result"]["background"].clone();
    let at = |a: &str| terminals.as_array().unwrap().iter().find(|t| t["address"] == a).unwrap().clone();
    let leaf = |id: &str, a: &str| json!({"id": id, "terminal": at(a), "children": [], "weights": []});
    let old = json!({"version": 5, "owned": true, "followed": 0, "spaces": [
        {"id": BRANCH, "name": "work", "automaticName": false, "colorIndex": 2, "tabs": [
            {"id": ITEM, "name": "", "generation": 4, "root": leaf(PANE, "t1")},
            {"id": ITEM2, "name": "logs", "generation": 2, "root": {"id": "00000000-0000-4000-8000-00000000000a",
                "axis": "vertical", "weights": [1, 1], "children": [leaf(SPLIT, "t2"), leaf(PANE3, "t3")]}}]}]});
    let state = state(&s);
    let _ = std::fs::remove_file(state.join("items.json"));
    std::fs::write(state.join("layout.json"), serde_json::to_vec(&old).unwrap()).unwrap();
    let file = std::fs::read(state.join("layout.json")).unwrap();
    s.restart();
    let mut c = Conn::new(&s);
    let got = c.call(3, "layout.get", list())["result"].clone();
    assert_eq!(got["items"][0]["id"], ITEM);
    assert_eq!((&got["items"][0]["name"], &got["items"][1]["name"]), (&json!("work"), &json!("work · logs")));
    assert_eq!((&got["items"][0]["wasSpace"], &got["items"][1]["generation"]), (&json!(BRANCH), &json!(2)));
    assert_eq!(got["background"], json!([at("t4"), at("t5")]));
    assert_eq!(pids(&mut c), before);
    assert_eq!(std::fs::read(state.join("layout.json")).unwrap(), file, "left for the older core");
    c.call(4, "terminal.send", json!({"terminal": "t1", "text": "still-here"}));
    soon("it still answers", || {
        let read = c.call(5, "terminal.read", json!({"terminal": "t1"}));
        read["result"]["text"].as_str().unwrap().contains("still-here").then_some(())
    });

    // The file is damaged: those started for a pane or by the app get an item
    // each, the others are in the background.
    std::fs::write(state.join("items.json"), b"{\"version\": 9, \"items\": [{").unwrap();
    s.restart();
    let mut c = Conn::new(&s);
    let got = c.call(6, "layout.get", list())["result"].clone();
    let panes: Vec<&Value> = got["items"].as_array().unwrap().iter().map(|i| &i["root"]["id"]).collect();
    assert_eq!(panes[..3], [PANE, SPLIT, PANE3]);
    assert_eq!((panes.len(), &got["items"][3]["root"]["terminal"]), (4, &at("t5")));
    assert_eq!(got["background"], json!([at("t4")]));
    assert_eq!(pids(&mut c), before);
    assert!(state.join("items.json.bad").exists());
}

/// Its list is on disk but cannot be read for a while: clients are told so
/// and never get another list, terminals are reached by address, and then the
/// list is back as it was, with what started meanwhile.
#[cfg(unix)]
#[test]
fn a_list_that_cannot_be_read_for_a_while_is_waited_for() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let sleep = json!({"argv": ["sleep", "100"]});
    let edit = json!({"operation": {"newItem": {"item": ITEM, "name": "work", "pane": PANE}}});
    c.call(1, "layout.create", json!({"edit": edit, "run": {"argv": ["cat"]}}));
    let split = json!({"operation": {"split": {"item": ITEM, "pane": PANE, "newPane": SPLIT, "axis": "vertical", "branch": BRANCH}},
        "expected": [{"id": ITEM, "generation": 1}]});
    let made = c.call(2, "layout.create", json!({"edit": split, "run": sleep}))["result"].clone();
    let (file, away) = (state(&s).join("items.json"), state(&s).join("away"));
    let saved = std::fs::read(&file).unwrap();
    std::fs::rename(&file, &away).unwrap();
    std::os::unix::fs::symlink(&file, &file).unwrap();
    s.restart();

    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let mut events = Conn::new(&s);
    events.call(1, "events.subscribe", json!({"layout": true, "docs": ["none"]}));
    let rename = |generation: u64| {
        json!({"edits": [{"operation": {"renameItem": {"item": ITEM, "name": "x"}},
        "expected": [{"id": ITEM, "generation": generation}]}]})
    };
    let new = json!({"operation": {"newItem": {"item": ITEM2, "name": "", "pane": PANE3}}});
    let refused = |phone: &mut Framed| {
        for (method, params) in [
            ("layout.get", list()),
            ("layout.apply", rename(2)),
            ("layout.create", json!({"edit": new, "run": sleep})),
            ("layout.close", json!({"items": [ITEM]})),
            ("layout.takeover", json!({"item": ITEM})),
        ] {
            assert_eq!(phone.call(method, params)["error"]["data"]["kind"], "layout_unavailable", "{method}");
        }
        // Only this machine's own user asks for this one.
        let released = Conn::new(&s).call(1, "layout.release", json!({"device": DEVICE}));
        assert_eq!(released["error"]["data"]["kind"], "layout_unavailable", "{released}");
    };
    refused(&mut phone);
    // By address everything works, for a device too.
    let listed = s.cli(&["ls"])["terminals"].clone();
    assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
    assert!(listed.as_array().unwrap().iter().all(|t| t.get("item").is_none()), "{listed}");
    phone.call("terminal.send", json!({"terminal": "t1", "text": "still-here"}));
    soon("it still answers", || {
        let read = phone.call("terminal.read", json!({"terminal": "t1"}));
        read["result"]["text"].as_str().unwrap().contains("still-here").then_some(())
    });
    let loose = phone.call("terminal.run", json!({"argv": ["sleep", "100"], "no_parent": true}));
    assert_eq!(loose["result"]["address"], "t3");
    phone.call("terminal.run", json!({"argv": ["sleep", "100"], "parent": "t1"}));
    // Read again and again (every 2 s), it stays as it is.
    std::thread::sleep(std::time::Duration::from_secs(5));
    refused(&mut phone);
    assert!(std::fs::read_link(&file).is_ok(), "nothing was written over it");
    assert_eq!(std::fs::read(&away).unwrap(), saved);

    std::fs::rename(&away, &file).unwrap();
    // The first that subscribers hear is a version newer than the file's.
    let event = events.event(|_| true)["params"].clone();
    assert_eq!(event["type"], "layout", "{event}");
    assert!(event["data"]["version"].as_u64() > made["version"].as_u64(), "{event}");
    let back = soon("the list with the helper in it", || {
        let l = phone.call("layout.get", list())["result"].clone();
        (l["items"][0]["generation"] == 3).then_some(l)
    });
    let root = &back["items"][0]["root"];
    assert_eq!((back["items"].as_array().unwrap().len(), &back["items"][0]["id"]), (1, &json!(ITEM)));
    assert!([root, &root["children"][0]].contains(&&made["items"][0]["root"]), "{root}");
    assert_eq!(root["children"].as_array().unwrap().last().unwrap()["terminal"]["address"], "t4");
    let background = back["background"].as_array().unwrap();
    assert_eq!((background.len(), &background[0]["address"]), (1, &json!("t3")));
    assert_eq!(back["owners"], json!({}));
    let renamed = phone.call("layout.apply", rename(3))["result"].clone();
    assert_eq!(renamed["items"][0]["name"], "x");

    // Where no terminal changes meanwhile, subscribers hear of it as soon.
    std::fs::rename(&file, &away).unwrap();
    std::os::unix::fs::symlink(&file, &file).unwrap();
    s.restart();
    let (mut c, mut events) = (Conn::new(&s), Conn::new(&s));
    events.call(1, "events.subscribe", json!({"layout": true, "docs": ["none"]}));
    assert_eq!(c.call(2, "layout.get", list())["error"]["data"]["kind"], "layout_unavailable");
    std::fs::rename(&away, &file).unwrap();
    let since = std::time::Instant::now();
    let event = events.event(|_| true)["params"].clone();
    assert!(since.elapsed().as_secs() < 15, "it was read again on its own");
    assert!(event["data"]["version"].as_u64() > renamed["version"].as_u64(), "{event}");
    assert_eq!(c.call(3, "layout.get", list())["result"]["items"], renamed["items"]);
}

/// A list may be over the size edits are held to (an older one converted):
/// ended terminals leave it all the same, and edits can only make it smaller.
#[test]
fn a_list_over_its_size_still_loses_ended_terminals() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let sleep = json!({"argv": ["sleep", "100"]});
    for (item, pane) in [(ITEM, PANE), (ITEM2, PANE3), (BRANCH, SPLIT)] {
        let edit = json!({"operation": {"newItem": {"item": item, "name": "w", "pane": pane}}});
        c.call(1, "layout.create", json!({"edit": edit, "run": sleep}));
    }
    // A name is bounded in characters, not in bytes.
    let long = format!("e{}", "\u{301}".repeat(1000)).repeat(60);
    let file = state(&s).join("items.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for i in 0..2 {
        saved["items"][i]["root"]["displayName"] = long.clone().into();
    }
    std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
    s.restart();
    let mut c = Conn::new(&s);
    let rename =
        json!({"operation": {"renameItem": {"item": ITEM, "name": "x"}}, "expected": [{"id": ITEM, "generation": 1}]});
    assert_eq!(c.call(2, "layout.apply", json!({"edits": [rename]}))["error"]["data"]["kind"], "capacity");
    // t4, a child of t1, has no room beside it; t3 ends, and the list is still too big.
    c.call(3, "terminal.run", json!({"argv": ["sleep", "100"], "parent": "t1"}));
    c.call(4, "terminal.kill", json!({"terminal": "t3"}));
    soon("t3 out of the list", || {
        let l = c.call(5, "layout.get", list())["result"].clone();
        (l["items"].as_array().unwrap().len() == 2 && l["background"][0]["address"] == "t4").then_some(())
    });
}

/// An item id emptied and used again in one call names a new item: its
/// maker's, not the old one's owner's.
#[test]
fn an_item_made_under_an_id_freed_in_the_same_call_is_its_makers() {
    let s = Core::start();
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let mut mac = Framed::new(&s.socket(), None);
    let sleep = json!({"argv": ["sleep", "100"]});
    for (item, pane) in [(ITEM, PANE), (ITEM2, PANE3)] {
        let edit = json!({"operation": {"newItem": {"item": item, "name": "w", "pane": pane}}});
        phone.call("layout.create", json!({"edit": edit, "run": sleep}));
    }
    s.cli(&["run", "--bg", "sleep", "100"]);
    let loose = mac.call("layout.get", list())["result"]["background"][0].clone();
    let away = json!({"operation": {"move": {"source": ITEM, "destination": ITEM2, "pane": PANE, "beside": PANE3,
        "axis": "horizontal", "branch": BRANCH}}, "expected": [{"id": ITEM, "generation": 1}, {"id": ITEM2, "generation": 1}]});
    let again = json!({"operation": {"newItem": {"item": ITEM, "name": "mine", "pane": SPLIT, "identity": loose}}});
    let got = mac.call("layout.apply", json!({"edits": [away, again]}));
    assert_eq!(got["result"]["owners"], json!({ITEM2: DEVICE}), "{got}");
}
