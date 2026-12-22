use super::convert::{Space, items};
use super::edit::*;
use super::model::*;
use serde::Deserialize;
use std::collections::HashSet;

/// Outcomes of Nearshell's Swift layout engine on fixed cases
/// (`TerminalCoreItemEditTests` in the app writes them).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    before: Vec<Item>,
    background: Vec<Background>,
    op: Op,
    result: String,
    /// Only when applied.
    after: Option<Vec<Item>>,
    background_after: Option<Vec<Background>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Op {
    Edit(Box<Edit>),
    Close(Vec<Identity>),
}

#[test]
fn edits_match_the_swift_engine() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("testdata/item-edits.json")).unwrap();
    assert!(cases.len() >= 54);
    for case in cases {
        let before = Document { items: case.before };
        let mut doc = before.clone();
        doc.validate().unwrap_or_else(|e| panic!("{}: fixture document invalid: {e:?}", case.name));
        let mut background = case.background.clone();
        let result = match &case.op {
            Op::Edit(edit) => match edit.apply(&mut doc, &mut background) {
                Ok(Ok(())) => "applied",
                Ok(Err(Conflict)) => "conflict",
                Err(Error::Invalid) => "invalid",
                Err(Error::Capacity) => "capacity",
            },
            Op::Close(ids) => {
                let gone: HashSet<&Identity> = ids.iter().collect();
                doc.close(&gone).unwrap();
                background.retain(|u| !gone.contains(&u.identity));
                "applied"
            }
        };
        assert_eq!(result, case.result, "{}", case.name);
        assert_eq!(doc.items, case.after.unwrap_or(before.items), "{}", case.name);
        assert_eq!(background, case.background_after.unwrap_or(case.background), "{}", case.name);
        let back: Document = serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(back, doc, "{}", case.name);
    }
}

/// The same for an older core's layout (`TerminalCoreItemConversionTests`).
#[test]
fn spaces_convert_as_the_app_shows_them() {
    #[derive(Deserialize)]
    struct Case {
        name: String,
        spaces: serde_json::Value,
        result: String,
        items: Option<serde_json::Value>,
    }
    let cases: Vec<Case> = serde_json::from_str(include_str!("testdata/item-conversion.json")).unwrap();
    assert!(cases.len() >= 39);
    for case in cases {
        let converted = serde_json::from_value::<Vec<Space>>(case.spaces).map_err(|_| Error::Invalid).and_then(items);
        match case.result.as_str() {
            "converted" => {
                // Weights are numbers here and may be whole ones there.
                let want: Vec<Item> = serde_json::from_value(case.items.unwrap()).unwrap();
                assert_eq!(converted.unwrap().items, want, "{}", case.name);
            }
            "capacity" => assert_eq!(converted, Err(Error::Capacity), "{}", case.name),
            _ => assert_eq!(converted, Err(Error::Invalid), "{}", case.name),
        }
    }
}

#[test]
fn a_retried_creation_finds_what_it_made() {
    let terminal = |n: u64| Identity { core_id: "c".into(), address: format!("t{n}"), created_ms: n };
    let uuid = |n: u64| format!("00000000-0000-4000-8000-{n:012}");
    let new = Edit {
        operation: Operation::NewItem { item: uuid(1), name: "w".into(), pane: uuid(2), identity: terminal(1) },
        expected: vec![],
        insert_after: None,
        move_before: None,
        automatic_name: None,
        zoom_new_pane: None,
    };
    let split = Edit {
        operation: Operation::Split {
            item: uuid(1),
            pane: uuid(2),
            new_pane: uuid(3),
            identity: terminal(2),
            axis: Axis::Vertical,
            branch: uuid(4),
        },
        expected: vec![Expected { id: uuid(1), generation: 1 }],
        ..new.clone()
    };
    let detach = Edit {
        operation: Operation::Detach { source: uuid(1), pane: uuid(3), item: uuid(5), name: String::new() },
        expected: vec![Expected { id: uuid(1), generation: 2 }],
        ..new.clone()
    };
    let mut doc = Document::default();
    let mut pool: Vec<Background> =
        [1, 2].map(|n| Background { identity: terminal(n), effect: None }).into_iter().collect();
    for edit in [new, split, detach] {
        assert!(!edit.done(&doc));
        assert_eq!(edit.apply(&mut doc, &mut pool), Ok(Ok(())));
        assert!(edit.done(&doc));
    }
    assert_eq!(doc.items.iter().map(|i| i.generation).collect::<Vec<_>>(), [3, 3]);
}

mod reconciling {
    use super::super::model::*;
    use super::super::reconcile::*;

    fn id(core: &str, n: u64) -> Identity {
        Identity { core_id: core.into(), address: format!("t{n}"), created_ms: n }
    }
    fn uuid(n: u64) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }
    fn leaf(core: &str, n: u64) -> Node {
        Node::leaf(uuid(n), id(core, n))
    }
    fn row(children: Vec<Node>, weights: Vec<f64>) -> Node {
        Node {
            id: uuid(100),
            terminal: None,
            axis: Some(Axis::Horizontal),
            children,
            weights,
            adoption: None,
            display_name: None,
        }
    }
    fn doc(root: Node) -> Document {
        Document {
            items: vec![Item {
                id: uuid(200),
                name: "work".into(),
                automatic_name: false,
                color_index: Some(0),
                generation: 1,
                root,
                zoom: None,
                was_space: None,
            }],
        }
    }
    fn seen(identity: Identity, live: bool, parent: Option<&str>, cwd: Option<&str>) -> Seen {
        Seen { identity, live, parent: parent.map(String::from), cwd: cwd.map(String::from), pane: None, app: false }
    }
    fn world<'a>(terminals: Vec<Seen>) -> World<'a> {
        World { here: "hub", home: "/home/me", terminals }
    }
    fn ids() -> impl FnMut() -> String {
        let mut n = 500;
        move || {
            n += 1;
            uuid(n)
        }
    }

    #[test]
    fn ended_terminals_leave_and_the_others_keep_their_weights() {
        let mut d = doc(row(vec![leaf("hub", 1), leaf("hub", 2), leaf("hub", 3)], vec![1.0, 2.0, 3.0]));
        let w = world(vec![
            seen(id("hub", 1), true, None, None),
            seen(id("hub", 2), false, None, None),
            seen(id("hub", 3), true, None, None),
        ]);
        assert!(reconcile(&mut d, &[], &w, &mut ids()));
        let item = &d.items[0];
        assert_eq!((item.root.weights.clone(), item.generation), (vec![1.0, 3.0], 2));
        // The last one gone takes its item.
        let w = world(vec![]);
        assert!(reconcile(&mut d, &[], &w, &mut ids()));
        assert!(d.items.is_empty());
    }

    #[test]
    fn another_cores_panes_and_closes_are_taken_out() {
        let mut d = doc(row(vec![leaf("hub", 1), leaf("m", 2), leaf("hub", 3)], vec![1.0, 2.0, 3.0]));
        let mut closing = vec![id("m", 4), id("hub", 5)];
        assert_eq!(only_here(&mut d, &mut closing, "hub"), 1);
        let item = &d.items[0];
        assert_eq!((item.root.weights.clone(), item.generation), (vec![1.0, 3.0], 2));
        assert_eq!(closing, vec![id("hub", 5)]);
        // An item left with nothing goes; nothing else to take: nothing changes.
        let mut d = doc(leaf("m", 1));
        assert_eq!(only_here(&mut d, &mut closing, "hub"), 1);
        assert!(d.items.is_empty());
        assert_eq!(only_here(&mut d, &mut closing, "hub"), 0);
        // Reconciliation keeps none either, live or not.
        let mut d = doc(row(vec![leaf("hub", 1), leaf("m", 2)], vec![1.0, 1.0]));
        let w = world(vec![seen(id("hub", 1), true, None, None), seen(id("m", 2), true, None, None)]);
        assert!(reconcile(&mut d, &[], &w, &mut ids()));
        assert_eq!(d.items[0].root.terminal, Some(id("hub", 1)));
    }

    #[test]
    fn helpers_join_the_item_of_the_terminal_that_started_them() {
        let mut d = doc(leaf("hub", 1));
        let w = world(vec![
            Seen { app: true, ..seen(id("hub", 1), true, None, None) },
            seen(id("hub", 2), true, Some("t1"), None),
            seen(id("hub", 3), true, Some("t2"), None),
            seen(id("hub", 4), true, None, None),
            seen(id("hub", 5), true, Some("t1"), None),
        ]);
        let mut w = w;
        // t6 was started for a pane of its own: that call places it.
        w.terminals.push(Seen { pane: Some(String::new()), ..seen(id("hub", 6), true, Some("t1"), None) });
        // Below a terminal placed by hand but not started by the app,
        // helpers here stay in the background (as the app's directory leaves them).
        let mut by_hand = w.terminals.iter().map(|s| Seen { app: false, ..s.clone() }).collect::<Vec<_>>();
        by_hand.retain(|s| s.pane.is_none());
        let mut untouched = d.clone();
        assert!(!reconcile(&mut untouched, &[], &world(by_hand), &mut ids()));
        // t5 is closing: never placed again.
        assert!(reconcile(&mut d, &[id("hub", 5)], &w, &mut ids()));
        let root = &d.items[0].root;
        let shown: Vec<&str> = root.children.iter().map(|c| c.terminal.as_ref().unwrap().address.as_str()).collect();
        assert_eq!((shown, root.weights.clone()), (vec!["t1", "t2", "t3"], vec![1.0, 1.0, 1.0]));
        // A terminal of its own stays in the background.
        assert!(!d.identities().contains(&&id("hub", 4)));
        assert_eq!(d.items[0].generation, 3);
    }

    #[test]
    fn a_full_item_takes_no_helper() {
        let mut d = doc(row((1..=16).map(|n| leaf("hub", n)).collect(), vec![1.0; 16]));
        let mut terminals: Vec<Seen> =
            (1..=16).map(|n| Seen { app: true, ..seen(id("hub", n), true, None, None) }).collect();
        terminals.push(seen(id("hub", 17), true, Some("t1"), None));
        assert!(!reconcile(&mut d, &[], &world(terminals), &mut ids()));
    }

    #[test]
    fn a_list_with_no_room_for_a_helper_still_loses_ended_terminals() {
        // 254 nodes of single panes and one of two panes side by side: a
        // helper of the first would wrap it in a branch (two nodes more).
        let mut d = Document::default();
        for n in 1..=253 {
            let mut item = doc(leaf("hub", n)).items.remove(0);
            item.id = uuid(1000 + n);
            d.items.push(item);
        }
        let mut pair = doc(row(vec![leaf("hub", 254), leaf("hub", 255)], vec![1.0, 1.0])).items.remove(0);
        (pair.id, pair.root.id) = (uuid(2000), uuid(2001));
        d.items.push(pair);
        d.validate().unwrap();
        let mut terminals: Vec<Seen> =
            (1..=255).map(|n| Seen { app: true, ..seen(id("hub", n), true, None, None) }).collect();
        terminals.push(seen(id("hub", 256), true, Some("t1"), None));
        assert!(!reconcile(&mut d, &[], &world(terminals.clone()), &mut ids()));
        terminals[1].live = false;
        assert!(reconcile(&mut d, &[], &world(terminals.clone()), &mut ids()));
        assert_eq!((d.items.len(), d.validate()), (253, Ok(())));
        terminals[2].live = false;
        assert!(take_out_ended(&mut d, &world(terminals)));
        assert_eq!(d.items.len(), 252);
    }

    #[test]
    fn automatic_names_follow_the_first_terminals_folder() {
        let mut d = doc(leaf("hub", 1));
        d.items[0].automatic_name = true;
        let at = |cwd: &str| world(vec![seen(id("hub", 1), true, None, Some(cwd))]);
        assert!(reconcile(&mut d, &[], &at("/home/me/src/proj"), &mut ids()));
        assert_eq!(d.items[0].name, "proj");
        assert!(reconcile(&mut d, &[], &at("/home/me/"), &mut ids()));
        assert_eq!((d.items[0].name.as_str(), d.items[0].color_index), ("~", None));
        // A name the user gave stays.
        d.items[0].automatic_name = false;
        d.items[0].name = "mine".into();
        d.items[0].color_index = Some(1);
        assert!(!reconcile(&mut d, &[], &at("/tmp"), &mut ids()));
        assert_eq!(folder_name("/", "/home/me"), "/");
        // Unix folder names keep their case.
        // Windows folders compare without case (windows_folders_are_named_without_case).
        assert_eq!(folder_name("/Home/Me", "/home/me"), if cfg!(windows) { "~" } else { "Me" });
    }

    /// Windows: home in any case is home; the name is the last part either way.
    #[cfg(windows)]
    #[test]
    fn windows_folders_are_named_without_case() {
        assert_eq!(folder_name(r"C:\Users\Me\", r"c:\users\me"), "~");
        assert_eq!(folder_name(r"C:\Users\me\src\Proj", r"C:\Users\me"), "Proj");
    }

    #[test]
    fn a_changed_layout_keeps_its_rules() {
        let mut d = doc(leaf("hub", 1));
        let w = world(vec![seen(id("hub", 1), true, None, None), seen(id("hub", 2), true, Some("t1"), None)]);
        reconcile(&mut d, &[], &w, &mut ids());
        assert_eq!(d.validate(), Ok(()));
    }
}
