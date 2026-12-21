//! Experiments, not a test suite: what reaches a viewer and a program through
//! the terminal layer (ConPTY on Windows, a PTY on Linux), recorded rather
//! than asserted so one run fills the whole table. Ignored unless asked for:
//! `cargo test --test h7_probe -- --ignored --nocapture --test-threads 1`.
//! Results: JSON in `H7_OUT` (default: the temp folder). The helper program is
//! tests/h7_probe_helper.py, run by `H7_PYTHON` (default: python3 / python).

#![allow(clippy::type_complexity)]

use herdr_core::wire;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");
const HELPER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/h7_probe_helper.py");

fn python() -> String {
    std::env::var("H7_PYTHON").unwrap_or_else(|_| if cfg!(windows) { "python".into() } else { "python3".into() })
}

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("H7_OUT").map_or_else(|| std::env::temp_dir().join("h7-out"), PathBuf::from);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn os() -> &'static str {
    std::env::consts::OS
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Bytes with escapes made visible, for the tables.
fn shown(b: &[u8]) -> String {
    let mut s = String::new();
    for c in String::from_utf8_lossy(b).chars() {
        match c {
            '\x1b' => s.push_str("\\e"),
            '\x07' => s.push_str("\\a"),
            '\r' => s.push_str("\\r"),
            '\n' => s.push_str("\\n"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => s.push_str(&format!("\\x{:02x}", c as u32)),
            c => s.push(c),
        }
    }
    s
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

struct Session {
    name: String,
    root: PathBuf,
}

impl Session {
    fn new() -> Session {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!("h7s{}", N.fetch_add(1, Ordering::Relaxed));
        // H7_ROOT: a short base where the temp folder's path is too long for a socket.
        let base = std::env::var_os("H7_ROOT").map_or_else(std::env::temp_dir, PathBuf::from);
        let root = base.join(&name);
        let _ = std::fs::remove_dir_all(&root);
        for d in ["state", "config", "run"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        Session { name, root }
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&self.root)
            .env("HC_SESSION", &self.name)
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("HC_SETTLE_MS", "0")
            .env_remove("HC_TERMINAL_ID")
            .env_remove("HC_SOCKET")
            .env_remove("SSH_CONNECTION")
            .env_remove("SSH_CLIENT")
            .env_remove("SSH_TTY");
        if cfg!(unix) {
            cmd.env("XDG_RUNTIME_DIR", self.root.join("run"));
        }
        cmd
    }

    fn out(&self, args: &[&str]) -> String {
        let o = self.cmd().args(args).stdin(Stdio::null()).output().unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.cmd().args(["server", "stop"]).stdin(Stdio::null()).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

type Frame = (Instant, u32, u8, Vec<u8>);

/// A framed connection through `connect` (stdin/stdout), same on both systems.
struct Conn {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Frame>,
    next: u64,
    stash: VecDeque<Frame>,
}

impl Conn {
    fn open(s: &Session) -> Conn {
        s.out(&["server", "start"]);
        let mut child = s.cmd().arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":0,"method":"hello","params":{{"framed":true}}}}"#).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            loop {
                let mut h = [0u8; wire::HEADER];
                if out.read_exact(&mut h).is_err() {
                    return;
                }
                let Ok((ch, kind, len)) = wire::decode_header(&h) else { return };
                let mut p = vec![0; len];
                if out.read_exact(&mut p).is_err() {
                    return;
                }
                if tx.send((Instant::now(), ch, kind, p)).is_err() {
                    return;
                }
            }
        });
        Conn { child, stdin, rx, next: 1, stash: VecDeque::new() }
    }

    fn send(&mut self, ch: u32, kind: u8, payload: &[u8]) {
        self.stdin.write_all(&wire::encode(ch, kind, payload)).unwrap();
        self.stdin.flush().unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(0, wire::DATA, req.to_string().as_bytes());
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let f = self.rx.recv_timeout(left).unwrap_or_else(|_| panic!("no reply to {method}"));
            if f.1 == 0 && f.2 == wire::DATA {
                let v: Value = serde_json::from_slice(&f.3).unwrap();
                if v["id"] == id {
                    return v;
                }
            }
            self.stash.push_back(f);
        }
    }

    /// The next frame on `ch` (stashed first), within `timeout`.
    fn next_on(&mut self, ch: u32, timeout: Duration) -> Option<Frame> {
        if let Some(i) = self.stash.iter().position(|f| f.1 == ch) {
            return self.stash.remove(i);
        }
        let end = Instant::now() + timeout;
        loop {
            let left = end.checked_duration_since(Instant::now())?;
            let f = self.rx.recv_timeout(left).ok()?;
            if f.1 == ch {
                return Some(f);
            }
            self.stash.push_back(f);
        }
    }

    /// DATA on `ch` until `needle` shows up (Some(arrival)) or `timeout`;
    /// everything read is appended to `buf` and credited back.
    fn until(&mut self, ch: u32, buf: &mut Vec<u8>, needle: &[u8], timeout: Duration) -> Option<Instant> {
        let end = Instant::now() + timeout;
        let start = buf.len().saturating_sub(needle.len());
        if find(&buf[start..], needle).is_some() {
            return Some(Instant::now());
        }
        loop {
            let left = end.checked_duration_since(Instant::now())?;
            let f = self.next_on(ch, left)?;
            if f.2 == wire::DATA {
                let from = buf.len().saturating_sub(needle.len());
                buf.extend_from_slice(&f.3);
                self.send(ch, wire::CREDIT, &(f.3.len() as u32).to_le_bytes());
                if find(&buf[from..], needle).is_some() {
                    return Some(f.0);
                }
            }
        }
    }

    /// Everything on `ch` for `d`.
    fn drain(&mut self, ch: u32, buf: &mut Vec<u8>, d: Duration) {
        let _ = self.until(ch, buf, b"\x00never\x00", d);
    }

    fn run(&mut self, argv: &[String], cols: u16, rows: u16) -> String {
        let r = self.call("terminal.run", json!({"argv": argv, "cols": cols, "rows": rows, "wait": false}));
        r["result"]["address"].as_str().unwrap_or_else(|| panic!("run: {r}")).to_string()
    }

    fn attach(&mut self, t: &str, cols: u16, rows: u16) -> u32 {
        let r = self.call("terminal.attach", json!({"terminal": t, "cols": cols, "rows": rows}));
        r["result"]["channel"].as_u64().unwrap_or_else(|| panic!("attach: {r}")) as u32
    }

    fn keys(&mut self, ch: u32, bytes: &[u8]) {
        self.send(ch, wire::DATA, bytes);
    }

    fn kill(&mut self, t: &str) {
        self.call("terminal.kill", json!({"terminal": t}));
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn helper(args: &[&str]) -> Vec<String> {
    let mut v = vec![python(), "-u".into(), HELPER.into()];
    v.extend(args.iter().map(|s| s.to_string()));
    v
}

fn save(name: &str, v: &Value) {
    let path = out_dir().join(format!("{name}-{}.json", os()));
    std::fs::write(&path, serde_json::to_string_pretty(v).unwrap()).unwrap();
    println!("== {name} ({}) -> {}\n{}", os(), path.display(), serde_json::to_string_pretty(v).unwrap());
}

/// Program output → viewer: each sequence in its own terminal. Records whether
/// the exact bytes reached the live attach stream, what stood between BEGIN and
/// END, whether a fresh attach's first paint carries it, and `terminal.get`.
#[test]
#[ignore]
fn h7_output_sequences() {
    let st = "\x1b\\";
    let cases: Vec<(&str, String)> = vec![
        ("osc52_clipboard", "\x1b]52;c;aDctMGE=\x07".into()),
        ("osc7_cwd", format!("\x1b]7;file://h7host/C:/h7/dir{st}")),
        ("osc0_title", "\x1b]0;h7-title-zero\x07".into()),
        ("osc2_title", "\x1b]2;h7-title-two\x07".into()),
        ("osc9_notify", "\x1b]9;h7-notify-nine\x07".into()),
        ("osc777_notify", "\x1b]777;notify;h7-title;h7-body\x07".into()),
        ("osc133_marks", "\x1b]133;A\x07$ \x1b]133;B\x07".into()),
        ("osc8_link", format!("\x1b]8;;https://example.invalid/h7{st}link\x1b]8;;{st}")),
        ("osc7501_status", format!("\x1b]7501;state=working{st}")),
        ("dec2004_paste_on", "\x1b[?2004h".into()),
        ("dec1000_mouse_on", "\x1b[?1000h".into()),
        ("dec1006_sgr_mouse_on", "\x1b[?1006h".into()),
        ("dec1004_focus_on", "\x1b[?1004h".into()),
        ("kitty_keys_push", "\x1b[>1u".into()),
        ("dec2026_sync_on", "\x1b[?2026h".into()),
        ("decscusr_bar", "\x1b[5 q".into()),
        ("wide_chars", "中文テスト😀".into()),
    ];
    let s = Session::new();
    let mut c = Conn::open(&s);
    let mut rows = Vec::new();
    for (name, seq) in &cases {
        let t = c.run(&helper(&["emit", &hex(seq.as_bytes())]), 80, 24);
        let ch = c.attach(&t, 80, 24);
        let mut live = Vec::new();
        let ready = c.until(ch, &mut live, b"ready", Duration::from_secs(20)).is_some();
        let first_paint_9001 = find(&live, b"\x1b[?9001h").is_some();
        let painted = live.len();
        c.keys(ch, b"\r");
        let ended = c.until(ch, &mut live, b"END", Duration::from_secs(10)).is_some();
        c.drain(ch, &mut live, Duration::from_millis(500));
        let after = &live[painted..];
        let between = match (find(after, b"BEGIN"), find(after, b"END")) {
            (Some(a), Some(b)) if b > a => after[a + 5..b].to_vec(),
            _ => after.to_vec(),
        };
        let exact = find(after, seq.as_bytes()).is_some();
        // A second viewer: does the core's model replay it?
        let mut c2 = Conn::open(&s);
        let ch2 = c2.attach(&t, 80, 24);
        let mut paint = Vec::new();
        c2.drain(ch2, &mut paint, Duration::from_millis(800));
        drop(c2);
        let get = c.call("terminal.get", json!({"terminal": t}))["result"].clone();
        let read = c.call("terminal.read", json!({"terminal": t}))["result"]["text"].clone();
        rows.push(json!({
            "case": name, "sent": shown(seq.as_bytes()), "ready": ready, "ended": ended,
            "exact_in_live_stream": exact, "between_begin_end": shown(&between),
            "in_fresh_paint": find(&paint, seq.as_bytes()).is_some(),
            "first_paint_has_9001h": first_paint_9001,
            "title": get["title"], "cwd": get["cwd"], "status": get["status"],
            "records": get["records"], "notify": get["notify"],
            "screen_tail": read.as_str().map(|t| t.lines().rev().take(4).collect::<Vec<_>>().join(" | ")),
        }));
        c.kill(&t);
    }
    save("output-sequences", &json!(rows));
}

/// Program query → reply: what the program reads back after writing a query.
#[test]
#[ignore]
fn h7_query_replies() {
    let cases: Vec<(&str, &str)> = vec![
        ("osc10_fg", "\x1b]10;?\x07"),
        ("osc11_bg", "\x1b]11;?\x07"),
        ("osc4_palette1", "\x1b]4;1;?\x07"),
        ("da1", "\x1b[c"),
        ("dsr_cursor", "\x1b[6n"),
        ("kitty_query", "\x1b[?u"),
        ("decrqm_2004", "\x1b[?2004$p"),
        ("xtversion", "\x1b[>0q"),
    ];
    let s = Session::new();
    let mut c = Conn::open(&s);
    let mut rows = Vec::new();
    for (name, q) in cases {
        let log = s.root.join(format!("q-{name}.hex"));
        let t = c.run(&helper(&["query", &hex(q.as_bytes()), &log.display().to_string()]), 80, 24);
        let ch = c.attach(&t, 80, 24);
        let mut live = Vec::new();
        let ready = c.until(ch, &mut live, b"ready", Duration::from_secs(20)).is_some();
        c.keys(ch, b"x");
        let done = c.until(ch, &mut live, b"DONE", Duration::from_secs(10)).is_some();
        let got = std::fs::read_to_string(&log).unwrap_or_default();
        let bytes: Vec<u8> =
            (0..got.len() / 2).filter_map(|i| u8::from_str_radix(&got[2 * i..2 * i + 2], 16).ok()).collect();
        rows.push(
            json!({"case": name, "query": shown(q.as_bytes()), "ready": ready, "done": done, "reply": shown(&bytes)}),
        );
        c.kill(&t);
    }
    save("query-replies", &json!(rows));
}

/// Keys from a viewer → console input records the program reads (Windows), as
/// VT bytes and as win32-input-mode (9001) sequences, in both console input modes.
#[cfg(windows)]
#[test]
#[ignore]
fn h7_key_matrix() {
    // (name, VT bytes a viewer sends today, (vk, scan, char, control state)).
    const SHIFT: u32 = 0x10;
    const LCTRL: u32 = 0x08;
    const LALT: u32 = 0x02;
    const ENH: u32 = 0x100;
    let cases: Vec<(&str, &[u8], (u32, u32, u32, u32))> = vec![
        ("a", b"a", (0x41, 0x1e, 0x61, 0)),
        ("Enter", b"\r", (0x0d, 0x1c, 13, 0)),
        ("Shift+Enter", b"\r", (0x0d, 0x1c, 13, SHIFT)),
        ("Shift+Enter kitty CSI 13;2u", b"\x1b[13;2u", (0x0d, 0x1c, 13, SHIFT)),
        ("Shift+Enter modifyOtherKeys", b"\x1b[27;2;13~", (0x0d, 0x1c, 13, SHIFT)),
        ("Ctrl+Enter", b"\n", (0x0d, 0x1c, 10, LCTRL)),
        ("Alt+Enter", b"\x1b\r", (0x0d, 0x1c, 13, LALT)),
        ("Tab", b"\t", (0x09, 0x0f, 9, 0)),
        ("Shift+Tab", b"\x1b[Z", (0x09, 0x0f, 9, SHIFT)),
        ("Backspace", b"\x7f", (0x08, 0x0e, 8, 0)),
        ("Ctrl+Backspace", b"\x08", (0x08, 0x0e, 0x7f, LCTRL)),
        ("Alt+Backspace", b"\x1b\x7f", (0x08, 0x0e, 8, LALT)),
        ("Esc", b"\x1b", (0x1b, 0x01, 27, 0)),
        ("Ctrl+C", b"\x03", (0x43, 0x2e, 3, LCTRL)),
        ("Ctrl+Space", b"\x00", (0x20, 0x39, 0, LCTRL)),
        ("Ctrl+/", b"\x1f", (0xbf, 0x35, 0x1f, LCTRL)),
        ("Alt+x", b"\x1bx", (0x58, 0x2d, 0x78, LALT)),
        ("Up", b"\x1b[A", (0x26, 0x48, 0, ENH)),
        ("Shift+Up", b"\x1b[1;2A", (0x26, 0x48, 0, ENH | SHIFT)),
        ("Ctrl+Left", b"\x1b[1;5D", (0x25, 0x4b, 0, ENH | LCTRL)),
        ("Alt+Left", b"\x1b[1;3D", (0x25, 0x4b, 0, ENH | LALT)),
        ("Home", b"\x1b[H", (0x24, 0x47, 0, ENH)),
        ("Delete", b"\x1b[3~", (0x2e, 0x53, 0, ENH)),
        ("F1", b"\x1bOP", (0x70, 0x3b, 0, 0)),
        ("Shift+F5", b"\x1b[15;2~", (0x74, 0x3f, 0, SHIFT)),
        ("CJK 中", "中".as_bytes(), (0, 0, 0x4e2d, 0)),
    ];
    let s = Session::new();
    let mut c = Conn::open(&s);
    let mut all = serde_json::Map::new();
    for mode in ["console", "vt"] {
        let log = s.root.join(format!("keys-{mode}.jsonl"));
        let t = c.run(&helper(&["keys", &log.display().to_string(), mode]), 80, 24);
        let ch = c.attach(&t, 80, 24);
        let mut live = Vec::new();
        c.until(ch, &mut live, b"ready", Duration::from_secs(20));
        let first_paint_9001 = find(&live, b"\x1b[?9001h").is_some();
        let mut seen = 0usize;
        let mut take = |c: &mut Conn, ch: u32, live: &mut Vec<u8>| -> Vec<Value> {
            c.drain(ch, live, Duration::from_millis(600));
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let new: Vec<Value> =
                lines[seen.min(lines.len())..].iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
            seen = lines.len();
            new
        };
        take(&mut c, ch, &mut live);
        let mut rows = Vec::new();
        for (name, vt, (vk, sc, uc, cs)) in &cases {
            c.keys(ch, vt);
            let as_vt = take(&mut c, ch, &mut live);
            let w32 = format!("\x1b[{vk};{sc};{uc};1;{cs};1_\x1b[{vk};{sc};{uc};0;{cs};1_");
            c.keys(ch, w32.as_bytes());
            let as_w32 = take(&mut c, ch, &mut live);
            rows.push(json!({"key": name, "vt_sent": shown(vt), "records_from_vt": as_vt,
                "w32_sent": shown(w32.as_bytes()), "records_from_w32": as_w32}));
        }
        all.insert(mode.into(), json!({"first_paint_has_9001h": first_paint_9001, "rows": rows}));
        c.kill(&t);
    }
    save("key-matrix", &Value::Object(all));
}

/// 20 resizes after 300 lines: is every line in history once and in order?
#[test]
#[ignore]
fn h7_resize_history() {
    let s = Session::new();
    let mut c = Conn::open(&s);
    let mut rows = Vec::new();
    for width in [70u32, 30] {
        let t = c.run(&helper(&["lines", "300", &width.to_string()]), 100, 30);
        let ch = c.attach(&t, 100, 30);
        let mut live = Vec::new();
        let done = c.until(ch, &mut live, b"LINES-DONE", Duration::from_secs(30)).is_some();
        c.drain(ch, &mut live, Duration::from_millis(1500));
        let count = |text: &str| -> (usize, usize, usize, bool) {
            let mut seen = std::collections::BTreeMap::<u32, usize>::new();
            let mut order = Vec::new();
            for w in text.split("line-").skip(1) {
                if let Ok(n) = w.get(..4).unwrap_or("").parse::<u32>() {
                    *seen.entry(n).or_default() += 1;
                    order.push(n);
                }
            }
            let missing = (1..=300).filter(|n| !seen.contains_key(n)).count();
            let dups = seen.values().filter(|&&k| k > 1).count();
            (seen.len(), missing, dups, order.windows(2).all(|w| w[0] <= w[1]))
        };
        let read = |c: &mut Conn| -> Value {
            c.call("terminal.read", json!({"terminal": t, "lines": 5000}))["result"].clone()
        };
        let before = read(&mut c);
        let sizes = [(80u16, 24u16), (120, 40), (60, 20), (100, 30), (40, 15)];
        for i in 0..20 {
            let (w, h) = sizes[i % sizes.len()];
            let mut p = Vec::new();
            p.extend_from_slice(&w.to_le_bytes());
            p.extend_from_slice(&h.to_le_bytes());
            c.send(ch, wire::RESIZE, &p);
            c.drain(ch, &mut live, Duration::from_millis(150));
        }
        // The last of the 20 was 40x15: did the terminal take it?
        let took = c.call("terminal.get", json!({"terminal": t}))["result"].clone();
        let size_after_20 = json!({"cols": took["cols"], "rows": took["rows"]});
        c.send(ch, wire::RESIZE, &[100, 0, 30, 0]);
        c.drain(ch, &mut live, Duration::from_millis(2500));
        let after = read(&mut c);
        let b = count(before["text"].as_str().unwrap_or(""));
        let a = count(after["text"].as_str().unwrap_or(""));
        rows.push(json!({
            "line_width": width, "printed": done, "size_after_20": size_after_20,
            "before": {"why": before["why"], "complete": before["complete"], "unique": b.0, "missing": b.1, "duplicated": b.2, "in_order": b.3},
            "after_20_resizes": {"why": after["why"], "complete": after["complete"], "unique": a.0, "missing": a.1, "duplicated": a.2, "in_order": a.3},
            "after_text_head": after["text"].as_str().map(|t| t.lines().take(3).collect::<Vec<_>>().join(" | ")),
        }));
        c.kill(&t);
    }
    save("resize-history", &json!(rows));
}

/// Key → echo on the live attach stream, 200 times (a hosted runner: indicative).
#[test]
#[ignore]
fn h7_echo_latency() {
    let s = Session::new();
    let mut c = Conn::open(&s);
    let t = c.run(&helper(&["echo"]), 80, 24);
    let ch = c.attach(&t, 80, 24);
    let mut live = Vec::new();
    c.until(ch, &mut live, b"ready", Duration::from_secs(20));
    c.drain(ch, &mut live, Duration::from_millis(500));
    let mut ms = Vec::new();
    let mut lost = 0;
    for i in 0..200u32 {
        let b = [b'a' + (i % 26) as u8, b'0' + (i % 10) as u8];
        live.clear();
        let t0 = Instant::now();
        c.keys(ch, &b);
        match c.until(ch, &mut live, &b, Duration::from_secs(2)) {
            Some(at) => ms.push(at.duration_since(t0).as_secs_f64() * 1000.0),
            None => lost += 1,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f64| ms.get(((ms.len() as f64 - 1.0) * p).round() as usize).copied();
    c.kill(&t);
    save(
        "echo-latency",
        &json!({"samples": ms.len(), "lost": lost, "p50_ms": pct(0.5), "p90_ms": pct(0.9), "p99_ms": pct(0.99), "max_ms": ms.last()}),
    );
}

#[allow(dead_code)]
fn unused(_: &Path) {}
