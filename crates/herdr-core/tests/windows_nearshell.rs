#![cfg(all(windows, feature = "nearshell-test"))]
//! Nearshell's build on Windows, end to end (the nearshell-test exe; CI swaps
//! in the MinGW one): its private root and pipe, terminals addressed past
//! t9, and the agent a terminal runs, named by the core.

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");

/// An isolated core under a root it makes itself (private: its ACL is checked).
struct Core {
    root: PathBuf,
}

impl Core {
    fn new() -> Core {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ns-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let core = Core { root };
        core.json(&["server", "start"]);
        core
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env("NEARSHELL_HC_TEST_ROOT", &self.root).env("HC_FOREGROUND_MS", "50").stdin(Stdio::null());
        cmd
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.cmd().arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stdout)))
    }

    fn run(&self, program: &[&str]) -> String {
        self.json(&[&["run", "--bg"], program].concat())["address"].as_str().unwrap().into()
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.cmd().args(["server", "stop"]).output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !ok() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn twenty_terminals_are_addressed_past_t9_and_t1b_names_its_agent() {
    let core = Core::new();
    // A program Windows names claude.exe: a copy of ping.
    let agents = core.root.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    let claude = agents.join("claude.exe");
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    std::fs::copy(PathBuf::from(system).join(r"System32\PING.EXE"), &claude).unwrap();
    let mut addresses: Vec<String> = (0..19).map(|_| core.run(&["ping", "-n", "300", "127.0.0.1"])).collect();
    addresses.push(core.run(&[claude.to_str().unwrap(), "-n", "300", "127.0.0.1"]));
    assert_eq!((addresses[8].as_str(), addresses[9].as_str(), addresses[19].as_str()), ("t9", "t10", "t1b"));
    wait_until("t1b's agent", || core.json(&["get", "t1b"])["foreground"]["agent"] == "claude");
    let listed = core.json(&["ls"]);
    assert_eq!(listed["terminals"].as_array().map(Vec::len), Some(20), "{listed}");
    for t in ["t1", "t10", "t19"] {
        assert!(core.json(&["get", t])["foreground"]["agent"].is_null(), "{t}");
    }
}
