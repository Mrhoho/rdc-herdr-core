//! A watch connection: what it may call, what the list tells it, and that
//! reading leaves its device as far away as it was.

use super::*;
use serde_json::json;
use std::path::PathBuf;

const DEVICE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
/// Every method a watch connection is not refused. Spelled out here as well:
/// opening another is a change to this test too.
const OPEN: [&str; 5] = ["hello", "notify.read", "notify.apply", "notify.subscribe", "layout.get"];

struct World {
    core: Arc<Core>,
    root: PathBuf,
}

impl World {
    fn new() -> World {
        let root = std::env::temp_dir().join(format!("hc-watch-{}", platform::random_hex()));
        let paths = crate::paths::Paths {
            state: root.join("state"),
            config: root.join("config.toml"),
            socket: root.join("run/core.sock"),
            holder_socket: root.join("run/core.holder.sock"),
        };
        paths.create_dirs().unwrap();
        let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
        World { core, root }
    }

    /// A connection that declared `DEVICE`, watching only or not.
    async fn declared(&self, watch: bool) -> api::Plain {
        let plain = api::Plain::default();
        let declare = json!({"device": DEVICE, "role": "admin", "watch": watch});
        let reply = self.ask(&plain, "connection.declare", declare).await;
        assert!(reply["result"].is_object(), "{reply}");
        plain
    }

    async fn ask(&self, plain: &api::Plain, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
        let handled = handle(&self.core, None, Some(plain), request.as_bytes()).await;
        plain.answered.store(true, std::sync::atomic::Ordering::Relaxed);
        handled.reply.expect("a reply")
    }

    /// A request with no `id`, as one is sent that wants no answer: what
    /// is answered all the same.
    async fn tell(&self, plain: &api::Plain, method: &str, params: Value) -> Option<Value> {
        let request = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
        handle(&self.core, None, Some(plain), request.as_bytes()).await.reply
    }

    /// A live terminal with facts of every kind on its record.
    fn terminal(&self) -> u32 {
        let mut st = self.core.lock();
        let new = crate::terminals::NewTerminal {
            name: Some("worker".into()),
            argv: vec!["hidden-program".into(), "--token=hidden".into()],
            cwd: "/start".into(),
            labels: [("nearshell.displayName", "Shown"), ("nearshell.owner", "hidden"), ("hidden.key", "hidden")]
                .map(|(k, v)| (k.into(), v.into()))
                .into(),
            ..Default::default()
        };
        let id = st.reg.create(new, 7).unwrap();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        t.title = "hidden title".into();
        t.pid = Some(42);
        t.foreground = Some(crate::foreground::Foreground {
            pid: 42,
            name: "hidden-name".into(),
            argv: vec!["hidden-agent".into()],
            cwd: "/work/repo/src".into(),
            agent: Some("hidden-agent".into()),
            instance: Some("42@hidden".into()),
        });
        t.project = Some(crate::project::Project {
            root: "/work/repo".into(),
            branch: Some("main".into()),
            commit: None,
            worktree: None,
        });
        id
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn kind(reply: &Value) -> &str {
    reply["error"]["data"]["kind"].as_str().unwrap_or("")
}

fn keys(value: &Value) -> Vec<&str> {
    value.as_object().unwrap().keys().map(String::as_str).collect()
}

#[tokio::test]
async fn a_watch_takes_no_seat_and_a_full_declaration_does() {
    let w = World::new();
    let watch = w.declared(true).await;
    {
        let _seated = api::Seated(&w.core, &watch);
        assert_eq!(w.core.lock().owners.seats(), 0, "a watch takes no seat");
        let full = w.declared(false).await;
        let _full_seated = api::Seated(&w.core, &full);
        assert_eq!(w.core.lock().owners.seats(), 1);
    }
    assert_eq!(w.core.lock().owners.seats(), 0, "a seat ends with its connection");
}

#[tokio::test]
async fn a_watch_is_refused_every_method_but_notifications_and_the_list() {
    let w = World::new();
    let id = w.terminal();
    let before = json!(w.core.lock().reg.terminals[&id]);
    let watch = w.declared(true).await;
    assert!(api::METHOD_NAMES.len() > 40 && OPEN.iter().all(|open| api::METHOD_NAMES.contains(open)));
    let unlisted = ["$/orphaned", "layout.own", "terminal.nonsense", ""];
    for method in api::METHOD_NAMES.iter().chain(&unlisted) {
        let reply = w.ask(&watch, method, json!({})).await;
        assert_eq!(kind(&reply) != "watch_only", OPEN.contains(method), "{method}: {reply}");
    }
    // Asked as a client would ask, of a terminal that is there: each kind of
    // call that reaches what a terminal shows or takes, or changes anything.
    let t = json!("t1");
    for (method, params) in [
        ("terminal.get", json!({"terminal": t})),
        ("terminal.list", json!({"all": true})),
        ("events.subscribe", json!({})),
        ("events.subscribe", json!({"layout": true})),
        ("terminal.read", json!({"terminal": t})),
        ("terminal.history.open", json!({"terminal": t})),
        ("terminal.attach", json!({"terminal": t, "cols": 80, "rows": 24})),
        ("terminal.wait", json!({"terminal": t, "until": "exit"})),
        ("terminal.send", json!({"terminal": t, "text": "x"})),
        ("terminal.keys", json!({"terminal": t, "keys": ["a"]})),
        ("terminal.interrupt", json!({"terminal": t})),
        ("terminal.put", json!({"terminal": t, "data": "eA=="})),
        ("terminal.run", json!({"argv": ["sh"]})),
        ("terminal.kill", json!({"terminal": t})),
        ("terminal.rm", json!({"terminal": t})),
        ("terminal.keep", json!({"terminal": t, "keep": true})),
        ("terminal.label", json!({"terminal": t, "labels": {"a": "b"}})),
        ("machine.exec", json!({"argv": ["true"]})),
        ("machine.list", json!({})),
        ("file.read", json!({"path": "/etc/hosts"})),
        ("file.write", json!({"path": "/tmp/x", "data": ""})),
        ("file.list", json!({"path": "/"})),
        ("file.resolve", json!({"candidates": ["/"]})),
        ("file.stream", json!({"path": "/etc/hosts"})),
        ("git.status", json!({"path": "/"})),
        ("git.diff", json!({"path": "/", "file": "x"})),
        ("doc.get", json!({"name": "x"})),
        ("doc.set", json!({"name": "x", "value": {}})),
        ("layout.apply", json!({"edits": [{"operation": {"renameItem": {"item": "i", "name": "n"}}}]})),
        ("layout.create", json!({"edit": {}})),
        ("layout.takeover", json!({"item": "i"})),
        ("layout.presence", json!({"foreground": true})),
        ("layout.release", json!({"device": DEVICE})),
        ("layout.close", json!({"items": ["i"]})),
        ("server.status", json!({})),
        ("server.stop", json!({})),
        ("templates.list", json!({})),
        ("rpc.discover", json!({})),
    ] {
        let reply = w.ask(&watch, method, params).await;
        assert_eq!(kind(&reply), "watch_only", "{method}: {reply}");
    }
    assert_eq!(json!(w.core.lock().reg.terminals[&id]), before, "nothing reached the terminal");
    assert_eq!(w.core.lock().owners.seats(), 0);
    // The same call from a connection that declared without watching is let in.
    let full = w.declared(false).await;
    assert_eq!(w.ask(&full, "terminal.get", json!({"terminal": t})).await["result"]["address"], t);
}

#[tokio::test]
async fn a_watch_that_asks_for_no_answer_is_refused_all_the_same() {
    let w = World::new();
    let id = w.terminal();
    let watch = w.declared(true).await;
    let list = json!({"items": true, "terminals": true});
    let record = || json!(w.core.lock().reg.terminals.get(&id));
    let before = (record(), w.ask(&watch, "layout.get", list.clone()).await["result"].clone());
    let t = json!("t1");
    let label = json!({"terminal": t, "labels": {"nearshell.displayName": "Changed"}});
    let calls = [
        ("terminal.label", label.clone()),
        ("terminal.keep", json!({"terminal": t, "keep": true})),
        ("terminal.send", json!({"terminal": t, "text": "x"})),
        ("terminal.kill", json!({"terminal": t})),
        ("terminal.rm", json!({"terminal": t, "force": true})),
        ("layout.create", json!({"edit": {"name": "made"}})),
        ("layout.apply", json!({"edits": [{"operation": {"renameItem": {"item": "i", "name": "n"}}}]})),
        ("server.stop", json!({})),
    ];
    for (method, params) in calls {
        assert_eq!(w.tell(&watch, method, params).await, None, "{method}: no answer was asked for");
        let now = (record(), w.ask(&watch, "layout.get", list.clone()).await["result"].clone());
        assert_eq!(now, before, "{method}");
    }
    // The same from a connection that declared without watching is carried out.
    let full = w.declared(false).await;
    assert_eq!(w.tell(&full, "terminal.label", label).await, None);
    assert_eq!(record()["labels"]["nearshell.displayName"], "Changed");
}

#[tokio::test]
async fn the_list_tells_a_watch_names_folders_and_projects_and_nothing_else() {
    let w = World::new();
    w.terminal();
    let watch = w.declared(true).await;
    let reply = w.ask(&watch, "layout.get", json!({"items": true, "terminals": true})).await;
    let listed = json!([{
        "address": "t1",
        "created_ms": 7,
        "state": "live",
        "name": "worker",
        "labels": {"nearshell.displayName": "Shown"},
        "cwd": "/start",
        "foreground": {"cwd": "/work/repo/src"},
        "project": {"root": "/work/repo", "branch": "main"},
    }]);
    assert_eq!(reply["result"]["terminals"], listed, "{reply}");
    assert_eq!(keys(&reply["result"]), ["background", "caller", "items", "list", "owners", "terminals", "version"]);
    assert_eq!(reply["result"]["caller"], DEVICE);
    assert_eq!(reply["result"]["list"], w.core.notify.mark().list);
    assert!(!reply.to_string().contains("hidden"), "{reply}");
    // What the record has and a list does not show stays out, whoever asks.
    let own = w.ask(&api::Plain::default(), "layout.get", json!({"items": true, "terminals": true})).await;
    assert_eq!(own["result"]["terminals"], listed);

    // Not asked for, not given: the answer older clients know.
    for plain in [watch, api::Plain::default()] {
        let reply = w.ask(&plain, "layout.get", json!({"items": true})).await;
        let mut known = keys(&reply["result"]);
        known.retain(|key| *key != "caller");
        assert_eq!(known, ["background", "items", "owners", "version"], "{reply}");
    }
    // Whatever it names, the call is answered here and goes to no other machine.
    let elsewhere = json!({"items": true, "terminals": true, "on": "box", "terminal": "box/t1"});
    assert!(matches!(crate::remote::route(&w.core, "layout.get", &elsewhere), Ok(None)));
    // A finished terminal: no folder in front, the project it had.
    w.core.lock().reg.finish(1, Some(0), None, "exited", 9);
    let reply = w.ask(&w.declared(true).await, "layout.get", json!({"items": true, "terminals": true})).await;
    let finished = &reply["result"]["terminals"][0];
    assert_eq!((&finished["state"], finished.get("foreground")), (&json!("finished"), None), "{reply}");
    assert_eq!(finished["project"]["root"], "/work/repo");
}

#[tokio::test]
async fn reading_as_a_watch_leaves_its_device_as_far_away_as_it_was() {
    let w = World::new();
    w.terminal();
    // The device owns an item and left: its time away is running.
    let away = {
        let mut st = w.core.lock();
        st.owners.take("item", Some(DEVICE), 100);
        (format!("{:?}", st.owners), st.owners.next_expiry())
    };
    assert!(away.1.is_some(), "away since it took the item: {away:?}");
    let watch = w.declared(true).await;
    let _seated = api::Seated(&w.core, &watch);
    for _ in 0..3 {
        let list = w.ask(&watch, "layout.get", json!({"items": true, "terminals": true})).await;
        assert_eq!(list["result"]["owners"], json!({"item": DEVICE}), "{list}");
        assert!(w.ask(&watch, "notify.read", json!({})).await["result"].is_object());
    }
    let st = w.core.lock();
    assert_eq!((format!("{:?}", st.owners), st.owners.next_expiry()), away, "no seat, and no sign of its device");
    assert_eq!(st.owners.seats(), 0);
}

#[tokio::test]
async fn the_list_count_moves_with_what_a_list_shows_and_with_nothing_else() {
    let w = World::new();
    let id = w.terminal();
    let core = &w.core;
    let count = || core.notify.mark().list;
    let mut at = count();
    let mut moved = |what: &str, expected: bool| {
        let now = count();
        assert_eq!(now > at, expected, "{what}: {at} then {now}");
        at = now;
    };
    for (event, shown) in [
        ("created", true),
        ("labels", true),
        ("project", true),
        ("restarted", true),
        ("lost", true),
        ("status", false),
        ("title", false),
        ("turn", false),
        ("size", false),
        ("keep", false),
        ("foreground", false),
    ] {
        core.emit(&mut core.lock(), event, id, json!({}));
        moved(event, shown);
    }
    core.deliver(&mut core.lock(), "created", "box/t1", json!({}), &json!({}), None);
    moved("another machine's terminal", false);
    core.layout_event(&mut core.lock(), 3);
    moved("the layout", true);

    // What runs in front: its folder is in the list, the rest of it is not.
    let front = |pid: i32, cwd: &str| {
        let front = core.lock().reg.terminals[&id].foreground.clone().unwrap();
        Some(crate::foreground::Foreground { pid, cwd: cwd.into(), ..front })
    };
    core.sampled(id, front(42, "/work/repo/src"), false, Some(42));
    moved("the same sample", false);
    core.sampled(id, front(43, "/work/repo/src"), false, Some(42));
    moved("another program in the same folder", false);
    core.sampled(id, front(43, "/work/other"), false, Some(42));
    moved("another folder", true);
    core.sampled(id, None, false, Some(42));
    moved("nothing in front", true);

    core.lock().reg.finish(id, Some(0), None, "exited", 9);
    for event in ["finished", "removed"] {
        core.emit(&mut core.lock(), event, id, json!({}));
        moved(event, true);
    }
}
