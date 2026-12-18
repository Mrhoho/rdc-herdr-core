//! History in segments: a frozen copy read a piece at a time, only over the
//! framed connection that opened it.
#![cfg(unix)] // The helpers in tests/common are Unix-only.

mod common;

use common::*;
use serde_json::{Value, json};

#[test]
fn history_is_read_in_segments_over_the_connection_that_opened_it() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "i=0; while [ $i -lt 300 ]; do echo row-$i; i=$((i+1)); done; sleep 100"]);
    wait_until("its output", || text(&s, &t).contains("row-299"));

    let hello = s.connect().call(1, "hello", json!({}));
    let mut conn = framed_conn(&s);
    assert!(hello["result"]["features"].as_array().unwrap().contains(&json!("history-segments")), "{hello}");
    let opened = framed(&mut conn, 3, "terminal.history.open", json!({"terminal": t}))["result"].clone();
    let rows = opened["rows"].as_u64().unwrap() as u32;
    assert!(rows > 300, "{opened}");
    assert!(opened["cols"].as_u64().unwrap() > 0 && opened["screen_rows"].as_u64().unwrap() > 0, "{opened}");
    let snapshot = opened["snapshot"].clone();

    let oldest = read(&mut conn, 4, &snapshot, 0, 3);
    assert_eq!((oldest["from"].as_u64(), oldest["count"].as_u64()), (Some(0), Some(3)), "{oldest}");
    let vt = oldest["vt"].as_str().unwrap();
    assert!(vt.contains("row-0") && vt.contains("row-2") && !vt.contains("row-3"), "{vt:?}");
    assert!(!vt.ends_with('\n'), "nothing follows the last row");
    // The newest rows: the screen's bottom, where the shell waits.
    let newest = read(&mut conn, 5, &snapshot, rows - 256, 256);
    assert_eq!(newest["from"].as_u64().unwrap() + newest["count"].as_u64().unwrap(), u64::from(rows), "{newest}");
    assert!(newest["vt"].as_str().unwrap().contains("row-299"));
    // Out of the copy's rows, or too many at once.
    assert_eq!(
        kind(&framed(&mut conn, 6, "terminal.history.read", json!({"snapshot": snapshot, "from": rows, "count": 1}))),
        "invalid_params"
    );
    assert_eq!(
        kind(&framed(&mut conn, 7, "terminal.history.read", json!({"snapshot": snapshot, "from": 0, "count": 257}))),
        "invalid_params"
    );

    // Another connection cannot read it; a plain one cannot open one.
    let mut other = framed_conn(&s);
    assert_eq!(
        kind(&framed(&mut other, 2, "terminal.history.read", json!({"snapshot": snapshot, "from": 0, "count": 1}))),
        "not_found"
    );
    let mut plain = s.connect();
    assert_eq!(plain.call(1, "terminal.history.open", json!({"terminal": t}))["error"]["data"]["kind"], "needs_framed");

    // Closed: gone.
    assert!(framed(&mut conn, 8, "terminal.history.close", json!({"snapshot": snapshot}))["result"].is_object());
    assert_eq!(
        kind(&framed(&mut conn, 9, "terminal.history.read", json!({"snapshot": snapshot, "from": 0, "count": 1}))),
        "not_found"
    );
}

#[test]
fn a_connection_keeps_two_copies_and_a_long_read_is_cut_to_its_newest_rows() {
    let s = Session::new();
    // Wide, colorful rows: 256 of them cannot fit one answer.
    let t = run(
        &s,
        &[
            "sh",
            "-c",
            "i=0; while [ $i -lt 400 ]; do printf '\\033[3%dm%080d\\033[0m\\n' $((i % 7)) $i; i=$((i+1)); done; sleep 100",
        ],
    );
    wait_until("its output", || text(&s, &t).contains(&format!("{:080}", 399)));
    let mut conn = framed_conn(&s);
    let open =
        |conn: &mut Conn, id| framed(conn, id, "terminal.history.open", json!({"terminal": t}))["result"].clone();
    let (a, b, c) = (open(&mut conn, 2), open(&mut conn, 3), open(&mut conn, 4));
    assert_eq!(
        kind(&framed(&mut conn, 5, "terminal.history.read", json!({"snapshot": a["snapshot"], "from": 0, "count": 1}))),
        "not_found",
        "the oldest gave way"
    );
    assert!(read(&mut conn, 6, &b["snapshot"], 0, 1)["count"].as_u64() == Some(1));
    // An open that fails takes nothing of this connection's.
    let done = run(&s, &["true"]);
    wait_until("it finished", || s.json(&["get", &done])["state"] == "finished");
    assert_eq!(kind(&framed(&mut conn, 10, "terminal.history.open", json!({"terminal": done}))), "finished");
    assert!(read(&mut conn, 11, &b["snapshot"], 0, 1)["count"].as_u64() == Some(1), "still open");
    assert!(read(&mut conn, 12, &c["snapshot"], 0, 1)["count"].as_u64() == Some(1), "still open");

    let rows = c["rows"].as_u64().unwrap() as u32;
    let cut = read(&mut conn, 7, &c["snapshot"], rows - 256, 256);
    let (from, count) = (cut["from"].as_u64().unwrap(), cut["count"].as_u64().unwrap());
    assert!(count < 256 && count > 10, "{count}");
    assert_eq!(from + count, u64::from(rows), "the newest rows asked for");
    assert!(cut["vt"].as_str().unwrap().len() <= 24 * 1024);
}

fn read(conn: &mut Conn, id: u64, snapshot: &Value, from: u32, count: u32) -> Value {
    let reply = framed(conn, id, "terminal.history.read", json!({"snapshot": snapshot, "from": from, "count": count}));
    assert!(reply["result"].is_object(), "{reply}");
    reply["result"].clone()
}

fn kind(reply: &Value) -> String {
    reply["error"]["data"]["kind"].as_str().unwrap_or_default().to_string()
}

fn framed_conn(s: &Session) -> Conn {
    let mut conn = s.connect();
    assert_eq!(conn.call(1, "hello", json!({"framed": true}))["result"]["framed"], true);
    conn
}

/// A framed connection's call and its answer.
fn framed(conn: &mut Conn, id: u64, method: &str, params: Value) -> Value {
    let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    std::io::Write::write_all(
        &mut conn.writer,
        &herdr_core::wire::encode(0, herdr_core::wire::DATA, req.to_string().as_bytes()),
    )
    .unwrap();
    loop {
        let reply = next_reply(conn);
        if reply["id"] == id {
            return reply;
        }
    }
}

fn next_reply(conn: &mut Conn) -> Value {
    use herdr_core::wire;
    use std::io::Read;
    loop {
        let mut header = [0u8; wire::HEADER];
        conn.reader.read_exact(&mut header).unwrap();
        let (channel, _, len) = wire::decode_header(&header).unwrap();
        let mut payload = vec![0; len];
        conn.reader.read_exact(&mut payload).unwrap();
        let reply: Value = serde_json::from_slice(&payload).unwrap_or_default();
        if channel == 0 && reply.get("id").is_some() {
            return reply;
        }
    }
}
