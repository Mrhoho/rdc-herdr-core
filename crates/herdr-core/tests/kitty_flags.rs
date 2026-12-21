#![cfg(unix)]
//! Kitty key flags a program left: kept on Unix, where shells set them
//! themselves (fish); only a Windows host's terminal clears them. A
//! win32-input-mode request (from ssh into Windows, or a log of it printed)
//! changes no key and no repaint here either.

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

/// The bytes in front of a Windows repaint (both screens' kitty flags).
const KITTY_KEYS: &str = "\x1b[?1049h\x1b[=0;1u\x1b[?1049l\x1b[=0;1u";

#[test]
fn a_win32_input_request_changes_no_key_or_repaint_on_unix() {
    let s = Session::new();
    // Raw input: the key's first byte, in hex.
    let t = run(&s, &["sh", "-c", r"stty raw -echo; printf '\033[?9001hready\r\n'; head -c 1 | od -An -tx1; sleep 30"]);
    wait_until("the request", || text(&s, &t).contains("ready"));
    // The request reaches viewers, as it always has; nothing goes before the paint.
    for extra in [json!({}), json!({"marks": true})] {
        let mut v = Viewer::attach(&s, &t, 80, 24, extra.clone());
        v.until("the first paint", |v| String::from_utf8_lossy(&v.raw).contains("\x1b[?9001h"));
        assert!(!String::from_utf8_lossy(&v.raw).contains(KITTY_KEYS), "{extra}");
    }
    s.json(&["keys", &t, "ctrl+c"]);
    wait_until("the key", || text(&s, &t).lines().any(|l| l.trim() == "03"));
}
