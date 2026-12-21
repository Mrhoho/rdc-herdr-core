//! A framed connection that may act for a device (Nearshell ownership tests).
#![allow(dead_code)] // Each test binary uses part of it.
use herdr_core::platform::Stream;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

/// Calls on channel 0, frames to attached viewers.
pub struct Framed(BufReader<Stream>);

impl Framed {
    /// Declaring a device first, as the host node does, if `device` is given.
    pub fn new(socket: &Path, device: Option<&str>) -> Framed {
        let stream = herdr_core::platform::connect(socket).unwrap();
        stream.set_read_timeout(Some(std::time::Duration::from_secs(20))).unwrap();
        let mut c = BufReader::new(stream);
        let mut plain = |id: u64, method: &str, params: Value| {
            let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            writeln!(c.get_mut(), "{line}").unwrap();
            let mut reply = String::new();
            c.read_line(&mut reply).unwrap();
            let reply: Value = serde_json::from_str(&reply).unwrap();
            assert!(reply["result"].is_object(), "{reply}");
        };
        if let Some(device) = device {
            plain(1, "connection.declare", json!({"device": device, "role": "admin"}));
        }
        plain(2, "hello", json!({"framed": true}));
        Framed(c)
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        self.send(0, herdr_core::wire::DATA, line.to_string().as_bytes());
        loop {
            let mut header = [0; herdr_core::wire::HEADER];
            self.0.read_exact(&mut header).unwrap();
            let (channel, _, len) = herdr_core::wire::decode_header(&header).unwrap();
            let mut payload = vec![0; len];
            self.0.read_exact(&mut payload).unwrap();
            if channel == 0 {
                return serde_json::from_slice(&payload).unwrap();
            }
        }
    }

    pub fn send(&mut self, channel: u32, kind: u8, payload: &[u8]) {
        self.0.get_mut().write_all(&herdr_core::wire::encode(channel, kind, payload)).unwrap();
    }

    pub fn attach(&mut self, terminal: &str, cols: u16, rows: u16) -> u32 {
        self.attach_with(terminal, cols, rows, json!({}))
    }

    /// With more attach params, such as `{"observe": true}`.
    pub fn attach_with(&mut self, terminal: &str, cols: u16, rows: u16, more: Value) -> u32 {
        let mut params = json!({"terminal": terminal, "cols": cols, "rows": rows});
        for (k, v) in more.as_object().into_iter().flatten() {
            params[k] = v.clone();
        }
        let reply = self.call("terminal.attach", params);
        reply["result"]["channel"].as_u64().unwrap_or_else(|| panic!("{reply}")) as u32
    }

    /// The next mark on a marked viewer's `channel` that `want` accepts,
    /// crediting the bytes it reads on the way.
    pub fn mark(&mut self, channel: u32, want: impl Fn(&Value) -> bool) -> Value {
        loop {
            let mut header = [0; herdr_core::wire::HEADER];
            self.0.read_exact(&mut header).unwrap();
            let (ch, kind, len) = herdr_core::wire::decode_header(&header).unwrap();
            let mut payload = vec![0; len];
            self.0.read_exact(&mut payload).unwrap();
            if ch != channel {
                continue;
            }
            match kind {
                herdr_core::wire::DATA => {
                    self.send(ch, herdr_core::wire::CREDIT, &(payload.len() as u32).to_le_bytes());
                }
                herdr_core::wire::MARK => {
                    let mark: Value = serde_json::from_slice(&payload).unwrap();
                    if want(&mark) {
                        return mark;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn resize(&mut self, channel: u32, cols: u16, rows: u16) {
        self.send(channel, herdr_core::wire::RESIZE, &[cols.to_le_bytes(), rows.to_le_bytes()].concat());
    }
}
