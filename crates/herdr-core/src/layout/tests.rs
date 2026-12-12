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
