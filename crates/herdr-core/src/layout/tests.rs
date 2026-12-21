use super::edit::*;
use super::model::*;
use serde::Deserialize;
use std::collections::HashSet;

/// Outcomes of Nearshell's Swift layout engine on fixed cases
/// (`LayoutCoreFixtureTests` in the app writes them).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    before: Vec<Space>,
    unplaced: Vec<Unplaced>,
    op: Op,
    result: String,
    after: Vec<Space>,
    unplaced_after: Vec<Unplaced>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Op {
    Edit(Box<Edit>),
    Close(Vec<Identity>),
}

#[test]
fn edits_match_the_swift_engine() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("testdata/edits.json")).unwrap();
    assert!(cases.len() >= 60);
    for case in cases {
        let mut doc = Document { spaces: case.before.clone() };
        doc.validate().unwrap_or_else(|e| panic!("{}: fixture document invalid: {e:?}", case.name));
        let mut unplaced = case.unplaced.clone();
        let result = match &case.op {
            Op::Edit(edit) => match edit.apply(&mut doc, &mut unplaced) {
                Ok(Ok(())) => "applied",
                Ok(Err(Conflict)) => "conflict",
                Err(Error::Invalid) => "invalid",
                Err(Error::Capacity) => "capacity",
            },
            Op::Close(ids) => {
                let gone: HashSet<&Identity> = ids.iter().collect();
                doc.close(&gone).unwrap();
                unplaced.retain(|u| !gone.contains(&u.identity));
                "applied"
            }
        };
        assert_eq!(result, case.result, "{}", case.name);
        assert_eq!(doc.spaces, case.after, "{}", case.name);
        assert_eq!(unplaced, case.unplaced_after, "{}", case.name);
        if result != "applied" {
            assert_eq!(doc.spaces, case.before, "{}: a refused edit changed the document", case.name);
        }
    }
}

#[test]
fn documents_round_trip_in_the_app_shape() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("testdata/edits.json")).unwrap();
    for case in cases {
        let doc = Document { spaces: case.after };
        let back: Document = serde_json::from_str(&serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(back, doc, "{}", case.name);
    }
}

#[test]
fn the_layout_follows_the_app_document_and_its_unfinished_closes() {
    use super::store::{FollowError, Layout};
    let leaf = |n: u64| serde_json::json!({"coreID": "c", "address": format!("t{n}"), "createdMs": n});
    let app = serde_json::json!({"schemaVersion": 1, "coreID": "c", "spaces": [], "tombstones": [
        {"identity": leaf(1), "phase": "killing"}, {"identity": leaf(2), "phase": "removing"},
        {"identity": leaf(3), "phase": "orphaned"}]});
    let mut layout = Layout::default();
    assert_eq!(layout.follow("c", &app, 4), Ok(true));
    let closing: Vec<String> = layout.closing.iter().map(|i| i.address.clone()).collect();
    assert_eq!((layout.version, closing), (1, vec!["t1".to_string(), "t2".to_string()]));
    // The same version is read once; another core's document is refused.
    assert_eq!(layout.follow("c", &app, 4), Ok(false));
    assert_eq!(layout.follow("d", &app, 5), Err(FollowError::Incompatible));
    // Deleted: nothing left to show.
    assert_eq!(layout.follow("c", &serde_json::Value::Null, 6), Ok(true));
    assert!(layout.closing.is_empty());
    layout.owned = true;
    assert_eq!(layout.follow("c", &app, 7), Ok(false));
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
            spaces: vec![Space {
                id: uuid(200),
                name: "work".into(),
                tabs: vec![Tab { id: uuid(201), name: String::new(), generation: 1, root, zoom: None }],
                automatic_name: None,
                color_index: Some(0),
            }],
        }
    }
    fn seen(identity: Identity, live: bool, parent: Option<&str>, cwd: Option<&str>) -> Seen {
        Seen { identity, live, parent: parent.map(String::from), cwd: cwd.map(String::from), pane: false, app: false }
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
        let tab = &d.spaces[0].tabs[0];
        assert_eq!((tab.root.weights.clone(), tab.generation), (vec![1.0, 3.0], 2));
        // The last one gone takes its tab and Space.
        let w = world(vec![]);
        assert!(reconcile(&mut d, &[], &w, &mut ids()));
        assert!(d.spaces.is_empty());
    }

    #[test]
    fn another_cores_panes_and_closes_are_taken_out() {
        let mut d = doc(row(vec![leaf("hub", 1), leaf("m", 2), leaf("hub", 3)], vec![1.0, 2.0, 3.0]));
        let mut closing = vec![id("m", 4), id("hub", 5)];
        assert_eq!(only_here(&mut d, &mut closing, "hub"), 1);
        let tab = &d.spaces[0].tabs[0];
        assert_eq!((tab.root.weights.clone(), tab.generation), (vec![1.0, 3.0], 2));
        assert_eq!(closing, vec![id("hub", 5)]);
        // A Space left with nothing goes; nothing else to take: nothing changes.
        let mut d = doc(leaf("m", 1));
        assert_eq!(only_here(&mut d, &mut closing, "hub"), 1);
        assert!(d.spaces.is_empty());
        assert_eq!(only_here(&mut d, &mut closing, "hub"), 0);
        // Reconciliation keeps none either, live or not.
        let mut d = doc(row(vec![leaf("hub", 1), leaf("m", 2)], vec![1.0, 1.0]));
        let w = world(vec![seen(id("hub", 1), true, None, None), seen(id("m", 2), true, None, None)]);
        assert!(reconcile(&mut d, &[], &w, &mut ids()));
        assert_eq!(d.spaces[0].tabs[0].root.terminal, Some(id("hub", 1)));
    }

    #[test]
    fn helpers_join_the_tab_of_the_terminal_that_started_them() {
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
        w.terminals.push(Seen { pane: true, ..seen(id("hub", 6), true, Some("t1"), None) });
        // Below a terminal placed by hand but not started by the app,
        // helpers here stay unplaced (as the app's directory leaves them).
        let mut by_hand = w.terminals.iter().map(|s| Seen { app: false, ..s.clone() }).collect::<Vec<_>>();
        by_hand.retain(|s| !s.pane);
        let mut untouched = d.clone();
        assert!(!reconcile(&mut untouched, &[], &world(by_hand), &mut ids()));
        // t5 is closing: never placed again.
        assert!(reconcile(&mut d, &[id("hub", 5)], &w, &mut ids()));
        let root = &d.spaces[0].tabs[0].root;
        let shown: Vec<&str> = root.children.iter().map(|c| c.terminal.as_ref().unwrap().address.as_str()).collect();
        assert_eq!((shown, root.weights.clone()), (vec!["t1", "t2", "t3"], vec![1.0, 1.0, 1.0]));
        // A terminal of its own stays unplaced.
        assert!(!d.identities().contains(&&id("hub", 4)));
        assert_eq!(d.spaces[0].tabs[0].generation, 3);
    }

    #[test]
    fn a_full_tab_takes_no_helper() {
        let mut d = doc(row((1..=16).map(|n| leaf("hub", n)).collect(), vec![1.0; 16]));
        let mut terminals: Vec<Seen> =
            (1..=16).map(|n| Seen { app: true, ..seen(id("hub", n), true, None, None) }).collect();
        terminals.push(seen(id("hub", 17), true, Some("t1"), None));
        assert!(!reconcile(&mut d, &[], &world(terminals), &mut ids()));
    }

    #[test]
    fn automatic_names_follow_the_first_terminals_folder() {
        let mut d = doc(leaf("hub", 1));
        d.spaces[0].automatic_name = Some(true);
        let at = |cwd: &str| world(vec![seen(id("hub", 1), true, None, Some(cwd))]);
        assert!(reconcile(&mut d, &[], &at("/home/me/src/proj"), &mut ids()));
        assert_eq!(d.spaces[0].name, "proj");
        assert!(reconcile(&mut d, &[], &at("/home/me/"), &mut ids()));
        assert_eq!((d.spaces[0].name.as_str(), d.spaces[0].color_index), ("~", None));
        // A name the user gave stays.
        d.spaces[0].automatic_name = Some(false);
        d.spaces[0].name = "mine".into();
        d.spaces[0].color_index = Some(1);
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
