use super::*;
use serde_json::json;

fn fixture() -> (Arc<Core>, std::path::PathBuf, u32) {
    let root = std::path::PathBuf::from(format!("/var/tmp/hc-life-{}", platform::random_hex()));
    let paths = Paths {
        socket: root.join("c.sock"),
        holder_socket: root.join("h.sock"),
        state: root.join("state"),
        config: root.join("config.toml"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (cols, rows) = core.headless();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(crate::terminals::NewTerminal { argv: vec!["test".into()], cols, rows, ..Default::default() }, 0)
            .unwrap();
        st.screens.insert(id, ghostty_vt::Terminal::new(cols, rows, 1024));
        id
    };
    (core, root, id)
}

/// A subscription's heartbeat task keeps a clone of the core until the test's
/// runtime ends, so dropping ours does not join the registry writer: wait for
/// the snapshots already queued before removing the directory they land in.
async fn remove_fixture(core: Arc<Core>, root: std::path::PathBuf) {
    core.flush_saved().await.unwrap();
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

// A current-thread executor plus an always-ready byte slice makes the old
// probe deterministic: every RPC is queued, then EOF cleanup, then handlers.
#[tokio::test]
async fn queued_attach_and_subscribe_cannot_outlive_eof() {
    let (core, root, id) = fixture();
    let conn = Arc::new(Conn::default());
    let mut bytes = Vec::new();
    for (method, params) in [
        ("terminal.attach", json!({"terminal":"t1", "cols":43, "rows":11})),
        ("events.subscribe", json!({})),
        ("doc.set", json!({"name":"accepted", "version":0, "value":true})),
    ] {
        bytes.extend(wire::encode(
            0,
            wire::DATA,
            json!({"jsonrpc":"2.0", "id":method,
            "method":method, "params":params})
            .to_string()
            .as_bytes(),
        ));
    }
    read_frames(&core, &conn, &mut bytes.as_slice()).await.unwrap();
    core.detach(&conn, None);
    core.detach(&conn, None); // repeated cancellation is harmless
    tokio::task::yield_now().await;
    assert!(core.lock().viewers.is_empty(), "late attach resurrected a viewer");
    assert!(!core.subscribed(&core.lock(), &conn, 1));
    assert!(!core.subscribed(&core.lock(), &conn, 2));
    assert!(conn.outbox().next_frame().is_none(), "dead connection kept queued frames");
    assert_eq!(core.lock().docs["accepted"].version, 1, "accepted effects must still finish");
    let call = api::Call { core: &core, conn: Some(&conn), plain: None };
    for (method, params) in
        [("terminal.attach", json!({"terminal":"t1", "cols":81, "rows":25})), ("events.subscribe", json!({}))]
    {
        assert_eq!(api::dispatch(&call, method, params).await.unwrap_err().kind, "connection_closed");
    }
    // A subsequent healthy viewer must not uncover the abandoned 43 x 11 size.
    let healthy = Arc::new(Conn::default());
    let req = crate::viewers::AttachRequest {
        marks: false,
        observe: false,
        resize_notifications: false,
        history: 0,
        size: (81, 25),
        display: Default::default(),
        resumed: false,
    };
    core.attach(&healthy, id, req).unwrap();
    assert_eq!(core.lock().reg.terminals[&id].cols, 81);
    core.detach(&healthy, None);
    {
        let st = core.lock();
        assert_eq!((st.reg.terminals[&id].cols, st.reg.terminals[&id].rows), core.headless());
    }
    assert!(core.lock().reg.terminals[&id].is_live());
    remove_fixture(core, root).await;
}

#[tokio::test]
async fn registered_streams_and_unread_first_paint_are_reclaimed() {
    let (core, root, id) = fixture();
    let conn = Arc::new(Conn::default());
    let call = api::Call { core: &core, conn: Some(&conn), plain: None };
    let attach = api::dispatch(&call, "terminal.attach", json!({"terminal":"t1","cols":43,"rows":11})).await.unwrap();
    let sub = api::dispatch(&call, "events.subscribe", json!({})).await.unwrap();
    let channel = sub["channel"].as_u64().unwrap() as u32;
    assert!(core.subscribed(&core.lock(), &conn, channel));
    // Per-channel close does not revoke connection admission.
    core.detach(&conn, Some(attach["channel"].as_u64().unwrap() as u32));
    api::dispatch(&call, "terminal.attach", json!({"terminal":"t1", "cols":81, "rows":25})).await.unwrap();
    // No paint/reply has been read yet.
    core.detach(&conn, None);
    assert!(core.lock().viewers.is_empty());
    assert!(!core.subscribed(&core.lock(), &conn, channel));
    assert!(conn.outbox().next_frame().is_none());
    assert!(core.lock().reg.terminals[&id].is_live());
    remove_fixture(core, root).await;
}

/// What a framed caller sends: its hello, then these calls on channel 0.
fn framed_hello_and(calls: &[(u64, &str, serde_json::Value)]) -> (Vec<u8>, Vec<u8>) {
    let hello = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"framed\":true}}\n".to_vec();
    let mut frames = Vec::new();
    for (id, method, params) in calls {
        let call = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        frames.extend(wire::encode(0, wire::DATA, call.to_string().as_bytes()));
    }
    (hello, frames)
}

/// The replies on channel 0 after the hello's line, by id.
fn replies_after_hello(out: &[u8]) -> std::collections::HashMap<u64, serde_json::Value> {
    let mut rest = &out[out.iter().position(|b| *b == b'\n').unwrap() + 1..];
    let mut replies = std::collections::HashMap::new();
    while rest.len() >= wire::HEADER {
        let (channel, _, len) = wire::decode_header(rest[..wire::HEADER].try_into().unwrap()).unwrap();
        let payload = &rest[wire::HEADER..wire::HEADER + len];
        if channel == 0 {
            let reply: serde_json::Value = serde_json::from_slice(payload).unwrap();
            replies.insert(reply["id"].as_u64().unwrap(), reply);
        }
        rest = &rest[wire::HEADER + len..];
    }
    replies
}

// An attach read before the input ended whose call runs only after it must
// not seat a viewer for a caller that went away; its refusal still reaches it.
#[tokio::test]
async fn an_attach_that_runs_after_the_input_ended_is_refused_and_told() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (core, root, _) = fixture();
    let (mut client, server) = tokio::net::UnixStream::pair().unwrap();
    let (read, write) = server.into_split();
    let (hello, frames) = framed_hello_and(&[
        (2, "terminal.wait", json!({"terminal": "t1", "output": "never printed", "timeout": 3})),
        (3, "terminal.attach", json!({"terminal": "t1", "cols": 101, "rows": 31})),
    ]);
    client.write_all(&[hello, frames].concat()).await.unwrap();
    client.shutdown().await.unwrap();
    let running = tokio::spawn(connection(core.clone(), read, write));
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(core.lock().viewers.is_empty(), "a caller whose input ended sizes the terminal");
    let mut out = Vec::new();
    client.read_to_end(&mut out).await.unwrap();
    running.await.unwrap().unwrap();
    let replies = replies_after_hello(&out);
    assert_eq!(replies[&3]["error"]["data"]["kind"], "connection_closed", "{:?}", replies[&3]);
    remove_fixture(core, root).await;
}

// A caller gone altogether (its replies can't be written) is let go at
// once, not after the calls it left running.
#[tokio::test]
async fn a_caller_that_is_gone_is_not_kept_for_its_calls() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    // As in the core's own process: a write to a socket whose peer is gone
    // fails with EPIPE instead of ending the process (this test binary may not ignore it).
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let (core, root, _) = fixture();
    let (client, server) = tokio::net::UnixStream::pair().unwrap();
    let (read, write) = server.into_split();
    let running = tokio::spawn(connection(core.clone(), read, write));
    let (hello, frames) = framed_hello_and(&[
        (2, "terminal.wait", json!({"terminal": "t1", "output": "never printed", "timeout": 120})),
        (3, "server.status", json!({})),
    ]);
    let mut client = tokio::io::BufReader::new(client);
    client.get_mut().write_all(&hello).await.unwrap();
    let mut line = String::new();
    client.read_line(&mut line).await.unwrap();
    client.get_mut().write_all(&frames).await.unwrap();
    drop(client);
    let gone = std::time::Instant::now();
    let ended = tokio::time::timeout(std::time::Duration::from_secs(2), running).await;
    assert!(ended.is_ok(), "still held after {:?}", gone.elapsed());
    remove_fixture(core, root).await;
}
