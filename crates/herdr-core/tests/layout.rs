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
        let s = scratch::Scratch::new();
        s.config(&format!("socket = '{}'", s.socket().display()));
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
        Core(remote::World::new(std::path::Path::new(remote::NHC)))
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

const SPACE: &str = "00000000-0000-4000-8000-000000000001";
const TAB: &str = "00000000-0000-4000-8000-000000000002";
const PANE: &str = "00000000-0000-4000-8000-000000000003";

fn new_space(identity: &Value) -> Value {
    json!({"operation": {"newSpace": {"space": SPACE, "name": "work", "tab": TAB, "tabName": "", "pane": PANE, "identity": identity}}})
}

#[test]
fn the_layout_places_terminals_retries_safely_and_survives_a_restart() {
    let s = Core::start();
    s.cli(&["run", "--bg", "sleep", "100"]);
    let mut c = Conn::new(&s);
    let empty = c.call(1, "layout.get", json!({}))["result"].clone();
    assert_eq!((empty["version"].clone(), empty["spaces"].clone()), (json!(0), json!([])));
    let identity = empty["unplaced"][0].clone();
    assert_eq!(identity["address"], "t1");
    let mut layout = Conn::new(&s);
    layout.call(1, "events.subscribe", json!({"layout": true}));
    let mut all = Conn::new(&s);
    let seq = all.call(1, "events.subscribe", json!({}))["result"]["seq"].as_u64().unwrap();

    // Lower-case ids are the same ids: they are stored as the app writes them.
    let mut edit = new_space(&identity);
    edit["operation"]["newSpace"]["pane"] = PANE.to_lowercase().into();
    let placed = c.call(2, "layout.apply", json!({"edits": [edit]}))["result"].clone();
    assert_eq!(placed["version"], 1);
    assert_eq!(
        placed["spaces"][0]["tabs"][0]["root"],
        json!({"id": PANE, "terminal": identity, "children": [], "weights": []})
    );
    assert_eq!(placed["unplaced"], json!([]));
    // (Before it, possibly one saying the unplaced terminals changed.)
    let event = layout.event(|m| m["params"]["type"] == "layout" && m["params"]["data"]["version"] != 0);
    assert_eq!(event["params"]["data"], json!({"version": 1}));

    // A lost reply's retry finds its creation done.
    let again = c.call(3, "layout.apply", json!({"edits": [new_space(&identity)]}))["result"].clone();
    assert_eq!(again["version"], 1);
    // Edits name the generation they change; a stale one changes nothing.
    let stale =
        json!({"operation": {"renameTab": {"tab": TAB, "name": "x"}}, "expected": [{"id": TAB, "generation": 0}]});
    assert_eq!(c.call(4, "layout.apply", json!({"edits": [stale]}))["error"]["data"]["kind"], "conflict");
    let bad =
        json!({"operation": {"renameTab": {"tab": "t1", "name": "x"}}, "expected": [{"id": "t1", "generation": 1}]});
    assert_eq!(c.call(5, "layout.apply", json!({"edits": [bad]}))["error"]["data"]["kind"], "invalid_params");

    // Subscribers that did not ask for the layout never hear of it, and its
    // changes take no place in their sequence.
    assert!(event["params"].get("seq").is_none());
    c.call(6, "doc.set", json!({"name": "marker", "value": 1, "version": 0}));
    let first = all.event(|_| true);
    assert_eq!((first["params"]["type"].clone(), first["params"]["seq"].clone()), (json!("doc"), json!(seq + 1)));

    s.restart();
    let after = Conn::new(&s).call(7, "layout.get", json!({}))["result"].clone();
    assert_eq!((after["version"].clone(), after["spaces"].clone()), (json!(1), placed["spaces"].clone()));
}

#[test]
fn the_layout_follows_the_app_document_until_the_app_takes_it_over() {
    let s = Core::start();
    let core = s.cli(&["server", "status"])["core"]["id"].as_str().unwrap().to_string();
    let mut c = Conn::new(&s);
    let leaf = |n: u32| json!({"coreID": core, "address": format!("t{n}"), "createdMs": n});
    let app = |name: &str, core: &str| {
        json!({"schemaVersion": 1, "coreID": core, "nextActor": 1, "intents": [], "actors": [], "unclassified": [],
            "spaces": [{"id": SPACE, "name": name, "tabs": [{"id": TAB, "name": "", "generation": 1,
                "root": {"id": PANE, "terminal": leaf(1), "children": [], "weights": []}}]}],
            "tombstones": [{"identity": leaf(2), "phase": "killing"}, {"identity": leaf(3), "phase": "orphaned"}]})
    };
    c.call(1, "doc.set", json!({"name": "nearshell.layout", "value": app("one", &core), "version": 0}));
    let got = c.call(2, "layout.get", json!({}))["result"].clone();
    assert_eq!((got["version"].clone(), got["spaces"][0]["name"].clone()), (json!(1), json!("one")));
    c.call(3, "doc.set", json!({"name": "nearshell.layout", "value": app("two", &core), "version": 1}));
    assert_eq!(c.call(4, "layout.get", json!({}))["result"]["spaces"][0]["name"], "two");
    // Another core's document is not this layout.
    c.call(5, "doc.set", json!({"name": "nearshell.layout", "value": app("three", "elsewhere"), "version": 2}));
    assert_eq!(c.call(6, "layout.get", json!({}))["result"]["spaces"][0]["name"], "two");

    // Meanwhile nothing changes it here, so it never parts ways with the app.
    let rename =
        json!({"operation": {"renameTab": {"tab": TAB, "name": "here"}}, "expected": [{"id": TAB, "generation": 1}]});
    let following = c.call(7, "layout.apply", json!({"edits": [rename]}));
    assert_eq!(following["error"]["data"]["kind"], "following", "{following}");
    assert_eq!(c.call(8, "layout.close", json!({"panes": [PANE]}))["error"]["data"]["kind"], "following");
    // The app takes it over only from a document it can take.
    assert_eq!(c.call(9, "layout.own", json!({}))["error"]["data"]["kind"], "incompatible");
    c.call(10, "doc.set", json!({"name": "nearshell.layout", "value": app("four", &core), "version": 3}));
    let owned = c.call(11, "layout.own", json!({}))["result"].clone();
    assert_eq!(owned["spaces"][0]["name"], "four");
    assert_eq!(c.call(12, "layout.own", json!({}))["result"]["version"], owned["version"]);
    assert_eq!(
        c.call(13, "layout.apply", json!({"edits": [rename]}))["result"]["spaces"][0]["tabs"][0]["name"],
        "here"
    );
    c.call(14, "doc.set", json!({"name": "nearshell.layout", "value": app("five", &core), "version": 4}));
    let kept = c.call(15, "layout.get", json!({}))["result"].clone();
    assert_eq!(
        (kept["spaces"][0]["name"].clone(), kept["spaces"][0]["tabs"][0]["name"].clone()),
        (json!("four"), json!("here"))
    );
}

#[test]
fn a_layout_shows_this_cores_terminals_only() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    // A run elsewhere is not this layout's: nothing starts.
    let edit =
        json!({"operation": {"newSpace": {"space": SPACE, "name": "work", "tab": TAB, "tabName": "", "pane": PANE}}});
    let elsewhere = c.call(1, "layout.create", json!({"edit": edit, "run": {"argv": ["sleep", "100"], "on": "box"}}));
    assert_eq!(elsewhere["error"]["data"]["kind"], "invalid_params", "{elsewhere}");
    assert!(live(&mut c).is_empty());
    let made = c.call(2, "layout.create", json!({"edit": edit, "run": {"argv": ["sleep", "100"]}}))["result"].clone();
    let here = made["spaces"][0]["tabs"][0]["root"].clone();
    let far = json!({"coreID": "0123456789abcdef0123456789abcdef", "address": "t1b", "createdMs": 7});
    // A layout file with another core's pane and close (none is ever written
    // so; the guard is on reading): both go when the core reads it.
    let file = layout_file(&s);
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    saved["spaces"][0]["tabs"][0]["root"] = json!({"id": BRANCH, "axis": "horizontal", "weights": [1, 1],
        "children": [here, {"id": SPLIT, "terminal": far, "children": [], "weights": []}]});
    saved["closing"] = json!([far]);
    std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
    s.restart();
    let mut c = Conn::new(&s);
    let read = c.call(3, "layout.get", json!({}))["result"].clone();
    assert_eq!(read["spaces"][0]["tabs"][0]["root"]["id"], here["id"], "{read}");
    assert_eq!(read["spaces"][0]["tabs"][0]["root"]["terminal"], here["terminal"]);
    // The app's document: its panes of another core are not taken either.
    let core = s.cli(&["server", "status"])["core"]["id"].as_str().unwrap().to_string();
    let following = Core::start();
    let mut f = Conn::new(&following);
    let core2 = following.cli(&["server", "status"])["core"]["id"].as_str().unwrap().to_string();
    assert_ne!(core, core2);
    let leaf = |id: &str, terminal: Value| json!({"id": id, "terminal": terminal, "children": [], "weights": []});
    let mine = json!({"coreID": core2, "address": "t1", "createdMs": 1});
    let app = json!({"schemaVersion": 1, "coreID": core2, "nextActor": 1, "intents": [], "actors": [], "unclassified": [],
        "spaces": [
            {"id": SPACE, "name": "mixed", "tabs": [{"id": TAB, "name": "", "generation": 1,
                "root": {"id": BRANCH, "axis": "vertical", "weights": [1, 1],
                    "children": [leaf(PANE, mine.clone()), leaf(SPLIT, far.clone())]}}]},
            {"id": SPACE2, "name": "far", "tabs": [{"id": TAB2, "name": "", "generation": 1, "root": leaf(PANE3, json!({"coreID": "0123456789abcdef0123456789abcdef", "address": "t2", "createdMs": 8}))}]}],
        "tombstones": [{"identity": far, "phase": "killing"}]});
    f.call(1, "doc.set", json!({"name": "nearshell.layout", "value": app, "version": 0}));
    let got = f.call(2, "layout.get", json!({}))["result"].clone();
    assert_eq!(got["spaces"].as_array().unwrap().len(), 1, "{got}");
    assert_eq!(got["spaces"][0]["tabs"][0]["root"]["terminal"], mine);
}

#[test]
fn closing_checks_what_the_caller_saw_and_ends_terminals_no_pane_shows() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let mut layout = Conn::new(&s);
    layout.call(1, "events.subscribe", json!({"layout": true, "docs": ["none"]}));
    let sleep = json!({"argv": ["sleep", "100"]});
    let edit =
        json!({"operation": {"newSpace": {"space": SPACE, "name": "work", "tab": TAB, "tabName": "", "pane": PANE}}});
    let made = c.call(1, "layout.create", json!({"edit": edit, "run": sleep}))["result"].clone();
    let version = made["version"].clone();
    layout.event(|m| m["params"]["data"]["version"] == version);

    // A terminal started outside the layout: subscribers hear the layout
    // changed (its terminals no pane shows), at the same version.
    c.call(2, "terminal.run", json!({"argv": ["sleep", "100"]}));
    let heard = layout.event(|m| m["params"]["type"] == "layout");
    assert_eq!(heard["params"]["data"]["version"], version);
    let loose = c.call(3, "layout.get", json!({}))["result"]["unplaced"][0].clone();
    assert_eq!(loose["address"], "t2");

    // A tab that changed since is not closed blind.
    let stale = c.call(4, "layout.close", json!({"tabs": [TAB], "expected": [{"id": TAB, "generation": 0}]}));
    assert_eq!(stale["error"]["data"]["kind"], "conflict", "{stale}");
    let closed = c.call(
        5,
        "layout.close",
        json!({"tabs": [TAB], "expected": [{"id": TAB, "generation": 1}], "terminals": [loose]}),
    )["result"]
        .clone();
    assert_eq!((closed["spaces"].clone(), closed["unplaced"].clone()), (json!([]), json!([])));
    soon("both terminals ended", || live(&mut c).iter().all(|t| t["state"] != "live").then_some(()));
    // Done already: closing again changes nothing.
    let again = c.call(6, "layout.close", json!({"tabs": [TAB], "terminals": [loose]}))["result"].clone();
    assert_eq!(again["version"], closed["version"]);
}

const SPLIT: &str = "00000000-0000-4000-8000-000000000004";
const BRANCH: &str = "00000000-0000-4000-8000-000000000005";
const TAB2: &str = "00000000-0000-4000-8000-000000000006";
const PANE3: &str = "00000000-0000-4000-8000-000000000007";
const SPACE2: &str = "00000000-0000-4000-8000-000000000008";

fn live(c: &mut Conn) -> Vec<Value> {
    c.call(90, "terminal.list", json!({}))["result"]["terminals"].as_array().unwrap().clone()
}

#[test]
fn creating_and_closing_panes_starts_and_ends_their_terminals() {
    let s = Core::start();
    let mut c = Conn::new(&s);
    let sleep = json!({"argv": ["sleep", "100"]});
    let edit =
        json!({"operation": {"newSpace": {"space": SPACE, "name": "work", "tab": TAB, "tabName": "", "pane": PANE}}});
    let made = c.call(1, "layout.create", json!({"edit": edit, "run": sleep}))["result"].clone();
    assert_eq!(made["spaces"][0]["tabs"][0]["root"]["terminal"]["address"], "t1");
    assert_eq!(live(&mut c)[0]["labels"]["nearshell.pane"], PANE);
    // A retry finds its pane: nothing more starts.
    assert_eq!(c.call(2, "layout.create", json!({"edit": edit, "run": sleep}))["result"]["version"], made["version"]);
    assert_eq!(live(&mut c).len(), 1);

    let split = |generation: u64| {
        json!({"operation": {"split": {"tab": TAB, "pane": PANE, "newPane": SPLIT, "axis": "horizontal", "branch": BRANCH}},
            "expected": [{"id": TAB, "generation": generation}]})
    };
    // A stale edit starts nothing.
    assert_eq!(
        c.call(3, "layout.create", json!({"edit": split(7), "run": sleep}))["error"]["data"]["kind"],
        "conflict"
    );
    assert_eq!(live(&mut c).len(), 1);
    let root =
        c.call(4, "layout.create", json!({"edit": split(1), "run": sleep}))["result"]["spaces"][0]["tabs"][0]["root"]
            .clone();
    assert_eq!(root["children"][1]["terminal"]["address"], "t2");

    // A terminal already started for a pane (its reply lost) is the one placed.
    c.call(5, "terminal.run", json!({"argv": ["sleep", "100"], "labels": {"nearshell.pane": PANE3}}));
    let tab = json!({"operation": {"newTab": {"space": SPACE, "tab": TAB2, "name": "", "pane": PANE3}}});
    let placed = c.call(6, "layout.create", json!({"edit": tab, "run": sleep}))["result"].clone();
    assert_eq!(placed["spaces"][0]["tabs"][1]["root"]["terminal"]["address"], "t3");
    assert_eq!(live(&mut c).len(), 3);

    // Closing a pane ends its terminal; ids already gone, or not of a pane, close nothing more.
    let closed =
        c.call(7, "layout.close", json!({"panes": [SPLIT, "00000000-0000-4000-8000-0000000000ff", BRANCH]}))["result"]
            .clone();
    assert_eq!(closed["spaces"][0]["tabs"][0]["root"]["id"], PANE);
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
    // A whole Space goes with its terminals.
    assert_eq!(c.call(10, "layout.close", json!({"spaces": [SPACE]}))["result"]["spaces"], json!([]));
    while !(gone(&mut c, "t1") && gone(&mut c, "t3")) {
        assert!(std::time::Instant::now() < deadline, "t1 and t3 never went");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn until(c: &mut Conn, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let layout = c.call(80, "layout.get", json!({}))["result"].clone();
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
    let edit =
        json!({"operation": {"newSpace": {"space": SPACE, "name": "", "tab": TAB, "tabName": "", "pane": PANE}}});
    // A folder outside home is named by its path's end (Unix: the root, "/").
    let (cwd, name) = if cfg!(windows) { (r"C:\Windows", "Windows") } else { ("/", "/") };
    c.call(1, "layout.create", json!({"edit": edit, "run": {"argv": ["sleep", "100"], "cwd": cwd}}));
    // An automatic name follows the first terminal's folder.
    until(&mut c, "named after its folder", |l| l["spaces"][0]["name"] == name);
    // A helper started from it joins its tab.
    c.call(2, "terminal.run", json!({"argv": ["sleep", "100"], "parent": "t1"}));
    let joined = until(&mut c, "the helper joined", |l| {
        l["spaces"][0]["tabs"][0]["root"]["children"][1]["terminal"]["address"] == "t2"
    });
    assert_eq!(joined["unplaced"], json!([]));
    // A terminal of its own is left for a person to place.
    c.call(3, "terminal.run", json!({"argv": ["sleep", "100"], "no_parent": true}));
    until(&mut c, "an unplaced terminal", |l| l["unplaced"][0]["address"] == "t3");
    // A pane whose terminal ended goes.
    c.call(4, "terminal.kill", json!({"terminal": "t2"}));
    until(&mut c, "the ended pane went", |l| l["spaces"][0]["tabs"][0]["root"]["terminal"]["address"] == "t1");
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
    late.call(1, "layout.get", json!({}));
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
fn a_space_a_device_took_over_takes_typing_and_size_from_it_alone() {
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let s = Core::start();
    s.cli(&["run", "--bg", "cat"]);
    let mut phone = Framed::new(&s.socket(), Some(DEVICE));
    let identity = phone.call("layout.get", json!({}))["result"]["unplaced"][0].clone();
    let t = identity["address"].as_str().unwrap().to_string();
    // A Space a device creates is that device's.
    let placed = phone.call("layout.apply", json!({"edits": [new_space(&identity)]}))["result"].clone();
    assert_eq!(placed["owners"], json!({SPACE: DEVICE}));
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
    // Space, counts without attaching again; the device's typing no longer does.
    let back = mac.call("layout.takeover", json!({"space": SPACE}))["result"].clone();
    assert_eq!(back["owners"], json!({}));
    assert!(back["version"].as_u64() > placed["version"].as_u64(), "clients hear of it");
    soon("this machine's size", || (size() == (101, 31)).then_some(()));
    phone.resize(on_phone, 92, 22);
    phone.send(on_phone, herdr_core::wire::DATA, b"late-phone\r");
    mac.send(on_mac, herdr_core::wire::DATA, b"typed-later\r");
    soon("this machine's typing", || screen().contains("typed-later").then_some(()));
    assert!(!screen().contains("late-phone"));
    assert_eq!(size(), (101, 31));

    // A device that may no longer connect loses what it took over; only
    // this machine's user says so.
    assert_eq!(phone.call("layout.takeover", json!({"space": SPACE}))["result"]["owners"], json!({SPACE: DEVICE}));
    let denied = phone.call("layout.release", json!({"device": DEVICE}));
    assert_eq!(denied["error"]["data"]["kind"], "denied");
    assert_eq!(mac.call("layout.release", json!({"device": DEVICE}))["result"]["owners"], json!({}));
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
    let unplaced = phone.call("layout.get", json!({}))["result"]["unplaced"].clone();
    let addresses: Vec<&str> = unplaced.as_array().unwrap().iter().map(|i| i["address"].as_str().unwrap()).collect();
    assert_eq!(addresses.len(), 20, "{unplaced}");
    assert!(addresses.contains(&"t10") && !addresses.contains(&"t1a"), "{addresses:?}");
    let identity = unplaced.as_array().unwrap().iter().find(|i| i["address"] == "t1b").unwrap().clone();
    let placed = phone.call("layout.apply", json!({"edits": [new_space(&identity)]}))["result"].clone();
    assert_eq!(placed["owners"], json!({SPACE: DEVICE}));
    assert_eq!(placed["spaces"][0]["tabs"][0]["root"]["terminal"], identity);
    assert_eq!(placed["unplaced"].as_array().unwrap().len(), 19);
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
    let identity = phone.call("layout.get", json!({}))["result"]["unplaced"][0].clone();
    let t = identity["address"].as_str().unwrap().to_string();
    phone.call("layout.apply", json!({"edits": [new_space(&identity)]}));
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
    let identity = phone.call("layout.get", json!({}))["result"]["unplaced"][0].clone();
    let placed = phone.call("layout.apply", json!({"edits": [new_space(&identity)]}))["result"].clone();
    assert_eq!(placed["owners"], json!({SPACE: DEVICE}));
    let mut layout = Conn::new(&s);
    layout.call(1, "events.subscribe", json!({"layout": true, "docs": ["none"]}));

    // The layout can no longer be written.
    let saved = layout_file(&s);
    let blocked = saved.with_extension("tmp");
    std::fs::create_dir(&blocked).unwrap();
    let before = std::fs::read(&saved).unwrap();
    let mut mac = Conn::new(&s);
    let back = mac.call(1, "layout.takeover", json!({"space": SPACE}))["result"].clone();
    assert_eq!(back["owners"], json!({}));
    let version = back["version"].as_u64().unwrap();
    assert!(version > placed["version"].as_u64().unwrap(), "{back}");
    layout.event(|m| m["params"]["type"] == "layout" && m["params"]["data"]["version"] == version);
    assert_eq!(std::fs::read(&saved).unwrap(), before, "nothing was saved");
    assert_eq!(mac.call(2, "layout.get", json!({}))["result"]["version"].as_u64(), Some(version));

    // Saved again, the next change is newer than what clients heard.
    std::fs::remove_dir(&blocked).unwrap();
    let taken = phone.call("layout.takeover", json!({"space": SPACE}))["result"].clone();
    assert!(taken["version"].as_u64().unwrap() > version, "{taken}");
    let file: Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
    assert_eq!(file["version"], taken["version"]);
}

/// The layout file of the core under test.
fn layout_file(s: &Core) -> PathBuf {
    fn find(dir: &std::path::Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|n| n == "layout.json") {
                return Some(path);
            }
            if entry.file_type().ok()?.is_dir()
                && let Some(found) = find(&path)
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
    find(&root).expect("the core saved its layout")
}

fn soon(what: &str, f: impl FnMut() -> Option<()>) {
    let mut f = f;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while f().is_none() {
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[test]
fn spaces_tabs_and_panes_from_the_command_line() {
    let s = Core::start();
    let started = s.cli(&["space", "new", "--name", "work", "sleep", "100"]);
    assert_eq!(started["spaces"][0]["name"], "work");
    let first = started["spaces"][0]["tabs"][0]["root"]["terminal"]["address"].as_str().unwrap().to_string();
    // Panes by their terminal's address; the new one runs beside it.
    let split = s.cli(&["pane", "split", &first, "sleep", "100"]);
    let root = &split["spaces"][0]["tabs"][0]["root"];
    assert_eq!(root["axis"], "horizontal");
    let second = root["children"][1]["terminal"]["address"].as_str().unwrap().to_string();
    s.cli(&["pane", "rename", &second, "logs"]);
    let swapped = s.cli(&["pane", "swap", "logs", &first]);
    assert_eq!(swapped["spaces"][0]["tabs"][0]["root"]["children"][0]["displayName"], "logs");
    let zoomed = s.cli(&["pane", "zoom", "logs"]);
    assert!(zoomed["spaces"][0]["tabs"][0]["zoom"].is_string());
    s.cli(&["pane", "zoom", "logs", "--off"]);
    // Spaces and tabs by name or the start of their id.
    let space_id = started["spaces"][0]["id"].as_str().unwrap()[..8].to_string();
    s.cli(&["space", "rename", &space_id, "home"]);
    let tabbed = s.cli(&["tab", "new", "home", "--name", "more", "sleep", "100"]);
    assert_eq!(tabbed["spaces"][0]["tabs"][1]["name"], "more");
    let other = s.cli(&["space", "new", "--name", "other", "sleep", "100"]);
    let moved = s.cli(&["space", "mv", "other", "--before", "home"]);
    assert_eq!(moved["spaces"][0]["name"], "other");
    assert!(moved["version"].as_u64() > other["version"].as_u64());
    let fewer = s.cli(&["tab", "rm", "more"]);
    assert_eq!(fewer["spaces"][1]["tabs"].as_array().unwrap().len(), 1);
    let one = s.cli(&["pane", "rm", "logs"]);
    assert!(one["spaces"][1]["tabs"][0]["root"]["terminal"]["address"] == first.as_str());
    assert_eq!(s.cli(&["takeover", "home"])["owners"], json!({}));
    let gone = s.cli(&["space", "rm", "other"]);
    assert_eq!(gone["spaces"].as_array().unwrap().len(), 1);
    // A name that is not there says so.
    let missing = s.command().args(["--json", "space", "rm", "nowhere"]).output().unwrap();
    let error: Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert_eq!(error["error"]["kind"], "not_found");
}
