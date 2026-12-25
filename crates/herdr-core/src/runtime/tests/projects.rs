//! Projects in a sampling round: a look that hangs holds no round up, and
//! what it finds is kept and told once.

use super::*;
use crate::events::{Filter, Sink};
use crate::project::{Ask, Found, Project, Watched, found};
use std::sync::Condvar;

static HELD: (Mutex<bool>, Condvar) = (Mutex::new(true), Condvar::new());

/// A look that waits until it is let go, and then finds a repository.
fn held(_: &Ask, _: Option<&std::path::Path>) -> io::Result<Option<Found>> {
    let mut held = HELD.0.lock().unwrap();
    while *held {
        held = HELD.1.wait(held).unwrap();
    }
    let project = Project { root: "/repo".into(), branch: Some("main".into()), commit: None, worktree: None };
    Ok(Some(found(project)))
}

#[tokio::test]
async fn a_round_waits_for_no_look_and_tells_a_project_once_it_is_known() {
    let (core, root) = test_core();
    let (ids, _frames) = on_link(&core, "h", 2);
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    {
        let mut st = core.lock();
        let folder = if cfg!(windows) { r"C:\repo\src" } else { "/repo/src" };
        st.reg.terminals.get_mut(&ids[0]).unwrap().cwd = folder.into();
        // The other has no folder this system calls absolute.
        st.reg.terminals.get_mut(&ids[1]).unwrap().cwd = "somewhere".into();
        core.subscribe(&mut st, Filter::default(), Sink::Waiter(tx));
    }
    let project = |id: u32| json!(crate::terminals::Public(core.lock().reg.terminals[&id].clone()))["project"].clone();

    let mut watch = Watched::answered_by(held);
    for _ in 0..3 {
        core.sample_projects(&mut watch); // returns while the look hangs
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((project(ids[0]), events.try_recv().ok()), (Value::Null, None), "not known yet");

    *HELD.0.lock().unwrap() = false;
    HELD.1.notify_all();
    let waiting = Instant::now();
    while project(ids[0]).is_null() {
        assert!(waiting.elapsed() < Duration::from_secs(5), "the project never came");
        tokio::time::sleep(Duration::from_millis(5)).await;
        core.sample_projects(&mut watch);
    }
    let known = json!({"root": "/repo", "branch": "main"});
    assert_eq!(project(ids[0]), known, "in its record");
    let event = events.try_recv().unwrap();
    assert_eq!(
        (&event["type"], &event["terminal"], &event["data"]),
        (&json!("project"), &json!("t1"), &json!({"project": known}))
    );
    core.sample_projects(&mut watch);
    assert!(events.try_recv().is_err(), "told once, and nothing of the terminal in no folder");
    assert_eq!(project(ids[1]), Value::Null);

    // A terminal that ended keeps the project it had.
    core.lock().reg.finish(ids[0], Some(0), None, "exited", 1);
    core.sample_projects(&mut watch);
    assert_eq!(project(ids[0]), known);
    drop(core);
    remove_root(&root);
}

/// A look that cannot be finished in a folder named `broken`, and finds no
/// repository anywhere else.
fn broken(ask: &Ask, _: Option<&std::path::Path>) -> io::Result<Option<Found>> {
    let (Ask::Whole(folder) | Ask::Head(folder, ..)) = ask;
    if folder.contains("broken") { Err(io::Error::other("no answer")) } else { Ok(Some(Found::default())) }
}

#[tokio::test]
async fn a_look_that_was_not_finished_takes_no_known_project_away() {
    let (core, root) = test_core();
    let (ids, _frames) = on_link(&core, "h", 3);
    let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let at = |rest: &str| if cfg!(windows) { format!("C:{}", rest.replace('/', "\\")) } else { rest.to_string() };
    let had = Project { root: at("/broken/repo"), branch: Some("main".into()), commit: None, worktree: None };
    {
        let mut st = core.lock();
        // In its project's tree; gone to a folder elsewhere; and in a folder
        // a look finishes in.
        for (id, folder) in ids.iter().zip(["/broken/repo/src", "/broken/elsewhere", "/plain"]) {
            let t = st.reg.terminals.get_mut(id).unwrap();
            (t.cwd, t.project) = (at(folder), Some(had.clone()));
        }
        core.subscribe(&mut st, Filter::default(), Sink::Waiter(tx));
    }
    let project = |id: u32| core.lock().reg.terminals[&id].project.clone();

    let mut watch = Watched::answered_by(broken);
    let waiting = Instant::now();
    while project(ids[2]).is_some() {
        assert!(waiting.elapsed() < Duration::from_secs(5), "the look never came back");
        core.sample_projects(&mut watch);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    core.sample_projects(&mut watch);
    assert_eq!(project(ids[0]), Some(had), "what was known of its tree stands");
    assert_eq!(project(ids[1]), None, "no project rather than that of the folder it left");
    let mut told: Vec<(Value, Value)> = Vec::new();
    while let Ok(event) = events.try_recv() {
        told.push((event["terminal"].clone(), event["data"].clone()));
    }
    told.sort_by_key(|(terminal, _)| terminal.to_string());
    let gone = |t: &str| (json!(t), json!({"project": null}));
    assert_eq!(told, [gone("t2"), gone("t3")], "and nothing is told of the first");
    drop(core);
    remove_root(&root);
}
