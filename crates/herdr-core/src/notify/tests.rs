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
        let unseen = facts.report(&root);
        facts.foreground(&fg);
        unseen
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
        if step(&mut facts, change) {
            reducer.forget(&facts.target(CORE, "t1"));
        }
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

/// An agent out of sight and back, still blocked: one request, alerted once.
#[test]
fn a_request_is_taken_up_again_when_its_agent_is_seen_again_still_blocked() {
    let case = json!({
        "start": {"agent": "claude", "instance": "1@1", "state": "working"},
        "steps": [{"state": "blocked"}, {"agent": null}, {"agent": "claude", "instance": "1@1"}],
    });
    let (records, alerts) = run_case(&case);
    assert_eq!(json!(records), json!([{"kind": "needsInput", "state": "pending", "can_alert": true}]));
    assert_eq!(alerts, ["needsInput"]);
}

/// Out of sight before its second was up, it never alerted: taken up again, it does.
#[test]
fn a_request_taken_up_again_alerts_if_it_never_did() {
    let back = json!({"agent": "claude", "instance": "1@1", "within": true});
    let case = json!({
        "start": {"agent": "claude", "instance": "1@1", "state": "working"},
        "steps": [{"state": "blocked"}, {"agent": null, "within": true}, back, {"agent": null}, back],
    });
    let (records, alerts) = run_case(&case);
    assert_eq!(json!(records), json!([{"kind": "needsInput", "state": "pending", "can_alert": true}]));
    assert_eq!(alerts, ["needsInput"]);
}

/// Answered and asked again while out of sight: the program reported in
/// between, so the second wait is a request of its own, alerted for.
#[test]
fn a_second_wait_begun_out_of_sight_is_a_new_request() {
    let case = json!({
        "start": {"agent": "claude", "instance": "1@1", "state": "working"},
        "steps": [
            {"state": "blocked"},
            {"agent": null},
            {"state": "working"},
            {"state": "blocked"},
            {"agent": "claude", "instance": "1@1"},
        ],
    });
    let (records, alerts) = run_case(&case);
    let request = |state: &str| json!({"kind": "needsInput", "state": state, "can_alert": true});
    assert_eq!(json!(records), json!([request("ended"), request("pending")]));
    assert_eq!(alerts, ["needsInput", "needsInput"]);
}

/// The notifier's own path: a `status` event for a terminal with no agent in
/// front makes the reducer forget the request it remembered for it.
#[test]
fn a_report_out_of_sight_reaches_the_reducer_through_the_events() {
    let root = crate::test_tmp().join(format!("hc-notify-unseen-{}", crate::platform::random_hex()));
    let paths = crate::paths::Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, crate::api::CoreInfo { id: CORE.into(), name: "test".into() }).unwrap();
    for reports in [false, true] {
        let mut terminals = terminals_with("working", "claude");
        let mut reducer = Reducer::default();
        reducer.apply(terminals.list(), true, &mut new_uuid);
        let mut ids = Vec::new();
        let mut event = |kind: &str, data: Value, reducer: &mut Reducer| {
            let event = json!({"type": kind, "terminal": "t1", "data": data});
            if terminals.take(&core, &event, reducer) == Change::Other {
                let update = reducer.apply(terminals.list(), false, &mut new_uuid);
                ids.extend(
                    update.transitions.into_iter().filter(|t| t.kind == reducer::Kind::NeedsInput).map(|t| t.id),
                );
            }
        };
        let status = |state: &str| json!({"reported": true, "status": {"state": state}});
        event("status", status("blocked"), &mut reducer);
        event("foreground", json!(null), &mut reducer);
        if reports {
            event("status", status("working"), &mut reducer);
            event("status", status("blocked"), &mut reducer);
        }
        event("foreground", json!({"agent": "claude", "instance": "1@1"}), &mut reducer);
        assert_eq!(ids.len(), 2, "asked, and asked when seen again");
        assert_eq!(ids[0] != ids[1], reports, "a new request only when its program reported in between");
    }
    drop(core);
    let _ = std::fs::remove_dir_all(root);
}

/// Alerted before the core restarted: out of sight and back afterwards, it
/// does not alert again.
#[test]
fn a_request_alerted_before_a_restart_does_not_alert_again_when_taken_up() {
    let mut reducer = Reducer::default();
    let mut journal = Journal::load(None).0;
    let look = |journal: &mut Journal, reducer: &mut Reducer, list: Vec<Activity>, baseline: bool, mono: u64| {
        journal.apply(&reducer.apply(list, baseline, &mut new_uuid), 1_000 + mono, mono);
    };
    look(&mut journal, &mut reducer, vec![activity("working")], true, 0);
    look(&mut journal, &mut reducer, vec![activity("blocked")], false, 0);
    assert_eq!(journal.deliver_due(3_000, 2_000), 1, "alerted");
    let (mut journal, _) = Journal::load(Some(&serde_json::to_vec(&journal.file(true)).unwrap()));
    let mut reducer = Reducer::default();
    look(&mut journal, &mut reducer, vec![activity("blocked")], true, 0);
    look(&mut journal, &mut reducer, vec![], false, 100);
    look(&mut journal, &mut reducer, vec![activity("blocked")], false, 200);
    assert_eq!(journal.saved.records.len(), 1);
    assert_eq!(journal.saved.records[0].state, State::Pending);
    assert_eq!(journal.deliver_due(9_000, 8_000), 0, "not a second time");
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

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Terminal t1 with claude in front, `state` reported and `title`.
fn terminals_with(state: &str, title: &str) -> Terminals {
    let mut facts = Facts { created_ms: 1, title: title.into(), cwd: "/w/rdc".into(), ..Facts::default() };
    facts.foreground(&json!({"agent": "claude", "instance": "1@1"}));
    facts.root = Root::of(&json!({"reported": true, "status": {"state": state}}));
    let mut terminals =
        Terminals { core: CORE.into(), facts: BTreeMap::new(), values: BTreeMap::new(), targets: HashMap::new() };
    terminals.facts.insert(1, facts);
    assert!(terminals.update(1));
    terminals
}

#[test]
fn a_spinner_is_stripped_as_the_app_strips_it() {
    assert_eq!(facts::spinner_stripped("⠋ Fixing build"), "Fixing build");
    assert_eq!(facts::spinner_stripped("⠋⠙\u{3000} Fixing"), "Fixing");
    assert_eq!(facts::spinner_stripped("⠋"), "");
    assert_eq!(facts::spinner_stripped("  ⠋ kept"), "  ⠋ kept", "only a leading run");
    assert_eq!(facts::spinner_stripped("Build ⠋"), "Build ⠋");
    // Nothing left: the agent's name, as the App shows it.
    assert_eq!(terminals_with("working", "⠙").list()[0].title, "claude");
}

#[test]
fn a_spinning_title_is_one_activity_and_takes_no_journal_pass() {
    // Blocked: its request is a record, whose activity carries the title.
    let mut terminals = terminals_with("blocked", "⠋ Fixing build");
    let mut reducer = Reducer::default();
    let mut journal = Journal::load(None).0;
    journal.apply(&reducer.apply(terminals.list(), true, &mut new_uuid), 1, 0);
    assert_eq!(journal.saved.records.len(), 1);
    assert_eq!(journal.saved.records[0].activity.title, "Fixing build", "no frame text in records");
    let (passes, revision) = (journal.passes, journal.saved.revision);
    let mut changes = 0;
    for frame in 0..200 {
        terminals.facts.get_mut(&1).unwrap().title = format!("{} Fixing build", SPINNER[frame % SPINNER.len()]);
        if terminals.update(1) {
            changes += 1;
            journal.apply(&reducer.apply(terminals.list(), false, &mut new_uuid), 1, 0);
        }
    }
    assert_eq!(changes, 0, "a spinner frame changes no activity");
    assert_eq!((journal.passes, journal.saved.revision), (passes, revision));
}

#[test]
fn a_title_that_keeps_changing_takes_no_journal_pass() {
    let mut terminals = terminals_with("working", "step 0");
    let mut reducer = Reducer::default();
    let mut journal = Journal::load(None).0;
    journal.apply(&reducer.apply(terminals.list(), true, &mut new_uuid), 1, 0);
    let (passes, revision) = (journal.passes, journal.saved.revision);
    for step in 1..200 {
        terminals.facts.get_mut(&1).unwrap().title = format!("step {step}");
        assert!(terminals.update(1), "the activity carries the title");
        let (changed, _) = journal.apply(&reducer.apply(terminals.list(), false, &mut new_uuid), 1, 0);
        assert!(changed.is_empty());
    }
    assert_eq!((journal.passes, journal.saved.revision), (passes, revision), "records hold no working title");
    // A real change still takes its pass.
    terminals.facts.get_mut(&1).unwrap().root = Root::of(&json!({"reported": true, "status": {"state": "idle"}}));
    assert!(terminals.update(1));
    let (changed, new) = journal.apply(&reducer.apply(terminals.list(), false, &mut new_uuid), 1, 0);
    assert_eq!((changed.len(), new, journal.passes), (1, 1, passes + 1));
}

#[test]
fn nothing_changes_after_the_final_write() {
    let dir = std::env::temp_dir().join(format!("hc-notify-{}", crate::platform::random_hex()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = Hub::load(&dir);
    *guard(&hub.journal) = journal_with(1);
    hub.save_now(true).unwrap();
    let file = std::fs::read(dir.join("notifications.json")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("notifications.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let (on_disk, loaded) = Journal::load(Some(&file));
    assert_eq!(loaded, Loaded::Clean);
    let mut j = guard(&hub.journal);
    let id = j.saved.records[0].id.clone();
    let expect = (j.policy.epoch.clone(), j.policy.revision);
    assert_eq!(j.mark_read(&HashSet::from([id])), 0);
    let mute = [MuteChange { scope: base64(&[7; 32]), muted: true }];
    assert_eq!(j.apply_policy(&mute, Some((&expect.0, expect.1))), Ok(false));
    let mut reducer = Reducer::default();
    j.apply(&reducer.apply(vec![activity("working")], true, &mut new_uuid), 1, 0);
    j.apply(&reducer.apply(vec![activity("idle")], false, &mut new_uuid), 1, 0);
    assert_eq!(j.retire(&HashSet::new()), 0);
    j.expire(u64::MAX);
    assert_eq!(j.deliver_due(1, u64::MAX), 0);
    assert_eq!(j.saved.revision, on_disk.saved.revision, "no revision the file lacks");
    assert_eq!(j.saved.records, on_disk.saved.records);
    drop(j);
    std::fs::remove_dir_all(dir).unwrap();
}

/// What `conn`'s `channel` has queued.
fn queued(conn: &Conn, channel: u32) -> usize {
    let mut n = 0;
    conn.with(|out| n = out.queued(channel));
    n
}

#[test]
fn a_push_right_after_subscribing_reaches_the_new_channel() {
    let hub = Hub::load(&std::env::temp_dir().join("hc-notify-unused"));
    let conn = Arc::new(Conn::default());
    let mark = hub.mark();
    assert!(hub.subscribe(&conn, 5, mark.clone()));
    // A push at any moment after the subscriber is in finds its channel open.
    let next = Mark { activity: mark.activity + 1, ..mark };
    hub.push(&next);
    assert_eq!(guard(&hub.subs).len(), 1, "the subscriber is kept");
    assert!(queued(&conn, 5) > 0, "and hears the change");
}

#[test]
fn a_closed_channel_frees_its_place_for_a_new_subscription() {
    let hub = Hub::load(&std::env::temp_dir().join("hc-notify-unused"));
    let conn = Arc::new(Conn::default());
    let mark = hub.mark();
    assert!(hub.subscribe(&conn, 5, mark.clone()));
    assert!(!hub.subscribe(&conn, 6, mark.clone()), "one a connection");
    conn.with(|out| out.close(5, b""));
    // No push came between: the closed one still must not count.
    assert!(hub.subscribe(&conn, 7, mark.clone()), "its channel closed, it no longer counts");
    hub.push(&Mark { activity: mark.activity + 1, ..mark });
    assert!(queued(&conn, 7) > 0, "the new channel hears the change");
    assert_eq!(guard(&hub.subs).len(), 1);
}

#[test]
fn an_event_names_its_terminal_by_the_cores_address() {
    for id in [1, 9, 10, 20, 40, 300] {
        assert_eq!(terminal_id(&crate::terminals::address(id)), Some(id));
    }
    assert_eq!(terminal_id("t1b"), Some(20));
    assert_eq!(terminal_id("t20"), Some(40));
    assert_eq!(terminal_id("rohan/t7"), None);
    assert_eq!(terminal_id("build"), None);
}
