//! The end of a framed caller's input (Unix: it half-closes; Windows: END,
//! as a pipe can't): the core answers every request it already read, sends
//! what it queued, then closes. The same cases on every system.

mod common;

use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::time::Duration;

const HELLO: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"framed\":true}}\n";

fn connect(s: &Session) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    s.json(&["server", "start"]);
    let mut child = s.cmd().arg("connect").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    (child, stdin, stdout)
}

fn status_request(id: u64) -> Vec<u8> {
    let req = json!({"jsonrpc": "2.0", "id": id, "method": "server.status"});
    herdr_core::wire::encode(0, herdr_core::wire::DATA, req.to_string().as_bytes())
}

/// The hello's reply: whether the core reads END.
fn hello_reply(stdout: &mut BufReader<ChildStdout>) -> bool {
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let hello: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(hello["result"]["framed"], true, "{hello}");
    hello["result"]["features"].as_array().unwrap().contains(&json!("input-end"))
}

/// The next frame's channel, kind and payload, or None at the end.
fn frame(stdout: &mut BufReader<ChildStdout>) -> Option<(u32, u8, Vec<u8>)> {
    let mut header = [0u8; herdr_core::wire::HEADER];
    stdout.read_exact(&mut header).ok()?;
    let (channel, kind, len) = herdr_core::wire::decode_header(&header).unwrap();
    let mut payload = vec![0; len];
    stdout.read_exact(&mut payload).unwrap();
    Some((channel, kind, payload))
}

fn reply_id(payload: &[u8]) -> u64 {
    serde_json::from_slice::<Value>(payload).unwrap()["id"].as_u64().unwrap()
}

/// `connect` exits, and with success, soon after its input ended.
fn exits(mut child: Child) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(child.wait()));
    let status = rx.recv_timeout(Duration::from_secs(20)).expect("connect did not exit after its input ended");
    assert!(status.unwrap().success());
}

/// The goodbye a caller sends right after its last requests: every one of
/// them is answered before the connection closes.
#[test]
fn requests_sent_just_before_the_input_ended_are_all_answered() {
    let s = Session::new();
    let (child, mut stdin, mut stdout) = connect(&s);
    let mut all = HELLO.to_vec();
    for id in 2..202 {
        all.extend(status_request(id));
    }
    stdin.write_all(&all).unwrap();
    drop(stdin);
    // Read only now: nothing was read while they were sent.
    hello_reply(&mut stdout);
    let mut ids = Vec::new();
    while let Some((channel, kind, payload)) = frame(&mut stdout) {
        assert_eq!((channel, kind), (0, herdr_core::wire::DATA));
        ids.push(reply_id(&payload));
    }
    ids.sort();
    assert_eq!(ids.len(), 200, "replies that arrived: {}", ids.len());
    assert_eq!(ids, (2..202).collect::<Vec<u64>>());
    exits(child);
}

/// A caller that read every reply and then closes its input sees `connect`
/// exit cleanly with nothing more after them.
#[test]
fn a_framed_caller_that_read_its_replies_ends_cleanly_when_its_input_ends() {
    let s = Session::new();
    let (child, mut stdin, mut stdout) = connect(&s);
    stdin.write_all(HELLO).unwrap();
    // Windows pipes can't half-close: the core says it reads END instead.
    assert_eq!(hello_reply(&mut stdout), cfg!(windows));
    for id in 2..22 {
        stdin.write_all(&status_request(id)).unwrap();
    }
    let mut ids: Vec<u64> = (2..22).map(|_| reply_id(&frame(&mut stdout).unwrap().2)).collect();
    ids.sort();
    assert_eq!(ids, (2..22).collect::<Vec<u64>>());
    drop(stdin);
    exits(child);
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "{rest:?}");
}

/// A call still running when the input ended (a wait on output that never
/// comes) is not waited on for long: the replies that are ready arrive and
/// the connection closes within a few seconds.
#[test]
fn a_call_that_never_finishes_does_not_hold_the_connection_open() {
    let s = Session::new();
    let t = run(&s, &["sleep", "100"]);
    let (child, mut stdin, mut stdout) = connect(&s);
    let wait = json!({"jsonrpc": "2.0", "id": 2, "method": "terminal.wait",
        "params": {"terminal": t, "output": "never printed", "timeout": 120}});
    let mut all = HELLO.to_vec();
    all.extend(herdr_core::wire::encode(0, herdr_core::wire::DATA, wait.to_string().as_bytes()));
    all.extend(status_request(3));
    stdin.write_all(&all).unwrap();
    let started = std::time::Instant::now();
    drop(stdin);
    hello_reply(&mut stdout);
    let mut ids = Vec::new();
    while let Some((_, _, payload)) = frame(&mut stdout) {
        ids.push(reply_id(&payload));
    }
    assert_eq!(ids, [3], "the ready reply, not the wait's");
    assert!(started.elapsed() < Duration::from_secs(15), "closed after {:?}", started.elapsed());
    exits(child);
}

/// Its viewers leave when its input ends, not once its calls are done: a
/// caller gone mid-wait does not keep sizing the terminal.
#[test]
fn its_viewers_leave_when_its_input_ends() {
    let s = Session::new();
    let t = run(&s, &["sleep", "100"]);
    let size = |s: &Session| {
        let record = get(s, &t);
        (record["cols"].as_u64().unwrap(), record["rows"].as_u64().unwrap())
    };
    let before = size(&s);
    let (child, mut stdin, mut stdout) = connect(&s);
    let attach = json!({"jsonrpc": "2.0", "id": 2, "method": "terminal.attach",
        "params": {"terminal": t, "cols": 101, "rows": 31}});
    let mut all = HELLO.to_vec();
    all.extend(herdr_core::wire::encode(0, herdr_core::wire::DATA, attach.to_string().as_bytes()));
    stdin.write_all(&all).unwrap();
    hello_reply(&mut stdout);
    loop {
        let (channel, _, payload) = frame(&mut stdout).unwrap();
        if channel == 0 && reply_id(&payload) == 2 {
            break;
        }
    }
    assert_eq!(size(&s), (101, 31));
    let wait = json!({"jsonrpc": "2.0", "id": 3, "method": "terminal.wait",
        "params": {"terminal": t, "output": "never printed", "timeout": 120}});
    stdin.write_all(&herdr_core::wire::encode(0, herdr_core::wire::DATA, wait.to_string().as_bytes())).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let ended = std::time::Instant::now();
    drop(stdin);
    while size(&s) != before {
        assert!(ended.elapsed() < Duration::from_secs(2), "still sized by it after {:?}", ended.elapsed());
        std::thread::sleep(Duration::from_millis(50));
    }
    while frame(&mut stdout).is_some() {}
    exits(child);
}
