use super::*;
use serde_json::json;
use std::path::PathBuf;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        let dir = std::env::temp_dir().join(format!("nc-layout-{}", crate::platform::random_hex()));
        std::fs::create_dir(&dir).unwrap();
        Dir(dir)
    }
    fn write(&self, name: &str, value: &Value) {
        std::fs::write(self.0.join(name), serde_json::to_vec(value).unwrap()).unwrap();
    }
    fn bytes(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.0.join(name)).unwrap()
    }
    fn has(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }
    /// A start, no app document, `live` running.
    fn start(&self, live: &[Seen]) -> Layout {
        let layout = load(&self.0, "c", (&Value::Null, 0), live).expect("a list");
        assert_eq!(layout.doc.validate(), Ok(()));
        layout
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}
fn terminal(n: u64) -> Identity {
    Identity { core_id: "c".into(), address: format!("t{n}"), created_ms: n }
}
fn tab(n: u64) -> Value {
    json!({"id": uuid(1000 + n), "name": "", "generation": 3,
        "root": {"id": uuid(n), "terminal": terminal(n), "children": [], "weights": []}})
}
/// Two Spaces, three tabs, one close not finished.
fn old() -> Value {
    json!({"version": 7, "owned": true, "followed": 0, "closing": [terminal(9)], "spaces": [
        {"id": uuid(200), "name": "work", "tabs": [tab(1), tab(2)]},
        {"id": uuid(201), "name": "app", "automaticName": true, "tabs": [tab(3)]}]})
}
fn addresses(l: &Layout) -> Vec<&str> {
    l.doc.identities().into_iter().map(|i| i.address.as_str()).collect()
}
/// Live, started by the app; `pane`: for that one.
fn labelled(n: u64, pane: Option<String>) -> Seen {
    Seen { pane, app: true, ..loose(n, None) }
}
/// Live, started by `parent` or by hand.
fn loose(n: u64, parent: Option<&str>) -> Seen {
    let parent = parent.map(String::from);
    Seen { identity: terminal(n), live: true, parent, cwd: None, pane: None, app: false }
}

#[test]
fn an_older_cores_layout_is_converted_once_and_kept() {
    let d = Dir::new();
    d.write(OLD_FILE, &old());
    let before = d.bytes(OLD_FILE);
    let first = d.start(&[]);
    assert_eq!(
        (first.version, addresses(&first), first.closing.clone()),
        (8, vec!["t1", "t2", "t3"], vec![terminal(9)])
    );
    let items: Vec<_> = first.doc.items.iter().map(|i| (i.id.clone(), i.name.as_str(), i.generation)).collect();
    assert_eq!(items, [(uuid(1001), "work", 3), (uuid(1002), "work 2", 3), (uuid(1003), "app", 3)]);
    assert_eq!(first.doc.items[2].was_space, Some(uuid(201)));
    let written = d.bytes(FILE);
    assert_eq!(d.start(&[]), first, "read again, not converted again");
    assert_eq!((d.bytes(FILE), d.bytes(OLD_FILE)), (written, before));
}

#[test]
fn a_conversion_that_was_stopped_or_not_written_is_done_again_the_same() {
    let d = Dir::new();
    d.write(OLD_FILE, &old());
    // Stopped while writing: only a part of the temporary file is there.
    std::fs::write(d.0.join("items.tmp"), b"{\"version\": 8, \"ite").unwrap();
    let first = d.start(&[]);
    // No room to write (here: the temporary file's name is a folder).
    std::fs::remove_file(d.0.join(FILE)).unwrap();
    std::fs::create_dir(d.0.join("items.tmp")).unwrap();
    assert_eq!(d.start(&[]), first);
    assert!(!d.has(FILE));
    std::fs::remove_dir(d.0.join("items.tmp")).unwrap();
    assert_eq!(d.start(&[]), first);
    assert!(d.has(FILE));
}

#[test]
fn nothing_to_read_is_an_empty_list() {
    let d = Dir::new();
    assert_eq!(d.start(&[labelled(1, None)]), Layout::default());
    assert!(!d.has(FILE));
}

#[test]
fn a_layout_that_still_followed_the_app_takes_its_document_a_last_time() {
    let app = |core: &str| {
        json!({"schemaVersion": 1, "coreID": core, "spaces": [{"id": uuid(202), "name": "new", "tabs": [tab(4)]}],
        "tombstones": [{"identity": terminal(5), "phase": "killing"}, {"identity": terminal(6), "phase": "removing"},
            {"identity": terminal(7), "phase": "orphaned"}]})
    };
    let mut following = old();
    following["owned"] = false.into();
    following["followed"] = 2.into();
    for (core, version, shown) in [("c", 3, "t4"), ("c", 2, "t1"), ("other", 3, "t1")] {
        let d = Dir::new();
        d.write(OLD_FILE, &following);
        let got = load(&d.0, "c", (&app(core), version), &[]).unwrap();
        assert_eq!(addresses(&got)[0], shown, "{core} {version}");
        // Then it is this core's: a later document changes nothing.
        assert_eq!(load(&d.0, "c", (&app("c"), 9), &[]).unwrap(), got);
    }
    // A core that never had a layout file.
    let d = Dir::new();
    let got = load(&d.0, "c", (&app("c"), 1), &[]).unwrap();
    assert_eq!((addresses(&got), got.closing.clone()), (vec!["t4"], vec![terminal(5), terminal(6)]));
}

#[test]
fn an_unreadable_file_is_set_aside_and_the_list_made_from_the_live_terminals() {
    let live =
        || [labelled(1, Some(uuid(1))), labelled(2, None), labelled(3, Some(uuid(1))), labelled(4, Some("x".into()))];
    let damaged: Vec<Vec<u8>> = vec![
        b"{\"version\": 8, \"items\": [".to_vec(),
        Vec::new(),
        vec![0; 512],
        // Readable, but against the rules.
        serde_json::to_vec(&json!({"version": 8, "items": [{"id": "x", "name": "", "generation": 1,
            "root": {"id": uuid(1), "terminal": terminal(1)}}]}))
        .unwrap(),
    ];
    for bytes in damaged {
        let d = Dir::new();
        d.write(OLD_FILE, &old());
        std::fs::write(d.0.join(FILE), &bytes).unwrap();
        let got = d.start(&live());
        // Not the old layout: it is from before the update.
        assert_eq!(addresses(&got), ["t1", "t2", "t3", "t4"]);
        assert_eq!(got.doc.items[0].root.id, uuid(1), "the pane it was started for");
        assert!(got.doc.items.iter().all(|i| i.automatic_name));
        assert_eq!(d.bytes(BAD_FILE), bytes);
        assert_eq!(d.start(&[]), got, "kept");
    }
}

#[test]
fn an_unreadable_file_that_cannot_be_replaced_stays_and_gives_the_same_list_again() {
    let d = Dir::new();
    d.write(OLD_FILE, &old());
    std::fs::write(d.0.join(FILE), b"broken").unwrap();
    std::fs::create_dir(d.0.join("items.tmp")).unwrap();
    let first = d.start(&[labelled(1, None)]);
    assert_eq!(d.bytes(FILE), b"broken");
    assert_eq!(d.start(&[labelled(1, None)]), first);
}

#[test]
fn an_older_layout_that_cannot_be_read_or_converted_is_left_there() {
    let mut against_rules = old();
    against_rules["spaces"][0]["tabs"][0]["generation"] = 0.into();
    for bytes in [b"broken".to_vec(), serde_json::to_vec(&against_rules).unwrap()] {
        let d = Dir::new();
        std::fs::write(d.0.join(OLD_FILE), &bytes).unwrap();
        let got = d.start(&[labelled(2, None)]);
        assert_eq!(addresses(&got), ["t2"]);
        assert_eq!(d.bytes(OLD_FILE), bytes);
        assert_eq!(d.start(&[]), got);
    }
}

#[test]
fn what_an_older_core_put_back_for_a_while_added_comes_in_too() {
    let d = Dir::new();
    d.write(OLD_FILE, &old());
    let mut mine = d.start(&[]);
    // Since the conversion: t1 renamed, t2 closing, t8 new.
    mine.doc.items[0].name = "renamed".into();
    mine.doc.items.remove(1);
    mine.closing = vec![terminal(2)];
    alone(&mut mine.doc, &terminal(8), None);
    d.write(FILE, &serde_json::to_value(&mine).unwrap());
    // The older core ran: a new tab (t5), t2 still used, and in t1's tab a
    // split (t6), t1's own helper (t7) and one put there by hand (t10), whose
    // parent (t11) is in the background.
    let mut theirs = old();
    theirs["version"] = 20.into();
    theirs["spaces"][1]["tabs"].as_array_mut().unwrap().push(tab(5));
    let children: Vec<Value> = [1, 6, 7, 10].map(|n| tab(n)["root"].clone()).into();
    theirs["spaces"][0]["tabs"][0]["root"] =
        json!({"id": uuid(50), "axis": "vertical", "weights": [1, 1, 1, 1], "children": children});
    d.write(OLD_FILE, &theirs);
    let live = [
        labelled(1, Some(uuid(1))),
        Seen { parent: Some("t1".into()), ..labelled(6, Some(uuid(6))) },
        loose(7, Some("t1")),
        loose(10, Some("t11")),
        loose(11, None),
    ];
    let got = d.start(&live);
    // The helper is beside its parent again, the others stand alone.
    assert_eq!(addresses(&got), ["t1", "t7", "t3", "t8", "t2", "t5", "t6", "t10"]);
    assert_eq!((got.doc.items.len(), got.doc.items[0].root.children.len()), (7, 2));
    assert_eq!((got.doc.items[0].name.as_str(), got.converted), ("renamed", Some(20)));
    assert_eq!(got.closing, vec![terminal(9)]);
    assert!(got.version > 20);
    assert_eq!(d.start(&[]), got, "once");
}

#[test]
fn a_converted_list_over_the_edit_bound_is_kept_whole() {
    let d = Dir::new();
    let core = "c".repeat(100);
    let tabs: Vec<Value> = (1..=256)
        .map(|n| {
            let mut t = tab(n);
            t["root"]["terminal"]["coreID"] = core.clone().into();
            t["root"]["displayName"] = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}".repeat(29).into();
            t["root"]["terminal"]["address"] = "t1".into();
            t
        })
        .collect();
    d.write(OLD_FILE, &json!({"version": 1, "owned": true, "spaces": [{"id": uuid(999), "name": "s", "tabs": tabs}]}));
    let got = load(&d.0, &core, (&Value::Null, 0), &[]).unwrap();
    assert_eq!((got.doc.items.len(), Layout::fits(&got.doc)), (256, Err(Error::Capacity)));
    assert_eq!(load(&d.0, &core, (&Value::Null, 0), &[]).unwrap(), got);
}

#[test]
fn a_list_made_again_leaves_out_what_was_being_closed_and_what_no_one_listed() {
    let d = Dir::new();
    d.write(OLD_FILE, &old());
    d.write(FILE, &json!("broken"));
    let got = d.start(&[labelled(1, None), loose(2, Some("t1")), labelled(9, None)]);
    assert_eq!((addresses(&got), got.closing.clone()), (vec!["t1"], vec![terminal(9)]));
}

#[test]
fn another_cores_terminals_never_get_into_the_list() {
    let mut mixed = old();
    mixed["spaces"][0]["tabs"][0]["root"]["terminal"]["coreID"] = "other".into();
    mixed["closing"][0]["coreID"] = "other".into();
    let d = Dir::new();
    d.write(OLD_FILE, &mixed);
    let got = d.start(&[]);
    assert_eq!((addresses(&got), got.closing.len()), (vec!["t2", "t3"], 0));
    let saved: Layout = serde_json::from_slice(&d.bytes(FILE)).unwrap();
    assert_eq!(saved, got);
}

#[test]
fn whatever_stands_in_the_files_place_the_core_can_write_again() {
    let d = Dir::new();
    d.write(OLD_FILE, &json!({"version": u64::MAX, "owned": true, "spaces": []}));
    assert_eq!(d.start(&[]).version, u64::MAX);
    std::fs::remove_file(d.0.join(FILE)).unwrap();
    std::fs::create_dir(d.0.join(FILE)).unwrap();
    let got = d.start(&[labelled(1, None)]);
    assert_eq!(addresses(&got), ["t1"]);
    assert_eq!(d.start(&[]), got, "written");
}

/// The last copy of a list no one can read yet is never written over.
#[test]
fn a_bad_file_is_replaced_only_once_it_has_another_name() {
    let d = Dir::new();
    std::fs::write(d.0.join(FILE), b"broken").unwrap();
    let block = |name: &str| std::fs::create_dir_all(d.0.join(name).join("x")).unwrap();
    block(BAD_FILE);
    block(BAD_FILE_TOO);
    assert_eq!(load(&d.0, "c", (&Value::Null, 0), &[labelled(1, None)]), None);
    assert_eq!(d.bytes(FILE), b"broken");
    // One name is enough.
    std::fs::remove_dir_all(d.0.join(BAD_FILE_TOO)).unwrap();
    assert_eq!(addresses(&d.start(&[labelled(1, None)])), ["t1"]);
    assert_eq!(d.bytes(BAD_FILE_TOO), b"broken");
}

/// A file the system does not give just now (here: a link to itself) is not
/// a damaged one.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_just_now_is_neither_replaced_nor_given_up() {
    for name in [FILE, OLD_FILE] {
        let d = Dir::new();
        d.write(OLD_FILE, &old());
        let good = if name == FILE { d.start(&[]) } else { Layout::default() };
        let (path, away) = (d.0.join(name), d.0.join("away"));
        std::fs::rename(&path, &away).unwrap();
        std::os::unix::fs::symlink(&path, &path).unwrap();
        assert_eq!(load(&d.0, "c", (&Value::Null, 0), &[labelled(1, None)]), None, "{name}");
        assert!(!d.has(BAD_FILE) && std::fs::read_link(&path).is_ok() && (name == FILE || !d.has(FILE)), "{name}");
        // Readable before the last try: as if nothing had been.
        let back = std::thread::spawn({
            let (path, away) = (path.clone(), away.clone());
            move || {
                std::thread::sleep(std::time::Duration::from_millis(WAIT * 3 / 2));
                std::fs::rename(&away, &path).unwrap();
            }
        });
        let got = d.start(&[]);
        back.join().unwrap();
        assert_eq!(addresses(&got), ["t1", "t2", "t3"]);
        assert!(name == OLD_FILE || got == good);
    }
}
