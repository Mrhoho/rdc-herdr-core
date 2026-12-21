#![cfg(unix)]
//! Kitty key flags a program left: kept on Unix, where shells set them
//! themselves (fish); only a Windows terminal clears them.

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::json;
use std::time::Duration;

#[test]
fn kitty_flags_a_program_left_stay_when_the_shell_is_back() {
    let mut s = Session::new();
    s.env.push(("HC_FOREGROUND_MS".into(), "50".into()));
    let t = run(&s, &["sh"]);
    let shell = get(&s, &t)["pid"].as_i64().unwrap();
    let mut v = Viewer::attach(&s, &t, 80, 24, json!({}));
    s.json(&["send", &t, r"sh -c 'printf \\033[\>1u; printf ran-it'"]);
    v.until("the flags", |v| v.screen.kitty_flags() == 1 && v.text().contains("ran-it"));
    wait_until("the shell in front", || get(&s, &t)["foreground"]["pid"].as_i64() == Some(shell));
    v.drain(Duration::from_millis(500));
    assert_eq!(v.screen.kitty_flags(), 1);
    let mut fresh = Viewer::attach(&s, &t, 80, 24, json!({}));
    fresh.until("the first paint", |f| f.text().contains("ran-it"));
    assert_eq!(fresh.screen.kitty_flags(), 1);
}
