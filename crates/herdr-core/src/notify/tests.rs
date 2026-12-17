use super::facts::{Facts, Root};
use super::journal::{Journal, Loaded, MuteChange, RecordKind, State};
use super::reducer::Reducer;
use super::*;

const CORE: &str = "core-id";

/// One fixture case run through the notifier's pieces: the facts a terminal's
/// events leave, the reducer and the records.
fn run_case(case: &Value) -> (Vec<Value>, Vec<String>) {
    let mut facts = Facts { created_ms: 1, title: "Fix the build".into(), cwd: "/w/rdc".into(), ..Facts::default() };
    let mut root = json!({"reported": false});
    let mut fg = json!({});
    let mut step = |facts: &mut Facts, change: &Value| {
        let fields = change.as_object().expect("a step");
        if fields.contains_key("agent") {
            fg = match &fields["agent"] {
                Value::Null => json!({}),
                agent => {
                    json!({"agent": agent, "instance": fields.get("instance").cloned().unwrap_or(fg["instance"].clone())})
                }
            };
        } else if let Some(instance) = fields.get("instance") {
            fg["instance"] = instance.clone();
        }
        if let Some(state) = fields.get("state") {
            let mut status = json!({"state": state});
            if let Some(app) = fields.get("app") {
                status["app"] = app.clone();
            }
            root = json!({"reported": true, "status": status});
        }
        if fields.get("clear") == Some(&json!(true)) {
            root = json!({"reported": false});
        }
        facts.root = Root::of(&root);
        facts.foreground(&fg);
    };
    let mut reducer = Reducer::default();
    let mut journal = Journal::load(None).0;
    let mut ids = 0;
    let mut new_id = || {
        ids += 1;
        format!("00000000-0000-4000-8000-{ids:012}")
    };
    let mut mono = 0;
    let mut alerts = Vec::new();
    let mut look = |facts: &Facts, journal: &mut Journal, reducer: &mut Reducer, baseline: bool, mono: u64| {
        let list: Vec<_> = facts.activity(CORE, "t1").into_iter().collect();
        let update = reducer.apply(list, baseline, &mut new_id);
        journal.apply(&update, 1_000 + mono, mono);
    };
    let mut wait = |journal: &mut Journal, mono: &mut u64, ms: u64| {
        *mono += ms;
        let before: HashSet<String> =
            journal.saved.records.iter().filter(|r| r.alert_ready).map(|r| r.id.clone()).collect();
        journal.deliver_due(1_000 + *mono, *mono);
        for r in &journal.saved.records {
            if r.alert_ready && !before.contains(&r.id) {
                alerts.push(serde_json::to_value(r.kind).unwrap().as_str().unwrap().to_string());
            }
        }
    };
    step(&mut facts, &case["start"]);
    look(&facts, &mut journal, &mut reducer, true, mono);
    let steps = case["steps"].as_array().unwrap();
    for (i, change) in steps.iter().enumerate() {
        let within = steps.get(i + 1).is_some_and(|next| next["within"] == true);
        step(&mut facts, change);
        look(&facts, &mut journal, &mut reducer, false, mono);
        wait(&mut journal, &mut mono, if within { 100 } else { 2_000 });
    }
    let mut records = journal.saved.records.clone();
    records.sort_by_key(|r| r.created_ms);
    let records = records.iter().map(|r| json!({"kind": r.kind, "state": r.state, "can_alert": r.can_alert})).collect();
    (records, alerts)
}

#[test]
fn the_shared_sequences_give_the_apps_records() {
    let fixture: Value = serde_json::from_str(include_str!("testdata/sequences.json")).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let (records, alerts) = run_case(case);
        let want: Vec<String> = serde_json::from_value(case["alerts"].clone()).unwrap();
        assert_eq!(json!(records), case["records"], "{}: records", case["name"]);
        assert_eq!(alerts, want, "{}: alerts", case["name"]);
    }
}

fn activity(status: &str) -> Activity {
    Activity {
        target: base64(&[7; 32]),
        terminal: "t1".into(),
        agent: "claude".into(),
        title: "claude".into(),
        project: "rdc".into(),
        status: status.into(),
        instance: "1@1".into(),
    }
}

/// A journal with one record per turn ended.
fn journal_with(turns: usize) -> Journal {
    let mut journal = Journal::load(None).0;
    let mut reducer = Reducer::default();
    let mut look = |status: &str, baseline: bool, journal: &mut Journal| {
        let update = reducer.apply(vec![activity(status)], baseline, &mut new_uuid);
        journal.apply(&update, 1, 0);
    };
    look("idle", true, &mut journal);
    for _ in 0..turns {
        look("working", false, &mut journal);
        look("idle", false, &mut journal);
    }
    journal
}

#[test]
fn a_clean_file_keeps_its_epoch_and_an_unclean_one_starts_another() {
    let journal = journal_with(2);
    let clean = serde_json::to_vec(&journal.file(true)).unwrap();
    let (again, loaded) = Journal::load(Some(&clean));
    assert_eq!(loaded, Loaded::Clean);
    assert_eq!(again.saved.epoch, journal.saved.epoch);
    assert_eq!(again.saved.records.len(), 2);
    let unclean = serde_json::to_vec(&journal.file(false)).unwrap();
    let (again, loaded) = Journal::load(Some(&unclean));
    assert_eq!(loaded, Loaded::Unclean);
    assert_ne!(again.saved.epoch, journal.saved.epoch, "a reader may have seen revisions the file lacks");
    assert_eq!(again.saved.records.len(), 2);
    let (fresh, loaded) = Journal::load(Some(b"{not json"));
    assert_eq!(loaded, Loaded::Invalid);
    assert!(fresh.saved.records.is_empty());
}

#[test]
fn a_pending_record_reads_back_unknown() {
    let mut journal = Journal::load(None).0;
    let mut reducer = Reducer::default();
    journal.apply(&reducer.apply(vec![activity("working")], true, &mut new_uuid), 1, 0);
    journal.apply(&reducer.apply(vec![activity("blocked")], false, &mut new_uuid), 1, 0);
    assert_eq!(journal.saved.records[0].state, State::Pending);
    let (again, _) = Journal::load(Some(&serde_json::to_vec(&journal.file(true)).unwrap()));
    assert_eq!(again.saved.records[0].state, State::Unknown);
}

#[test]
fn reads_are_idempotent_and_mutes_compare_and_set() {
    let mut journal = journal_with(1);
    let id = journal.saved.records[0].id.clone();
    assert_eq!(journal.mark_read(&HashSet::from([id.clone()])), 1);
    let revision = journal.saved.revision;
    assert_eq!(journal.mark_read(&HashSet::from([id, new_uuid()])), 0);
    assert_eq!(journal.saved.revision, revision, "reading again changes nothing");
    let scope = base64(&[7; 32]);
    let expect = (journal.policy.epoch.clone(), journal.policy.revision);
    let mute = [MuteChange { scope: scope.clone(), muted: true }];
    assert_eq!(journal.apply_policy(&mute, Some((&expect.0, expect.1))), Ok(true));
    assert!(journal.policy.is_muted(&scope));
    let unmute = [MuteChange { scope: scope.clone(), muted: false }];
    assert_eq!(journal.apply_policy(&unmute, Some((&expect.0, expect.1))), Ok(false), "the policy moved on");
    assert!(journal.policy.is_muted(&scope));
}

#[test]
fn a_muted_terminals_records_never_become_ready() {
    let mut journal = Journal::load(None).0;
    let scope = base64(&[7; 32]);
    let expect = (journal.policy.epoch.clone(), journal.policy.revision);
    assert_eq!(
        journal.apply_policy(&[MuteChange { scope: scope.clone(), muted: true }], None),
        Ok(false),
        "only against a known policy"
    );
    assert_eq!(journal.apply_policy(&[MuteChange { scope, muted: true }], Some((&expect.0, expect.1))), Ok(true));
    let mut reducer = Reducer::default();
    journal.apply(&reducer.apply(vec![activity("working")], true, &mut new_uuid), 1, 0);
    journal.apply(&reducer.apply(vec![activity("idle")], false, &mut new_uuid), 1, 0);
    assert_eq!(journal.saved.records[0].kind, RecordKind::TurnEnded);
    journal.deliver_due(1, 5_000);
    assert!(!journal.saved.records[0].alert_ready);
}

#[test]
fn base64_and_uuids_round_trip() {
    for n in 0..40 {
        let bytes: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
        assert_eq!(unbase64(&base64(&bytes)).unwrap(), bytes);
    }
    assert_eq!(base64(b"Man"), "TWFu");
    assert!(unbase64("TWE=").is_some() && unbase64("TWF=").is_none(), "only canonical padding");
    let id = new_uuid();
    assert!(valid_uuid(&id), "{id}");
    assert!(!valid_uuid(&id.to_uppercase()));
}

#[test]
fn log_lines_carry_codes_and_counts_only() {
    guard(&LOGGED).clear();
    log("recorded", &[("records", F::N(2)), ("new", F::N(1))]);
    log("load", &[("result", F::C("clean")), ("records", F::N(0))]);
    let lines = guard(&LOGGED).clone();
    for line in &lines {
        let mut words = line.split(' ');
        assert_eq!(words.next(), Some("core:"));
        assert_eq!(words.next(), Some("notify"));
        for word in words {
            let (key, value) = word.split_once('=').expect("key=value");
            assert!(["event", "records", "new", "result", "count", "stage"].contains(&key), "{line}");
            assert!(value.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'), "{line}");
        }
    }
}

#[test]
fn every_log_call_names_a_fixed_code() {
    let sources = [
        include_str!("mod.rs"),
        include_str!("../api/notify.rs"),
        include_str!("../api/connection.rs"),
        include_str!("../server.rs"),
    ];
    for source in sources {
        let calls = source
            .split("notify::log(")
            .skip(1)
            .chain(source.split(" log(").skip(1).filter(|c| !c.starts_with("event:")));
        for call in calls.map(str::trim_start) {
            assert!(call.starts_with('"'), "a fixed event code: {}", &call[..call.len().min(60)]);
            let fields = &call[..call.find(");").unwrap()];
            assert!(!fields.contains("title") && !fields.contains("project") && !fields.contains("cwd"), "{fields}");
            assert!(!fields.contains("F::C(&") && !fields.contains("format!"), "codes are literals: {fields}");
        }
    }
}

#[test]
fn the_viewers_path_never_reaches_the_notifier() {
    let viewers = include_str!("../viewers.rs");
    assert!(!viewers.contains("crate::notify") && !viewers.contains(".notify."), "viewers.rs stays off the notifier");
}
