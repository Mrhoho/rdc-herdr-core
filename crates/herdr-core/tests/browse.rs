//! file.list, file.resolve and file.stream: looking around a machine's files.

mod common;

use common::framed::{Framed, Viewer};
use common::*;
use herdr_core::wire;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn dir(s: &Session, name: &str) -> PathBuf {
    let dir = s.root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn kind_of(reply: &Value) -> &str {
    reply["error"]["data"]["kind"].as_str().unwrap_or_else(|| panic!("not an error: {reply}"))
}

fn open(c: &mut Framed, path: &Path, more: Value) -> Value {
    let mut params = json!({"path": path});
    params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    c.call("file.stream", params)
}

fn channel(reply: &Value) -> u32 {
    reply["result"]["channel"].as_u64().unwrap_or_else(|| panic!("no stream: {reply}")) as u32
}

/// The stream's bytes and its end, credited as they come.
fn drain(c: &mut Framed, channel: u32) -> (Vec<u8>, Value) {
    let mut bytes = Vec::new();
    loop {
        let (ch, kind, payload) =
            c.stash.pop_front().or_else(|| c.read(Duration::from_secs(10))).expect("the stream goes on or ends");
        if ch != channel {
            continue;
        }
        if kind == wire::CLOSE {
            return (bytes, serde_json::from_slice(&payload).unwrap_or(Value::Null));
        }
        bytes.extend(&payload);
        c.send(channel, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
    }
}

/// What comes on `channel` without any credit given.
fn uncredited(c: &mut Framed, channel: u32) -> usize {
    let mut n = 0;
    while let Some((ch, kind, payload)) = c.stash.pop_front().or_else(|| c.read(Duration::from_millis(300))) {
        n += if ch == channel && kind == wire::DATA { payload.len() } else { 0 };
    }
    n
}

fn noise(len: usize) -> Vec<u8> {
    (0..len as u64).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

#[test]
fn a_folder_lists_in_pages_with_its_folders_first() {
    let s = Session::new();
    let d = dir(&s, "d");
    for i in 0..450 {
        std::fs::write(d.join(format!("f{i}.txt")), "x".repeat(i)).unwrap();
    }
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join(".dot"), "").unwrap();
    let mut c = Framed::open(&s);
    let hello = c.call("hello", json!({}));
    assert!(hello["result"]["features"].as_array().unwrap().contains(&json!("files")), "{hello}");
    let (mut names, mut after) = (Vec::new(), Value::Null);
    let mut pages = 0;
    loop {
        let r = c.call("file.list", json!({"path": d, "after": after}))["result"].clone();
        assert_eq!((&r["path"], &r["parent"], &r["truncated"]), (&json!(d), &json!(s.root), &json!(false)));
        for e in r["entries"].as_array().unwrap() {
            assert!(e["modified_ms"].as_u64().unwrap() > 1_600_000_000_000, "{e}");
            if let Some(n) = e["name"].as_str().unwrap().strip_prefix('f') {
                assert_eq!(
                    (e["kind"].as_str(), &e["size"]),
                    (Some("file"), &json!(n.trim_end_matches(".txt").parse::<u64>().unwrap()))
                );
            }
            names.push(e["name"].as_str().unwrap().to_string());
        }
        pages += 1;
        after = r["next"].clone();
        if after.is_null() {
            break;
        }
    }
    let want: Vec<String> = std::iter::once("sub".into()).chain((0..450).map(|i| format!("f{i}.txt"))).collect();
    assert_eq!((names, pages), (want, 3));
    let all = c.call("file.list", json!({"path": d, "hidden": true, "limit": 2}));
    assert_eq!(all["result"]["entries"][1]["name"], ".dot", "{all}");

    let relative = c.call("file.list", json!({"path": "sub/..", "cwd": d, "limit": 1}));
    assert_eq!(std::fs::canonicalize(relative["result"]["path"].as_str().unwrap()).unwrap(), d.canonicalize().unwrap());
    let top = c.call("file.list", json!({}))["result"].clone();
    assert!(top["parent"].is_null() && !top["entries"].as_array().unwrap().is_empty(), "{top}");
    assert_eq!(c.call("file.list", json!({"path": "~"}))["result"]["path"], json!(s.root));
    for (params, kind) in [
        (json!({"path": d.join("f1.txt")}), "not_directory"),
        (json!({"path": d.join("none")}), "not_found"),
        (json!({"path": d, "after": "?"}), "invalid_params"),
        (json!({"path": d, "on": "box"}), "invalid_params"),
        (json!({"path": "a\0b"}), "invalid_params"),
    ] {
        let reply = c.call("file.list", params);
        assert_eq!(kind_of(&reply), kind, "{reply}");
        assert!(!reply.to_string().contains("f1.txt") && !reply.to_string().contains("none"), "names it: {reply}");
    }
    // What a person sees, from the folder they are in.
    let ls = s.cmd().current_dir(&d).args(["file", "ls", "--limit", "2"]).output().unwrap();
    let ls: Value = serde_json::from_slice(&ls.stdout).unwrap();
    assert_eq!((&ls["entries"][0]["name"], &ls["entries"][1]["name"]), (&json!("sub"), &json!("f0.txt")));
    let stat = s.cmd().current_dir(&d).args(["file", "stat", "f3.txt", "none"]).output().unwrap();
    let stat: Value = serde_json::from_slice(&stat.stdout).unwrap();
    assert_eq!((&stat["found"][0]["size"], &stat["found"][1]["status"]), (&json!(3), &json!("missing")), "{stat}");
}

#[cfg(unix)]
#[test]
fn links_pipes_and_what_may_not_be_read_all_have_an_answer() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let s = Session::new();
    let mut c = Framed::open(&s);
    let d = dir(&s, "d");
    std::fs::create_dir(d.join("real")).unwrap();
    std::fs::write(d.join("real/file"), "four").unwrap();
    symlink("real", d.join("to dir")).unwrap();
    symlink("real/file", d.join("to file")).unwrap();
    symlink("nowhere", d.join("dangling")).unwrap();
    symlink("loop", d.join("loop")).unwrap();
    symlink("/dev/null", d.join("off")).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(d.join("pipe")).status().unwrap().success());
    let _socket = std::os::unix::net::UnixListener::bind(d.join("sock")).unwrap();
    let shut = d.join("shut");
    std::fs::create_dir(&shut).unwrap();
    std::fs::write(d.join("secret"), "x").unwrap();
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o0)).unwrap();
    std::fs::set_permissions(d.join("secret"), std::fs::Permissions::from_mode(0o0)).unwrap();
    let r = c.call("file.list", json!({"path": d}))["result"].clone();
    let seen: Vec<_> = r["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["name"].as_str().unwrap(), e["kind"].as_str().unwrap(), e["target"].as_str(), e["size"].as_u64()))
        .collect();
    assert_eq!(
        seen,
        [
            ("real", "dir", None, None),
            ("shut", "dir", None, None),
            ("to dir", "link", Some("dir"), None),
            ("dangling", "link", Some("broken"), None),
            ("loop", "link", Some("broken"), None),
            ("off", "link", None, None),
            ("pipe", "other", None, None),
            ("secret", "file", None, Some(1)),
            ("sock", "other", None, None),
            ("to file", "link", Some("file"), Some(4)),
        ]
    );
    // `..` after a link is where the link leads, as for any program.
    let up = c.call("file.list", json!({"path": d.join("to dir/../real")}));
    assert_eq!(up["result"]["entries"][0]["name"], "file", "{up}");

    let root = unsafe { libc_geteuid() } == 0; // may read anything (a container)
    for (name, kind) in [
        ("pipe", "not_regular"),
        ("sock", "not_regular"),
        ("real", "not_regular"),
        ("dangling", "not_found"),
        ("loop", "io"),
        ("secret", "permission_denied"),
        ("shut/x", "permission_denied"),
    ] {
        if !(root && kind == "permission_denied") {
            assert_eq!(kind_of(&open(&mut c, &d.join(name), json!({}))), kind, "{name}");
        }
    }
    assert_eq!(kind_of(&open(&mut c, Path::new("/dev/zero"), json!({}))), "not_regular");
    if !root {
        assert_eq!(kind_of(&c.call("file.list", json!({"path": shut}))), "permission_denied");
        let found = c.call("file.resolve", json!({"candidates": ["shut/x", "secret"], "cwd": d}));
        assert_eq!(found["result"]["found"][0]["status"], "denied", "{found}");
        assert_eq!(found["result"]["found"][1]["status"], "found", "{found}");
    }
    let r = open(&mut c, &d.join("to file"), json!({}));
    assert_eq!(drain(&mut c, channel(&r)).0, b"four", "through a link");
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "geteuid"]
    fn libc_geteuid() -> u32;
}

/// Linux: macOS's own disks take only Unicode names.
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_not_text_leads_back_to_its_file() {
    use std::os::unix::ffi::OsStrExt;
    let s = Session::new();
    let d = dir(&s, "d");
    let odd = d.join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
    std::fs::create_dir(&odd).unwrap();
    std::fs::write(odd.join("in it"), "found").unwrap();
    let mut c = Framed::open(&s);
    let r = c.call("file.list", json!({"path": d}))["result"].clone();
    assert_eq!(r["entries"][0]["name"], "caf\u{fffd}");
    let r = c.call("file.list", json!({"path_raw": r["entries"][0]["path_raw"]}))["result"].clone();
    assert_eq!((&r["parent"], &r["parent_raw"]), (&json!(d), &Value::Null), "{r}");
    assert!(r["path_raw"].is_string(), "{r}");
    let file = r["entries"][0]["path_raw"].clone();
    // A terminal that works there leads to its files as well.
    let t = run(&s, &["bash", "-c", &format!("cd '{}'/caf*; exec sleep 300", d.display())]);
    wait_until("it to work there", || get(&s, &t)["foreground"]["name"] == "sleep");
    let found = c.call("file.resolve", json!({"terminal": t, "candidates": ["in it"]}))["result"]["found"][0].clone();
    assert_eq!(found["path_raw"], file, "{found}");
    let r = c.call("file.stream", json!({"path_raw": file}));
    assert_eq!(drain(&mut c, channel(&r)).0, b"found");
}

/// Files in /proc say they are empty and are not.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_does_not_say_its_size_is_read_to_its_end() {
    let s = Session::new();
    let mut c = Framed::open(&s);
    let r = open(&mut c, Path::new("/proc/version"), json!({}));
    assert!(r["result"]["size"].is_null(), "{r}");
    let (bytes, end) = drain(&mut c, channel(&r));
    assert_eq!(bytes, std::fs::read("/proc/version").unwrap());
    assert_eq!(end, json!({"reason": "done", "bytes": bytes.len()}));
    // And some in /sys that they are longer than they are.
    let long = Path::new("/sys/kernel/mm/transparent_hugepage/enabled");
    if long.exists() {
        let r = open(&mut c, long, json!({}));
        let (bytes, end) = drain(&mut c, channel(&r));
        assert_eq!(bytes, std::fs::read(long).unwrap());
        assert!(r["result"]["size"].as_u64().unwrap() > bytes.len() as u64, "{r}");
        assert_eq!(end, json!({"reason": "done", "bytes": bytes.len()}));
    }
}

#[cfg(unix)]
#[test]
fn a_terminals_texts_are_looked_for_where_it_works() {
    let s = Session::new();
    let d = dir(&s, "work").canonicalize().unwrap();
    std::fs::create_dir(d.join("sub")).unwrap();
    std::fs::write(d.join("top.rs"), "12345").unwrap();
    std::fs::write(d.join("sub/low.rs"), "1").unwrap();
    // The program in front works in sub; the shell it was started from stays.
    let body = format!("set -m; cd '{}'; (cd sub && exec sleep 300)", d.display());
    let t = run(&s, &["bash", "-c", &body]);
    wait_until("the program in front", || get(&s, &t)["foreground"]["cwd"].as_str() == d.join("sub").to_str());
    let mut c = Framed::open(&s);
    let texts = ["low.rs", "./top.rs", "../top.rs", ".", "no.rs", "/dev/null", "/usr/../dev/null", "/net/host/x", "~"];
    let r = c.call("file.resolve", json!({"terminal": t, "candidates": texts}))["result"].clone();
    assert_eq!(r["folders"], json!([d.join("sub"), d]), "{r}");
    let found =
        |i: usize| (r["found"][i]["status"].as_str().unwrap(), r["found"][i]["path"].as_str().map(PathBuf::from));
    assert_eq!(found(0), ("found", Some(d.join("sub/low.rs"))));
    assert_eq!(found(1), ("found", Some(d.join("top.rs"))));
    assert_eq!(r["found"][1]["size"], 5);
    assert_eq!(found(2), ("found", Some(d.join("top.rs"))));
    assert_eq!((found(3), &r["found"][3]["kind"]), (("found", Some(d.join("sub"))), &json!("dir")));
    for (i, text) in texts.iter().enumerate().take(8).skip(4) {
        assert_eq!(found(i), ("missing", None), "{text}");
    }
    assert_eq!(found(8).0, "found");
    assert_eq!(kind_of(&c.call("file.resolve", json!({"terminal": "t999", "candidates": ["x"]}))), "not_found");
    assert_eq!(kind_of(&c.call("file.resolve", json!({"candidates": vec!["x"; 65]}))), "invalid_params");
}

#[test]
fn a_stream_gives_the_bytes_asked_for_as_fast_as_they_are_taken() {
    let s = Session::new();
    let d = dir(&s, "d");
    let (file, whole) = (d.join("unmistakable-name.bin"), noise(1_000_000));
    std::fs::write(&file, &whole).unwrap();
    let mut c = Framed::open(&s);
    let r = open(&mut c, &file, json!({}));
    assert_eq!(r["result"]["size"], 1_000_000);
    let stamp = r["result"]["stamp"].clone();
    let (bytes, end) = drain(&mut c, channel(&r));
    assert!(bytes == whole);
    assert_eq!(end, json!({"reason": "done", "bytes": 1_000_000}));

    // It stops at its window, and goes on with credit.
    let r = open(&mut c, &file, json!({"window": 10_000, "from": 5, "to": 200_005, "stamp": stamp}));
    let ch = channel(&r);
    assert_eq!(uncredited(&mut c, ch), 10_000);
    c.send(ch, wire::CREDIT, &1000u32.to_le_bytes());
    assert_eq!(uncredited(&mut c, ch), 1000);
    c.send(ch, wire::CREDIT, &(1u32 << 20).to_le_bytes());
    let (bytes, end) = drain(&mut c, ch);
    assert!(bytes == whole[11_005..200_005]);
    assert_eq!(end, json!({"reason": "done", "bytes": 200_000}));
    let r = open(&mut c, &file, json!({"window": 0, "from": 1_000_000}));
    assert_eq!(drain(&mut c, channel(&r)), (Vec::new(), json!({"reason": "done", "bytes": 0})));

    assert_eq!(kind_of(&open(&mut c, &file, json!({"from": 1_000_001}))), "invalid_params");
    assert_eq!(kind_of(&open(&mut c, &file, json!({"from": 5, "to": 4}))), "invalid_params");
    std::fs::write(d.join("empty"), "").unwrap();
    let r = open(&mut c, &d.join("empty"), json!({}));
    assert_eq!(r["result"]["size"], 0);
    assert_eq!(drain(&mut c, channel(&r)).1, json!({"reason": "done", "bytes": 0}));
    let mut plain = s.connect();
    assert_eq!(kind_of(&plain.call(1, "file.stream", json!({"path": file}))), "needs_framed");

    // Nothing the core keeps or logs names it.
    let mut folders = vec![s.root.clone()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().map(Result::unwrap).filter(|e| e.path() != d) {
            match entry.file_type().unwrap() {
                t if t.is_dir() => folders.push(entry.path()),
                t if t.is_file() => {
                    let kept = std::fs::read(entry.path()).unwrap_or_default();
                    assert!(!String::from_utf8_lossy(&kept).contains("unmistakable-name"), "{:?}", entry.path());
                }
                _ => {}
            }
        }
    }
}

#[test]
fn a_file_that_changes_is_said_to_have_changed() {
    let s = Session::new();
    let d = dir(&s, "d");
    let file = d.join("f");
    let mut c = Framed::open(&s);
    let hold = |c: &mut Framed| {
        std::fs::write(&file, noise(600_000)).unwrap();
        let r = open(c, &file, json!({"window": 1000}));
        (channel(&r), r["result"]["stamp"].clone(), uncredited(c, channel(&r)))
    };
    // Shorter in the middle: what is left, then `changed`.
    let (ch, _, _) = hold(&mut c);
    std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(300_000).unwrap();
    c.send(ch, wire::CREDIT, &(1u32 << 30).to_le_bytes());
    let (bytes, end) = drain(&mut c, ch);
    assert_eq!((bytes.len(), end), (299_000, json!({"reason": "changed", "bytes": 300_000})));
    // Longer: only what it was, then `changed`.
    let (ch, stamp, _) = hold(&mut c);
    std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"more").unwrap();
    c.send(ch, wire::CREDIT, &(1u32 << 30).to_le_bytes());
    let (bytes, end) = drain(&mut c, ch);
    assert_eq!((bytes.len(), end), (599_000, json!({"reason": "changed", "bytes": 600_000})));
    assert_eq!(kind_of(&open(&mut c, &file, json!({"from": 10, "stamp": stamp}))), "changed");
    // Another file under its name: the one it opened, whole.
    #[cfg(unix)]
    {
        let (ch, stamp, _) = hold(&mut c);
        std::fs::write(d.join("new"), noise(600_000)).unwrap();
        std::fs::rename(d.join("new"), &file).unwrap();
        c.send(ch, wire::CREDIT, &(1u32 << 30).to_le_bytes());
        assert_eq!(drain(&mut c, ch).1, json!({"reason": "done", "bytes": 600_000}));
        assert_eq!(kind_of(&open(&mut c, &file, json!({"stamp": stamp}))), "changed");
    }
}

/// The core's open files under `d`.
#[cfg(unix)]
fn held(s: &Session, d: &Path) -> usize {
    let pid = s.json(&["server", "status"])["pid"].to_string();
    let d = d.canonicalize().unwrap();
    if let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
        return fds
            .filter(|fd| std::fs::read_link(fd.as_ref().unwrap().path()).is_ok_and(|to| to.starts_with(&d)))
            .count();
    }
    let lsof = std::process::Command::new("lsof").args(["-n", "-P", "-Fn", "-p", &pid]).output().unwrap();
    String::from_utf8_lossy(&lsof.stdout).lines().filter(|l| l[1..].starts_with(d.to_str().unwrap())).count()
}

#[cfg(unix)]
#[test]
fn closing_a_stream_or_its_connection_lets_the_file_go() {
    let s = Session::new();
    let d = dir(&s, "d");
    std::fs::write(d.join("f"), noise(3_000_000)).unwrap();
    let mut c = Framed::open(&s);
    let streams: Vec<u32> = (0..4).map(|_| channel(&open(&mut c, &d.join("f"), json!({})))).collect();
    assert_eq!(kind_of(&open(&mut c, &d.join("f"), json!({}))), "busy");
    assert_eq!(held(&s, &d), 4);
    c.send(streams[3], wire::CLOSE, b"");
    wait_until("the closed one's file", || held(&s, &d) == 3);
    let again = channel(&open(&mut c, &d.join("f"), json!({"window": 100})));
    // Another connection has places of its own.
    let mut other = Framed::open(&s);
    let r = open(&mut other, &d.join("f"), json!({}));
    assert_eq!(drain(&mut other, channel(&r)).0.len(), 3_000_000);
    c.send(again, wire::CLOSE, b"");
    // Without an id nobody could learn its channel: it takes no place.
    for _ in 0..4 {
        let call = json!({"jsonrpc": "2.0", "method": "file.stream", "params": {"path": d.join("f")}});
        c.send(0, wire::DATA, call.to_string().as_bytes());
    }
    channel(&open(&mut c, &d.join("f"), json!({"window": 100})));
    assert_eq!(held(&s, &d), 4);
    drop(c);
    wait_until("the files of a connection that went", || held(&s, &d) == 0);
    for _ in 0..40 {
        let r = open(&mut other, &d.join("f"), json!({"to": 10}));
        assert_eq!(drain(&mut other, channel(&r)).0.len(), 10, "places come back");
    }
}

#[test]
fn a_terminal_goes_on_beside_streams_that_stall_or_run() {
    let s = Session::new();
    let d = dir(&s, "d");
    let file = d.join("f");
    std::fs::write(&file, noise(64 << 20)).unwrap();
    let t = run(&s, &["cat"]);
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
    // One that never credits, on the viewer's own connection.
    let stalled = channel(&open(&mut v.conn, &file, json!({"window": 50_000})));
    v.typed(b"beside-stalled\n");
    v.shows("beside-stalled");
    // One that runs at full speed on another connection, as a client would open it.
    let mut other = Framed::open(&s);
    let r = open(&mut other, &file, json!({"window": 262_144}));
    let reader = std::thread::spawn(move || drain(&mut other, channel(&r)).0.len());
    let mut echoes = Vec::new();
    for i in 0..20 {
        let started = std::time::Instant::now();
        v.typed(format!("beside-{i}-\n").as_bytes());
        v.shows(&format!("beside-{i}-"));
        echoes.push(started.elapsed());
    }
    echoes.sort();
    assert!(echoes[10] < Duration::from_millis(if slow_runner() { 1000 } else { 200 }), "{echoes:?}");
    println!("echo beside a stream: median {:?}, slowest {:?}", echoes[10], echoes[19]);
    assert_eq!(reader.join().unwrap(), 64 << 20);
    v.conn.send(stalled, wire::CLOSE, b"");
}

#[test]
fn a_new_size_is_painted_beside_a_stream_on_the_same_connection() {
    let s = Session::new();
    let file = dir(&s, "d").join("f");
    std::fs::write(&file, noise(64 << 20)).unwrap();
    let t = run(&s, &["cat"]);
    let mut typist = Viewer::attach(&s, &t, 80, 24, json!({}));
    let mut c = Framed::open(&s);
    let watching = json!({"terminal": t, "cols": 80, "rows": 24, "observe": true, "resize_notifications": true});
    let watched = channel(&c.call("terminal.attach", watching));
    c.stash.clear();
    // Taken steadily, with credit always there: the writer never runs dry.
    let streamed = channel(&open(&mut c, &file, json!({"window": 4 << 20})));
    let (mut taken, mut asked, mut resized, mut painted) = (0, None, None, None);
    while painted.is_none() {
        let (ch, kind, payload) = c.stash.pop_front().or_else(|| c.read(Duration::from_secs(10))).expect("a frame");
        match (ch == streamed, kind) {
            (true, wire::CLOSE) => panic!("the stream ended first: asked {asked:?}, resized {resized:?}"),
            (true, _) => {
                taken += payload.len();
                c.send(streamed, wire::CREDIT, &(payload.len() as u32).to_le_bytes());
                std::thread::sleep(Duration::from_millis(1));
                if asked.is_none() && taken > 8 << 20 {
                    typist.conn.send(typist.channel, wire::RESIZE, &[90, 0, 30, 0]);
                    asked = Some(taken);
                }
            }
            (false, wire::RESIZE) if ch == watched && asked.is_some() => resized = Some(taken),
            (false, wire::DATA) if ch == watched && resized.is_some() => painted = Some(taken),
            _ => {}
        }
    }
    assert!(painted.unwrap() < asked.unwrap() + (24 << 20), "asked at {asked:?}, painted at {painted:?}");
}
