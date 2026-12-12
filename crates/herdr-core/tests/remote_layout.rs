//! The layout with panes on a machine (`--features nearshell-test`, Linux):
//! a hub dialing a real far core over the fake ssh.
#![cfg(all(target_os = "linux", feature = "nearshell-test", not(feature = "managed")))]
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

#[path = "common/guardian.rs"]
#[allow(dead_code)] // Its stop modes are for other builds.
mod guardian;
#[path = "common/remote.rs"]
mod remote;
use remote::{NHC, World, eventually, value};
#[path = "common/declared.rs"]
mod declared;
use declared::Framed;

const SPACE: &str = "00000000-0000-4000-8000-000000000001";
const TAB: &str = "00000000-0000-4000-8000-000000000002";
const PANE: &str = "00000000-0000-4000-8000-000000000003";
const SPLIT: &str = "00000000-0000-4000-8000-000000000004";
const BRANCH: &str = "00000000-0000-4000-8000-000000000005";
const OTHER: &str = "00000000-0000-4000-8000-000000000006";
const OTHER_PANE: &str = "00000000-0000-4000-8000-000000000007";

/// The far core asked directly, not through the hub.
fn far(w: &World, args: &[&str]) -> Value {
    let out = Command::new(w.far_bin())
        .arg("--json")
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &w.far_home)
        .env("NEARSHELL_HC_TEST_ROOT", &w.far_root)
        .output()
        .unwrap();
    if out.status.success() {
        serde_json::from_slice(&out.stdout).unwrap()
    } else {
        serde_json::from_slice(&out.stderr).unwrap()
    }
}

fn layout(w: &World) -> Value {
    w.rpc("layout.get", json!({})).unwrap()
}

#[test]
fn a_machines_panes_outlast_its_outages_and_close_once_it_is_back() {
    let w = World::new(Path::new(NHC));
    w.place(Path::new(NHC));
    w.rpc("machine.add", json!({"target": "far"})).unwrap();
    let id = eventually("synced", || Some(w.view("far")).filter(|m| m["synced"] == true))["id"].clone();
    let sleep = json!({"argv": ["sleep", "100"], "on": "far"});
    let space =
        json!({"operation": {"newSpace": {"space": SPACE, "name": "work", "tab": TAB, "tabName": "", "pane": PANE}}});
    let made = w.rpc("layout.create", json!({"edit": space, "run": sleep})).unwrap();
    assert_eq!(made["spaces"][0]["tabs"][0]["root"]["terminal"]["coreID"], id);
    let split = json!({"operation": {"split": {"tab": TAB, "pane": PANE, "newPane": SPLIT, "axis": "vertical", "branch": BRANCH}},
        "expected": [{"id": TAB, "generation": 1}]});
    let both = w.rpc("layout.create", json!({"edit": split, "run": sleep})).unwrap();
    let second =
        both["spaces"][0]["tabs"][0]["root"]["children"][1]["terminal"]["address"].as_str().unwrap().to_string();
    assert_eq!(far(&w, &["get", &second])["labels"]["nearshell.pane"], SPLIT);

    // The machine drops off (its core restarts; the hub cannot dial back).
    let ssh = w.dir.join("ssh");
    let script = std::fs::read_to_string(&ssh).unwrap();
    std::fs::write(&ssh, script.replace("far) login", "far) exit 255; login")).unwrap();
    value(
        Command::new(w.far_bin())
            .args(["--json", "server", "restart"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &w.far_home)
            .env("NEARSHELL_HC_TEST_ROOT", &w.far_root)
            .output()
            .unwrap(),
    );
    eventually("not synced", || Some(w.view("far")).filter(|m| m["synced"] == false));
    // Its panes stay while nothing is known there.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(layout(&w)["spaces"], both["spaces"]);
    // Nothing starts there for a new pane while its terminals are unknown.
    let tab = json!({"operation": {"newTab": {"space": SPACE, "tab": OTHER, "name": "", "pane": OTHER_PANE}}});
    let refused = w.rpc("layout.create", json!({"edit": tab, "run": sleep})).unwrap_err();
    assert_eq!(refused.kind, "unavailable");
    assert_eq!(far(&w, &["ls"])["terminals"].as_array().unwrap().len(), 2);
    // A pane closed meanwhile leaves at once; its terminal ends once the machine is back.
    let closed = w.rpc("layout.close", json!({"panes": [SPLIT]})).unwrap();
    assert_eq!(closed["spaces"][0]["tabs"][0]["root"]["id"], PANE);
    assert_eq!(far(&w, &["get", &second])["state"], "live");
    std::fs::write(&ssh, script).unwrap();
    w.rpc("machine.connect", json!({"machine": "far"})).unwrap();
    eventually("synced again", || Some(w.view("far")).filter(|m| m["synced"] == true));
    eventually("the closed pane's terminal ended", || {
        (far(&w, &["get", &second])["error"]["kind"] == "not_found").then_some(())
    });
    assert_eq!(layout(&w)["spaces"], closed["spaces"]);
}

const DEVICE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_DEVICE: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

#[test]
fn a_device_types_into_a_machines_terminal_only_while_its_space_is_the_devices() {
    let w = World::new(Path::new(NHC));
    w.place(Path::new(NHC));
    w.rpc("machine.add", json!({"target": "far"})).unwrap();
    eventually("synced", || Some(w.view("far")).filter(|m| m["synced"] == true));
    let socket = w.hub.join("run/c.sock");
    let mut phone = Framed::new(&socket, Some(DEVICE));
    let space =
        json!({"operation": {"newSpace": {"space": SPACE, "name": "work", "tab": TAB, "tabName": "", "pane": PANE}}});
    let made =
        phone.call("layout.create", json!({"edit": space, "run": {"argv": ["cat"], "on": "far"}}))["result"].clone();
    assert_eq!(made["owners"], json!({SPACE: DEVICE}), "{made}");
    let there = made["spaces"][0]["tabs"][0]["root"]["terminal"]["address"].as_str().unwrap().to_string();
    let t = format!("far/{there}");
    let size = || {
        let got = far(&w, &["get", &there]);
        (got["cols"].as_u64().unwrap(), got["rows"].as_u64().unwrap())
    };
    let screen = || far(&w, &["read", &there])["text"].as_str().unwrap_or_default().to_string();
    let before = size();
    assert_ne!(before, (101, 31));

    // This machine's user watches from the hub: its size and typing stay here.
    let mut mac = Framed::new(&socket, None);
    let on_mac = mac.attach(&t, 101, 31);
    mac.send(on_mac, herdr_core::wire::DATA, b"typed-on-mac\r");
    let mut other = Framed::new(&socket, Some(OTHER_DEVICE));
    let refused = other.call("terminal.keys", json!({"terminal": t, "keys": ["a"]}));
    assert_eq!(refused["error"]["data"]["kind"], "not_owner", "{refused}");
    let unknown = other.call("terminal.keys", json!({"terminal": "far/nosuch", "keys": ["a"]}));
    assert_eq!(unknown["error"]["data"]["kind"], "unavailable", "{unknown}");
    let mut phone_view = Framed::new(&socket, Some(DEVICE));
    let on_phone = phone_view.attach(&t, 91, 21);
    eventually("the device's size", || (size() == (91, 21)).then_some(()));
    phone_view.send(on_phone, herdr_core::wire::DATA, b"typed-on-phone\r");
    eventually("the device's typing", || screen().contains("typed-on-phone").then_some(()));
    assert!(!screen().contains("typed-on-mac"));
    // The device's viewer goes: this machine's, still not the owner's, does not size it.
    drop(phone_view);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(size(), (91, 21));

    // Taken back: the size this machine's viewer asked for goes there, no new attach.
    assert_eq!(mac.call("layout.takeover", json!({"space": SPACE}))["result"]["owners"], json!({}));
    eventually("this machine's size", || (size() == (101, 31)).then_some(()));
    let on_phone = phone.attach(&t, 92, 22);
    phone.send(on_phone, herdr_core::wire::DATA, b"late-phone\r");
    mac.send(on_mac, herdr_core::wire::DATA, b"typed-later\r");
    eventually("this machine's typing", || screen().contains("typed-later").then_some(()));
    assert!(!screen().contains("late-phone"));
    assert_eq!(size(), (101, 31));
    // Back and forth, nobody resizing: each owner's own size.
    phone.call("layout.takeover", json!({"space": SPACE}));
    eventually("the device's size again", || (size() == (92, 22)).then_some(()));
    mac.call("layout.takeover", json!({"space": SPACE}));
    eventually("this machine's size again", || (size() == (101, 31)).then_some(()));
    // Quick resizes by the owner, another watching: the last one stays.
    for cols in 102..110 {
        mac.resize(on_mac, cols, 33);
    }
    eventually("the last size", || (size() == (109, 33)).then_some(()));
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(size(), (109, 33));
    }

    // The device takes it back without viewing it: nobody left may size it,
    // and an observer leaving hands nothing over.
    drop(phone);
    other.attach_with(&t, 50, 12, json!({"observe": true}));
    let mut phone = Framed::new(&socket, Some(DEVICE));
    phone.call("layout.takeover", json!({"space": SPACE}));
    drop(other);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(size(), (109, 33));
    mac.resize(on_mac, 70, 18);
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(size(), (109, 33));
}
