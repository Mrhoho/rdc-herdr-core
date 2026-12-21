#![cfg(windows)]
//! Windows keys end to end: what reaches programs on ConPTY when the core
//! types keys into a terminal whose program asked for win32-input-mode
//! (DEC 9001, every ConPTY terminal), and the kitty key flags a killed
//! program leaves behind.

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A program on this machine's PATH (the core's cleared one lacks these).
fn tool(name: &str) -> String {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(format!("{name}.exe")))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name}.exe is not on PATH"))
        .display()
        .to_string()
}

fn helper() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("windows_keys_helper.py").display().to_string()
}

/// A session sampling foregrounds every 100 ms.
fn session() -> Session {
    let mut s = Session::new();
    s.env.push(("HC_FOREGROUND_MS".into(), "100".into()));
    s
}

fn front_pid(s: &Session, t: &str) -> i64 {
    get(s, t)["foreground"]["pid"].as_i64().unwrap_or(-1)
}

fn program_pid(s: &Session, t: &str) -> i64 {
    get(s, t)["pid"].as_i64().unwrap()
}

/// The helper's `keys` mode in a new terminal, ready; its log.
fn reader(s: &Session, kind: &str, extra: &[&str]) -> (String, PathBuf) {
    let log = s.root.join(format!("keys-{kind}-{}.log", extra.join("-")));
    let (python, helper, log_arg) = (tool("python"), helper(), log.display().to_string());
    let mut argv = vec![python.as_str(), "-u", helper.as_str(), "keys", log_arg.as_str(), kind];
    argv.extend(extra);
    let t = run(s, &argv);
    wait_until("the reader ready", || text(s, &t).contains("ready"));
    (t, log)
}

/// The key-down records logged, waiting until there are `n`.
fn downs(log: &Path, n: usize) -> Vec<Value> {
    let read = || -> Vec<Value> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|r| r["down"] == true)
            .collect()
    };
    let start = Instant::now();
    while read().len() < n && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let rows = read();
    assert!(rows.len() >= n, "{n} keys pressed, {} logged: {rows:?}", rows.len());
    rows
}

const SHIFT: u64 = 1;
const CTRL: u64 = 2;
const ALT: u64 = 4;

/// A record's virtual key, Shift/Ctrl/Alt as held (either side), character.
fn key(row: &Value) -> (u64, u64, u64) {
    let cs = row["cs"].as_u64().unwrap();
    let held = [(0x10, SHIFT), (0xc, CTRL), (0x3, ALT)].iter().filter(|(bits, _)| cs & bits != 0).map(|(_, m)| m).sum();
    (row["vk"].as_u64().unwrap(), held, row["ch"].as_u64().unwrap())
}

/// What a VT input mode program read, as text.
fn chars(rows: &[Value]) -> String {
    let units: Vec<u16> = rows.iter().map(|r| r["ch"].as_u64().unwrap() as u16).filter(|c| *c != 0).collect();
    String::from_utf16_lossy(&units)
}

#[test]
fn keys_reach_a_program_reading_console_records_as_typed() {
    let s = session();
    let (t, log) = reader(&s, "console", &[]);
    for keys in [&["esc"][..], &["alt+backspace"], &["shift+enter"], &["esc", "enter"], &["ctrl+space"], &["ctrl+/"]] {
        s.json(&[&["keys", &t][..], keys].concat());
    }
    let got: Vec<_> = downs(&log, 7).iter().map(key).collect();
    assert_eq!(
        got,
        [
            (27, 0, 27),
            (8, ALT, 8),
            (13, SHIFT, 13),
            // Esc, then an Enter that is not Alt+Enter.
            (27, 0, 27),
            (13, 0, 13),
            (32, CTRL, 0),
            (191, CTRL, 31),
        ]
    );
}

#[test]
fn keys_reach_a_program_in_vt_input_mode() {
    let s = session();
    let (t, log) = reader(&s, "vt", &[]);
    s.json(&["keys", &t, "esc"]);
    downs(&log, 1);
    s.json(&["keys", &t, "alt+backspace"]);
    downs(&log, 3);
    // A program that did not ask for kitty keys gets them as key events,
    // which ConPTY turns into VT input: Ctrl+Enter as `\n`, Shift+Enter as
    // `\r` (as Enter). VT bytes (`CSI 27;5;13~`, `CSI 27;2;13~`) would have
    // reached it as they are; key events are what programs reading console
    // records need, and the core sends one form for both.
    s.json(&["keys", &t, "ctrl+enter", "enter"]);
    downs(&log, 5);
    s.json(&["keys", &t, "shift+enter"]);
    downs(&log, 6);
    s.json(&["keys", &t, "ctrl+c"]);
    assert_eq!(chars(&downs(&log, 7)), "\x1b\x1b\x7f\n\r\r\x03");
}

#[test]
fn a_program_that_asked_for_kitty_keys_still_gets_them() {
    let s = session();
    let (t, log) = reader(&s, "vt", &["kitty"]);
    s.json(&["keys", &t, "esc", "shift+enter"]);
    let want = "\x1b[27u\x1b[13;2u";
    assert_eq!(chars(&downs(&log, want.len())), want);
}

#[test]
fn interrupt_gives_a_program_that_reports_status_esc() {
    let s = session();
    let (t, log) = reader(&s, "console", &["report"]);
    wait_until("its status", || get(&s, &t)["status"]["state"] == "working");
    let out = s.json(&["interrupt", &t, "--timeout", "0.5"]);
    assert_eq!(out["key"], "esc", "{out}");
    assert_eq!(key(&downs(&log, 1)[0]), (27, 0, 27));
}

/// A shell at its prompt, attached.
fn shell(s: &Session, argv: &[String]) -> (String, Viewer) {
    let t = run(s, &argv.iter().map(String::as_str).collect::<Vec<_>>());
    let mut v = Viewer::attach(s, &t, 100, 30, json!({}));
    v.until("the prompt", |v| v.text().contains('>'));
    (t, v)
}

fn pwsh() -> Vec<String> {
    vec![tool("pwsh"), "-NoLogo".into(), "-NoProfile".into()]
}

/// Starts `ping -t` and stops it with `stop`; the shell is back in front.
fn ping_stopped_by(s: &Session, t: &str, stop: impl FnOnce()) {
    let shell = program_pid(s, t);
    let before = text(s, t).matches("Reply from").count();
    s.json(&["send", t, "ping -t 127.0.0.1"]);
    wait_until("ping in front", || front_pid(s, t) != shell);
    wait_until("ping replying", || text(s, t).matches("Reply from").count() >= before + 2);
    stop();
    wait_until("the shell back in front", || front_pid(s, t) == shell);
}

/// Measured: a win32-input-mode Ctrl+C and a VT 0x03 both stop a program
/// that leaves Ctrl+C to Windows (`ping -t`), in pwsh and in cmd. The core
/// sends the first, for `interrupt` and `keys ctrl+c` alike.
#[test]
fn interrupt_and_ctrl_c_stop_ping_in_pwsh_and_cmd() {
    for argv in [pwsh(), vec!["cmd.exe".into()]] {
        let s = session();
        let (t, mut v) = shell(&s, &argv);
        ping_stopped_by(&s, &t, || {
            let out = s.json(&["interrupt", &t, "--timeout", "5"]);
            assert_eq!((out["key"].as_str(), out["outcome"].as_str()), (Some("ctrl+c"), Some("stopped")), "{out}");
        });
        ping_stopped_by(&s, &t, || {
            s.json(&["keys", &t, "ctrl+c"]);
        });
        ping_stopped_by(&s, &t, || v.typed(b"\x03"));
    }
}

/// `CSI > N … u` or `CSI = N … u` with N not 0 in `raw`: kitty key flags
/// set (every paint clears them with `CSI =0;1u`).
fn sets_kitty_flags(raw: &[u8]) -> bool {
    let raw = String::from_utf8_lossy(raw);
    raw.match_indices("\x1b[").any(|(i, _)| {
        let rest = &raw[i + 2..];
        let Some(params) = rest.strip_prefix('>').or_else(|| rest.strip_prefix('=')) else { return false };
        let end = params.find(|c: char| !c.is_ascii_digit() && c != ';').unwrap_or(params.len());
        let flags = params[..end].split(';').next().unwrap_or("");
        params[end..].starts_with('u') && flags.parse::<u32>().unwrap_or(0) != 0
    })
}

#[test]
fn only_nonzero_kitty_flags_count_as_set() {
    assert!(sets_kitty_flags(b"a\x1b[>1u") && sets_kitty_flags(b"\x1b[=5;1u"));
    assert!(!sets_kitty_flags(b"\x1b[>u\x1b[=0;1u\x1b[?1049h\x1b[=0;1u\x1b[?u\x1b[>0q\x1b[>4;2m"));
}

#[test]
fn shells_ask_for_win32_input_and_set_no_kitty_flags() {
    let powershell = vec!["powershell.exe".into(), "-NoLogo".into(), "-NoProfile".into()];
    for argv in [pwsh(), vec!["cmd.exe".into()], powershell] {
        let s = session();
        let (t, mut v) = shell(&s, &argv);
        s.json(&["send", &t, "echo typed-line"]);
        v.until("the echo", |v| v.text().matches("typed-line").count() >= 2);
        s.json(&["keys", &t, "esc", "up", "esc"]);
        v.drain(Duration::from_millis(500));
        assert!(String::from_utf8_lossy(&v.raw).contains("\x1b[?9001h"), "{}", argv[0]);
        assert!(!sets_kitty_flags(&v.raw), "{}: {:?}", argv[0], String::from_utf8_lossy(&v.raw));
        assert_eq!((v.screen.kitty_flags(), v.screen.other_kitty_flags()), (0, 0), "{}", argv[0]);
    }
}

/// A viewer's kitty flags: (the screen it shows, the other).
fn flags(v: &Viewer) -> (u8, u8) {
    (v.screen.kitty_flags(), v.screen.other_kitty_flags())
}

/// The pid the helper printed after `label` ("pushed", "parent").
fn printed(s: &Session, t: &str, label: &str) -> i64 {
    let screen = text(s, t);
    let at = screen.find(&format!("{label} ")).unwrap_or_else(|| panic!("{label}: {screen}")) + label.len() + 1;
    screen[at..].split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap()
}

fn kill(pid: i64) {
    let out = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// A viewer attached now, its first paint read.
fn fresh(s: &Session, t: &str, extra: Value) -> Viewer {
    let mut v = Viewer::attach(s, t, 100, 30, extra);
    v.until("the first paint", |v| v.text().contains("pushed"));
    v.drain(Duration::from_millis(300));
    v
}

/// A program that asked for kitty keys was killed: once pwsh is back in
/// front, both screens' flags are cleared, in the core and in viewers with
/// and without marks (which stay on the screen they show), and keys reach
/// pwsh as keys.
#[test]
fn kitty_flags_a_killed_program_left_are_cleared_when_pwsh_is_back() {
    let s = session();
    let (t, mut v) = shell(&s, &pwsh());
    let mut m = Viewer::attach(&s, &t, 100, 30, json!({"marks": true}));
    let shell_pid = program_pid(&s, &t);
    s.json(&["send", &t, &format!("& '{}' -u '{}' push alt", tool("python"), helper())]);
    for viewer in [&mut v, &mut m] {
        viewer.until("flags on both screens", |v| flags(v) == (3, 1) && v.text().contains("pushed"));
    }
    wait_until("the program in front", || front_pid(&s, &t) != shell_pid);
    // While it runs, they stay.
    v.drain(Duration::from_millis(800));
    assert_eq!(flags(&v), (3, 1));
    kill(printed(&s, &t, "pushed"));
    wait_until("pwsh back in front", || front_pid(&s, &t) == shell_pid);
    for viewer in [&mut v, &mut m] {
        viewer.until("flags cleared", |v| flags(v) == (0, 0));
        assert!(viewer.screen.alt_screen(), "a viewer stays on the alternate screen the program left it on");
    }
    // New viewers see the core's screens: no flags, and the screen the
    // others show (clearing switched nobody's).
    for extra in [json!({}), json!({"marks": true})] {
        let new = fresh(&s, &t, extra.clone());
        assert_eq!((flags(&new), new.screen.alt_screen()), ((0, 0), true), "{extra}");
    }
    m.drain(Duration::from_millis(300));
    assert_eq!((flags(&m), m.screen.alt_screen()), ((0, 0), true));
    // Esc and Ctrl+C reach pwsh as keys again, not as text.
    s.json(&["keys", &t, "esc"]);
    // Only the output reads "after-clear" (not the line, nor a prediction).
    s.json(&["send", &t, "echo ('after' + '-clear')"]);
    wait_until("the echo", || text(&s, &t).contains("after-clear"));
    ping_stopped_by(&s, &t, || {
        s.json(&["keys", &t, "ctrl+c"]);
    });
    let screen = text(&s, &t);
    assert!(!screen.contains("27u") && !screen.contains("99;5u"), "{screen}");
}

/// The program went back to the primary screen, its flags left on the
/// alternate one too: repaints carry those, and the clear reaches them.
#[test]
fn kitty_flags_left_on_the_alternate_screen_are_cleared_from_the_primary() {
    let s = session();
    let (t, mut v) = shell(&s, &pwsh());
    let mut m = Viewer::attach(&s, &t, 100, 30, json!({"marks": true}));
    let shell_pid = program_pid(&s, &t);
    s.json(&["send", &t, &format!("& '{}' -u '{}' push alt back", tool("python"), helper())]);
    for viewer in [&mut v, &mut m] {
        viewer.until("flags on both screens", |v| flags(v) == (1, 3) && v.text().contains("pushed"));
    }
    wait_until("the program in front", || front_pid(&s, &t) != shell_pid);
    for extra in [json!({}), json!({"marks": true})] {
        let new = fresh(&s, &t, extra.clone());
        assert_eq!((flags(&new), new.screen.alt_screen()), ((1, 3), false), "{extra}");
    }
    kill(printed(&s, &t, "pushed"));
    wait_until("pwsh back in front", || front_pid(&s, &t) == shell_pid);
    for viewer in [&mut v, &mut m] {
        viewer.until("flags cleared", |v| flags(v) == (0, 0));
        assert!(!viewer.screen.alt_screen());
    }
    for extra in [json!({}), json!({"marks": true})] {
        let new = fresh(&s, &t, extra.clone());
        assert_eq!((flags(&new), new.screen.alt_screen()), ((0, 0), false), "{extra}");
    }
}

/// The program in front started another that set the flags, and was killed
/// alone: while that one runs (sharing the console), the flags stay.
#[test]
fn kitty_flags_stay_while_a_program_their_setter_started_still_runs() {
    let s = session();
    let (t, mut v) = shell(&s, &pwsh());
    let shell_pid = program_pid(&s, &t);
    s.json(&["send", &t, &format!("& '{}' -u '{}' orphan", tool("python"), helper())]);
    v.until("the flags", |v| v.screen.kitty_flags() == 1 && v.text().contains("pushed"));
    wait_until("the program in front", || front_pid(&s, &t) != shell_pid);
    let (parent, child) = (printed(&s, &t, "parent"), printed(&s, &t, "pushed"));
    v.drain(Duration::from_millis(500));
    kill(parent);
    wait_until("pwsh back in front", || front_pid(&s, &t) == shell_pid);
    v.drain(Duration::from_millis(1500));
    assert_eq!(v.screen.kitty_flags(), 1, "its child still runs");
    kill(child);
    v.until("flags cleared", |v| v.screen.kitty_flags() == 0);
}
