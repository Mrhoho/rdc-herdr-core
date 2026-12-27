#![cfg(windows)]
//! After a resize, the core's screen is ConPTY's: a program on the console
//! reads back ConPTY's own rows and cursor, and what viewers see must be the
//! same. ConPTY says nothing about how it reflowed, and places everything
//! written later on the result.

mod common;

use common::framed::Viewer;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Rows without trailing blanks, and the cursor.
type Shown = (Vec<String>, (usize, usize));

/// A new viewer's screen: what the core's paint makes of it.
fn shown(viewer: &mut Viewer) -> Shown {
    viewer.screen.take_responses();
    viewer.screen.write(b"\x1b[6n");
    let reply = String::from_utf8(viewer.screen.take_responses()).unwrap();
    let (y, x) = reply.rsplit("\x1b[").next().unwrap().trim_end_matches('R').split_once(';').unwrap();
    let mut rows: Vec<String> = viewer.screen.screen_rows().iter().map(|r| r.trim_end().to_string()).collect();
    while rows.last().is_some_and(|r| r.is_empty()) {
        rows.pop();
    }
    (rows, (x.parse::<usize>().unwrap() - 1, y.parse::<usize>().unwrap() - 1))
}

struct Console {
    s: Session,
    t: String,
    dir: PathBuf,
    orders: usize,
    /// Its viewer sets the size.
    viewer: Viewer,
    size: (u16, u16),
}

impl Console {
    fn new(cols: u16, rows: u16) -> Console {
        let s = Session::new();
        let dir = s.root.join("orders");
        std::fs::create_dir_all(&dir).unwrap();
        let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("windows_resize_helper.py");
        let t = run(&s, &[&tool("python"), "-u", &helper.display().to_string(), &dir.display().to_string()]);
        let viewer = Viewer::attach(&s, &t, cols, rows, json!({}));
        Console { s, t, dir, orders: 0, viewer, size: (cols, rows) }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        resize(&mut self.viewer, cols, rows);
        self.size = (cols, rows);
    }

    /// Writes to the console; its screen once it has our size.
    fn write(&mut self, text: &str) -> Shown {
        self.orders += 1;
        let order = self.dir.join(self.orders.to_string());
        let what = json!({"write": text, "size": [self.size.0, self.size.1]});
        std::fs::write(order.with_extension("new"), what.to_string()).unwrap();
        std::fs::rename(order.with_extension("new"), &order).unwrap();
        let done = order.with_extension("done");
        let start = Instant::now();
        while !done.exists() {
            let (size, s) = (self.size, &self.s);
            assert!(start.elapsed() < Duration::from_secs(10), "no answer at {size:?}: {}", common::text(s, &self.t));
            std::thread::sleep(Duration::from_millis(5));
        }
        let answer: Value = serde_json::from_slice(&std::fs::read(&done).unwrap()).unwrap();
        let mut rows: Vec<String> =
            answer["rows"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect();
        while rows.last().is_some_and(|r| r.is_empty()) {
            rows.pop();
        }
        let at = |i: usize| answer["cursor"][i].as_u64().unwrap() as usize;
        (rows, (at(0), at(1)))
    }

    /// Writes, and checks that the core shows what ConPTY has.
    fn same(&mut self, text: &str) -> Result<(), String> {
        let want = self.write(text);
        let mut viewer = Viewer::attach(&self.s, &self.t, self.size.0, self.size.1, json!({"observe": true}));
        let start = Instant::now();
        loop {
            let got = shown(&mut viewer);
            if got == want {
                return Ok(());
            }
            if start.elapsed() > Duration::from_secs(3) {
                return Err(format!(
                    "ConPTY {:?}\n{}\ncore {:?}\n{}",
                    want.1,
                    want.0.join("\n"),
                    got.1,
                    got.0.join("\n")
                ));
            }
            viewer.drain(Duration::from_millis(5));
        }
    }

    fn history(&self) -> String {
        self.s.json(&["read", &self.t, "--lines", "5000"])["text"].as_str().unwrap().to_string()
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        let _ = std::fs::write(self.dir.join((self.orders + 1).to_string()), "");
    }
}

/// Enough to see what is wrong; each one waited for its screen in vain.
const ENOUGH: usize = 12;

fn assert_none(failed: &[String]) {
    assert!(failed.is_empty(), "{} or more differ:\n{}", failed.len(), failed.join("\n\n"));
}

fn resize(viewer: &mut Viewer, cols: u16, rows: u16) {
    let size = [cols.to_le_bytes(), rows.to_le_bytes()].concat();
    viewer.conn.send(viewer.channel, herdr_core::wire::RESIZE, &size);
}

/// A cleared screen at this size, as `cls` leaves it.
const CLEAR: &str = "\x1b[?1049l\x1b[r\x1b[0m\x1b[H\x1b[2J";

fn lines(n: usize) -> String {
    (0..n).map(|i| format!("line {i} of what a program wrote, 中文\r\n")).collect()
}

#[test]
fn the_screen_after_a_resize_is_conptys() {
    let table =
        |n: usize| (0..n).map(|i| format!("\x1b[44m{:<100}\x1b[0m\r\n", format!("cell {i}"))).collect::<String>();
    let screens = [
        ("short", "one\r\ntwo\r\n> ".to_string()),
        ("history", lines(30) + "> "),
        ("half a line", lines(30) + &"abcdefghij".repeat(20)),
        ("a table padded to the edge", table(20) + "> "),
        ("exact rows", "0123456789".repeat(10) + "\r\n" + &"0123456789".repeat(10) + "\r\n> "),
        ("about to wrap", lines(12) + &"0123456789".repeat(10)),
        ("wide at the edge", format!("{}x中\r\n> ", "中".repeat(49)) + &lines(9)),
        ("a wide line", "中文".repeat(80) + "\r\n> "),
        ("text below the cursor", lines(9) + "\x1b[3;5H"),
        ("a cursor far below the text", "one\x1b[9;60H".to_string()),
        ("a cursor in blanks", lines(3) + "\x1b[2;90H"),
        ("a scroll region", lines(30) + "\x1b[2;5r\x1b[5;1H"),
        ("after cls", lines(30) + "\x1b[H\x1b[2J\x1b[3J> "),
    ];
    let sizes: [&[(u16, u16)]; 14] = [
        &[(100, 30)],
        &[(100, 6)],
        &[(46, 12)],
        &[(140, 12)],
        &[(46, 40)],
        &[(40, 24)],
        &[(140, 5)],
        &[(140, 40)],
        &[(33, 7)],
        &[(100, 12)],
        &[(46, 40), (100, 12)],
        &[(80, 11), (60, 10), (40, 9), (21, 8), (60, 20), (100, 12)],
        &[(20, 3), (100, 12)],
        &[(99, 12), (101, 13)],
    ];
    // One console each; four at a time.
    let failed = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for part in screens.chunks(4) {
            let (failed, sizes) = (&failed, &sizes);
            scope.spawn(move || {
                let mut c = Console::new(100, 12);
                for (name, text) in part {
                    for sizes in sizes {
                        if failed.lock().unwrap().len() >= ENOUGH {
                            return;
                        }
                        c.resize(100, 12);
                        let check = |what: &str, result: Result<(), String>| {
                            if let Err(e) = result {
                                failed.lock().unwrap().push(format!("{name}, {sizes:?}, {what}:\n{e}"));
                            }
                        };
                        check("before", c.same(&format!("{CLEAR}{text}")));
                        for size in *sizes {
                            c.resize(size.0, size.1);
                            check(&format!("at {size:?}"), c.same(""));
                        }
                        check("written after", c.same("typed\x1b[2;3Hhere\x1b[99;1H\r\nmore"));
                    }
                }
            });
        }
    });
    assert_none(&failed.into_inner().unwrap());
}

/// Sizes in a row while a program writes, as a window edge is dragged: the
/// history has every line once, in order.
#[test]
fn history_is_whole_after_many_resizes() {
    let mut c = Console::new(100, 20);
    let (mut n, mut text) = (0, String::new());
    for i in 0..30u16 {
        text.clear();
        for _ in 0..7 {
            text += &format!("line-{n} {}\r\n", "x".repeat(n % 50));
            n += 1;
        }
        c.same(&text).unwrap();
        for step in 0..3 {
            c.resize(100 - 2 * i - step, 12 + (i * 5 + step) % 17);
        }
        c.same("").unwrap();
    }
    let all = c.history();
    let found: Vec<&str> = all.split_whitespace().filter(|w| w.starts_with("line-")).collect();
    let want: Vec<String> = (0..n).map(|i| format!("line-{i}")).collect();
    assert_eq!(found, want, "{all}");
}

/// Random screens and sizes; the seed of a case that differs is in its message.
#[test]
fn random_screens_after_resizes_are_conptys() {
    let failed = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for part in 0..4u64 {
            let failed = &failed;
            scope.spawn(move || {
                let mut c = Console::new(30, 8);
                for case in 0..80 {
                    let seed = part * 1000 + case;
                    if failed.lock().unwrap().len() >= ENOUGH {
                        return;
                    }
                    if let Err(e) = random_case(&mut c, seed) {
                        failed.lock().unwrap().push(format!("seed {seed}: {e}"));
                    }
                }
            });
        }
    });
    assert_none(&failed.into_inner().unwrap());
}

fn random_case(c: &mut Console, seed: u64) -> Result<(), String> {
    let mut state = (seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % n
    };
    let (cols, rows) = (3 + next(30), 2 + next(9));
    c.resize(cols as u16, rows as u16);
    let mut text = CLEAR.to_string();
    // Text below the cursor can be lost; where that cuts a line before a wide
    // character, our screen can't keep the blank it left (conpty.rs).
    let moved = next(3) == 0;
    for _ in 0..next(12) {
        for i in 0..next(4 * cols) {
            match next(9) {
                0 | 1 => text.push(' '),
                2 if !moved => text.push('中'),
                3 => text += &format!("\x1b[4{}m", next(8)),
                4 => text += "\x1b[0m",
                _ => text.push(char::from(b'a' + (i % 26) as u8)),
            }
        }
        text += ["\r\n", "\x1b[0m\r\n", "\r\n\r\n", "\x1b[K"][next(4)];
    }
    if moved {
        text += &format!("\x1b[{};{}H", 1 + next(rows), 1 + next(cols));
    }
    let log = |what: &str, e: String| format!("{cols}x{rows} {text:?} {what}\n{e}");
    c.same(&text).map_err(|e| log("before", e))?;
    let mut sizes = Vec::new();
    for _ in 0..1 + next(3) {
        sizes.push((3 + next(40) as u16, 2 + next(13) as u16));
        let (cols, rows) = sizes[sizes.len() - 1];
        c.resize(cols, rows);
        c.same("").map_err(|e| log(&format!("{sizes:?}"), e))?;
    }
    c.same("typed\r\nnext").map_err(|e| log(&format!("{sizes:?}, then written"), e))
}

/// The next core takes the terminal over. After a crash it only has the last
/// output to go by, and makes the program draw again by resizing it.
#[test]
fn a_new_cores_screen_is_conptys() {
    for crash in [true, false] {
        let mut c = Console::new(100, 12);
        c.same(&(lines(30) + "> ")).unwrap();
        if crash {
            let pid = c.s.json(&["server", "status"])["pid"].to_string();
            let out = std::process::Command::new("taskkill").args(["/F", "/PID", &pid]).output().unwrap();
            assert!(out.status.success(), "{out:?}");
            wait_until("the core gone", || !c.s.connect_ok());
        } else {
            c.s.json(&["server", "restart"]);
        }
        c.viewer = Viewer::attach(&c.s, &c.t, 100, 12, json!({}));
        std::thread::sleep(Duration::from_millis(500));
        c.same("").unwrap_or_else(|e| panic!("crash: {crash}\n{e}"));
        for (cols, rows) in [(46, 40), (100, 12)] {
            c.resize(cols, rows);
            c.same("").unwrap_or_else(|e| panic!("crash: {crash}, {cols}x{rows}\n{e}"));
            c.same("typed\r\n> ").unwrap_or_else(|e| panic!("crash: {crash}, {cols}x{rows}, written after\n{e}"));
        }
    }
}

/// Full-screen programs have a screen of their own; the one behind it is
/// resized once, when they leave.
#[test]
fn the_alternate_screen_and_the_one_behind_it_are_conptys() {
    let mut c = Console::new(100, 12);
    let mut failed = Vec::new();
    let full = |rows: u16| (1..=rows).map(|y| format!("\x1b[{y};1Hrow {y} of a full screen")).collect::<String>();
    let sizes: [&[(u16, u16)]; 7] = [
        &[(100, 30)],
        &[(100, 5)],
        &[(46, 40)],
        &[(12, 5)],
        &[(40, 30), (100, 12)],
        &[(20, 4), (60, 8), (140, 40)],
        &[(20, 4), (100, 12)],
    ];
    for cursor in [1, 7, 12] {
        for sizes in sizes {
            if failed.len() >= ENOUGH {
                break;
            }
            c.resize(100, 12);
            let mut check = |what: &str, result: Result<(), String>| {
                if let Err(e) = result {
                    failed.push(format!("cursor on {cursor}, {sizes:?}, {what}:\n{e}"));
                }
            };
            check("before", c.same(&format!("{CLEAR}{}> vim", lines(30))));
            check("inside", c.same(&format!("\x1b[?1049h{}\x1b[{cursor};3H", full(12))));
            for size in sizes {
                c.resize(size.0, size.1);
                check(&format!("inside at {size:?}"), c.same(""));
            }
            check("written inside", c.same("typed"));
            check("back", c.same("\x1b[?1049l"));
            check("written after", c.same("typed\r\nmore"));
        }
    }
    assert_none(&failed);
}

/// What a person sees: a shell with output, a resize, then typing.
#[test]
fn typing_after_a_resize_is_at_the_prompt() {
    let sizes = [(46, 40), (40, 24), (140, 40), (60, 8), (200, 12)];
    // What starts it with a short prompt, what writes 20 lines, its prompt.
    let shells = [
        (
            &["powershell.exe", "-NoLogo", "-NoProfile", "-NoExit", "-Command", "function prompt { 'PS> ' }"][..],
            "0..19 | % { \"out $_ 中文 \" + 'x' * 30 }\r",
            "PS>",
        ),
        (
            &["cmd.exe", "/k", "prompt $G"],
            "for /L %i in (0,1,19) do @echo out %i abcdefghijklmnopqrstuvwxyz0123456789\r",
            ">",
        ),
    ];
    std::thread::scope(|scope| {
        for (shell, command, prompt) in &shells {
            scope.spawn(move || {
                let s = Session::new();
                let t = run(&s, shell);
                let mut viewer = Viewer::attach(&s, &t, 140, 12, json!({}));
                // A prompt with nothing after it on the cursor's row.
                let ready = |rows: &Shown| rows.0.get(rows.1.1).is_some_and(|r| r.trim_end() == *prompt);
                let look = |cols, rows| {
                    let mut v = Viewer::attach(&s, &t, cols, rows, json!({"observe": true}));
                    v.drain(Duration::from_millis(100));
                    shown(&mut v)
                };
                wait_until_for("a prompt", Duration::from_secs(60), || ready(&look(140, 12)));
                viewer.typed(command.as_bytes());
                wait_until("its output", || {
                    let now = look(140, 12);
                    ready(&now) && now.0.iter().any(|r| r.starts_with("out 19"))
                });
                for (cols, rows) in sizes {
                    resize(&mut viewer, 140, 12);
                    std::thread::sleep(Duration::from_millis(300));
                    resize(&mut viewer, cols, rows);
                    std::thread::sleep(Duration::from_millis(500));
                    let before = look(cols, rows);
                    assert!(ready(&before), "{shell:?} at {cols}x{rows}: {before:#?}");
                    viewer.typed(b"echo typed-here");
                    let (at, start) = (before.1.1, Instant::now());
                    let mut now = before.clone();
                    while !now.0[at..].concat().ends_with("here") && start.elapsed() < Duration::from_secs(5) {
                        now = look(cols, rows);
                    }
                    let row = now.0[at].replacen(prompt, "", 1);
                    assert_eq!(row.trim_start(), "echo typed-here", "{shell:?} at {cols}x{rows}: {now:#?}");
                    assert_eq!(now.0[..at], before.0[..at], "{shell:?} at {cols}x{rows}");
                    // Esc clears the line in both.
                    viewer.typed(b"\x1b");
                    wait_until("an empty line", || ready(&look(cols, rows)));
                }
                let all = s.json(&["read", &t, "--lines", "5000"])["text"].as_str().unwrap().to_string();
                let found: Vec<&str> = all.lines().filter(|l| l.starts_with("out ")).collect();
                assert_eq!(found.len(), 20, "every line once: {all}");
            });
        }
    });
}
