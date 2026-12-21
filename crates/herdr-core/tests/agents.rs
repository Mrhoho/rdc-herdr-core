// Nearshell: the coding agent in a terminal's foreground group, named by the
// core. Runs as the hub's build on macOS (managed-test) and as a machine's on
// Linux (nearshell-test): real PTYs and processes either way.
#![cfg(feature = "nearshell-test")]

#[allow(dead_code)] // Each build uses part of it.
#[path = "common/guardian.rs"]
mod guardian;
#[path = "common/os.rs"]
mod os;
#[cfg(feature = "managed")]
#[path = "common/managed.rs"]
mod scratch;

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// An isolated core that samples foregrounds every 50 ms.
#[cfg(feature = "managed")]
struct Core(scratch::Scratch);
#[cfg(feature = "managed")]
impl Core {
    fn new() -> Core {
        let s = scratch::Scratch::new();
        s.config(&format!("socket = '{}'", s.socket().display()));
        let core = Core(s);
        core.json(&["server", "start"]);
        core
    }
    fn root(&self) -> &Path {
        &self.0.0
    }
    fn json(&self, args: &[&str]) -> Value {
        scratch::value(self.0.cmd().env("HC_FOREGROUND_MS", "50").arg("--json").args(args).output().unwrap())
    }
    fn hello(&self) -> Value {
        scratch::rpc(&self.0, "hello", json!({})).unwrap()
    }
}

/// An isolated remote core (`remote_build.rs`'s way): a private root, a
/// cleared environment, sampling foregrounds every 50 ms.
#[cfg(not(feature = "managed"))]
struct Core(PathBuf, guardian::Guardian);
#[cfg(not(feature = "managed"))]
impl Core {
    fn new() -> Core {
        let root = os::scratch("nr");
        std::fs::create_dir_all(root.join("home")).unwrap();
        let env = os::env_json(json!({"HOME": root.join("home"), "NEARSHELL_HC_TEST_ROOT": root}));
        let guardian = guardian::Guardian::with_command(&root, &[env!("CARGO_BIN_EXE_nhc"), "server", "stop"], env);
        let core = Core(root, guardian);
        core.json(&["server", "start"]);
        core
    }
    fn root(&self) -> &Path {
        &self.0
    }
    fn json(&self, args: &[&str]) -> Value {
        let out = os::clear_env(&mut std::process::Command::new(env!("CARGO_BIN_EXE_nhc")))
            .env("NEARSHELL_HC_TEST_ROOT", &self.0)
            .env("NEARSHELL_TEST_SESSION_ID", &self.1.nonce)
            .env("HOME", self.0.join("home"))
            .env("XDG_RUNTIME_DIR", self.0.join("xdg/run"))
            .env("HC_FOREGROUND_MS", "50")
            .stdin(std::process::Stdio::null())
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn hello(&self) -> Value {
        let stream = herdr_core::platform::connect(&herdr_core::paths::test_socket(&self.0).unwrap()).unwrap();
        herdr_core::client::call(&stream, "hello", json!({})).unwrap()
    }
}
#[cfg(not(feature = "managed"))]
impl Drop for Core {
    fn drop(&mut self) {
        let clean = self.1.finish();
        if clean {
            let _ = std::fs::remove_dir_all(&self.0);
        }
        assert!(clean || std::thread::panicking(), "test_guardian_cleanup_unconfirmed");
    }
}

impl Core {
    fn run(&self, args: &[&str]) -> String {
        self.json(&[&["run", "--bg"], args].concat())["address"].as_str().unwrap().into()
    }
    fn foreground(&self, t: &str) -> Value {
        self.json(&["get", t])["foreground"].clone()
    }
    /// `<root>/bin/<name>`, a link to `to`: a process the OS names `name`. Fake
    /// agents link to `/bin/sh` and wait with `-c 'read x'` (`WAITS`), never to
    /// `sleep`: a multicall coreutils (uutils, Ubuntu 26.04's) refuses to run
    /// under a name it does not know.
    #[cfg_attr(windows, allow(dead_code))]
    fn named(&self, name: &str, to: &str) -> String {
        os::named(&self.root().join("bin"), name, to)
    }
    /// A shell line that waits until `touch(name)`.
    #[cfg_attr(windows, allow(dead_code))] // Its tests are Unix only.
    fn wait_for(&self, name: &str) -> String {
        format!("while [ ! -e {} ]; do sleep 0.02; done", os::sh_path(&self.file(name)))
    }
    #[cfg_attr(windows, allow(dead_code))]
    fn touch(&self, name: &str) {
        std::fs::write(self.file(name), "").unwrap();
    }
    #[cfg_attr(windows, allow(dead_code))]
    fn file(&self, name: &str) -> PathBuf {
        self.root().join(format!("go-{name}"))
    }
}

/// A fake agent's arguments: wait, with no child, until killed.
#[cfg_attr(windows, allow(dead_code))]
const WAITS: &str = "-c 'read x'";

fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        if Instant::now() >= deadline {
            explain();
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What ran when a wait timed out (Windows: the process tree, with parents).
fn explain() {
    #[cfg(windows)]
    {
        let ps = "Get-CimInstance Win32_Process | Where-Object { $_.Name -match '^(sh|bash|claude|codex|node|sleep|cat|cmd|ping)\\.exe$' } \
                  | Format-Table ProcessId, ParentProcessId, Name, CommandLine -AutoSize -Wrap | Out-String -Width 300";
        if let Ok(out) = std::process::Command::new("powershell").args(["-NoProfile", "-Command", ps]).output() {
            eprintln!("{}", String::from_utf8_lossy(&out.stdout));
        }
    }
}

/// `<pid>@<start>`: the pid part.
fn instance_pid(fg: &Value) -> i64 {
    let instance = fg["instance"].as_str().unwrap_or_else(|| panic!("no instance: {fg}"));
    let (pid, start) = instance.split_once('@').unwrap();
    assert!(start.parse::<u64>().unwrap() > 0, "{instance}");
    pid.parse().unwrap()
}

#[test]
fn hello_says_the_core_names_agents() {
    let core = Core::new();
    let hello = core.hello();
    assert!(hello["features"].as_array().unwrap().contains(&json!("agents")), "{hello}");
}

#[test]
// Unix: on Windows, Git's sh (MSYS) runs a program from a short-lived
// process of its own, so the program's Windows parent is gone and the shell
// is not its parent there; a Windows shell is below.
#[cfg(unix)]
fn an_agent_started_by_a_wrapper_is_named_with_its_own_process() {
    let core = Core::new();
    let claude = core.named("claude", "/bin/sh");
    // The shell stays in front (`; :` keeps it from exec'ing): the agent is its child.
    let t = core.run(&["sh", "-c", &format!("{}; {claude} {WAITS}; :", core.wait_for("agent"))]);
    wait_until("the shell in front", || !core.foreground(&t).is_null());
    assert!(core.foreground(&t)["agent"].is_null(), "nothing yet: {}", core.foreground(&t));
    core.touch("agent");
    wait_until("the agent named", || core.foreground(&t)["agent"] == "claude");
    let fg = core.foreground(&t);
    assert_ne!(instance_pid(&fg), fg["pid"].as_i64().unwrap(), "the agent's process, not the wrapper's: {fg}");
}

#[test]
// Unix: on Windows, Git's sh (MSYS) runs a program from a short-lived
// process of its own, so the program's Windows parent is gone and the shell
// is not its parent there; a Windows shell is below.
#[cfg(unix)]
fn an_agent_ending_under_its_wrapper_is_no_longer_named() {
    let core = Core::new();
    let claude = core.named("claude", "/bin/sh");
    // The wrapper stays in front after the agent ends (`; sleep` keeps it from exec'ing).
    let t = core.run(&["sh", "-c", &format!("{claude} {WAITS}; sleep 100")]);
    wait_until("the agent named", || core.foreground(&t)["agent"] == "claude");
    let wrapper = core.foreground(&t)["pid"].clone();
    let agent = instance_pid(&core.foreground(&t));
    os::kill(agent);
    wait_until("the agent gone", || core.foreground(&t)["agent"].is_null());
    let fg = core.foreground(&t);
    assert!(fg["instance"].is_null() && fg["pid"] == wrapper, "{fg}");
}

#[test]
// Unix: Windows runtimes start their scripts by other paths (not named yet).
#[cfg(unix)]
fn a_script_runtime_names_the_agent_by_its_script() {
    let core = Core::new();
    let node = core.named("node", "/bin/sh");
    let lib = core.root().join("lib/bin");
    std::fs::create_dir_all(&lib).unwrap();
    let gemini = lib.join("gemini");
    std::fs::write(&gemini, "sleep 100\n").unwrap();
    let t = core.run(&[&node, gemini.to_str().unwrap()]);
    wait_until("the agent named", || core.foreground(&t)["agent"] == "gemini");
    let fg = core.foreground(&t);
    assert_eq!(instance_pid(&fg), fg["pid"].as_i64().unwrap(), "the runtime is the agent: {fg}");
}

#[test]
// Unix: Windows has no exec (a program replacing itself is a new process there).
#[cfg(unix)]
fn an_exec_into_another_agent_renames_it_and_a_prompt_has_none() {
    let core = Core::new();
    let codex = core.named("codex", "/bin/sh");
    let claude = core.named("claude", "/bin/sh");
    let t = core.run(&["sh", "-m"]);
    wait_until("the prompt", || !core.foreground(&t).is_null());
    // claude (a shell under that name) waits, then execs codex in the same process.
    core.json(&["send", &t, &format!("{claude} -c '{}; exec {codex} -c \"read x\"'", core.wait_for("swap"))]);
    wait_until("claude named", || core.foreground(&t)["agent"] == "claude");
    let first = core.foreground(&t);
    core.touch("swap");
    wait_until("codex named", || core.foreground(&t)["agent"] == "codex");
    // The same process, so the same instance: the key tells the agents apart.
    assert_eq!(core.foreground(&t)["instance"], first["instance"]);
    core.json(&["keys", &t, "ctrl+c"]);
    let program = core.json(&["get", &t])["pid"].clone();
    wait_until("back at the prompt", || core.foreground(&t)["pid"] == program);
    let fg = core.foreground(&t);
    assert!(fg["agent"].is_null() && fg["instance"].is_null(), "{fg}");
}

/// Windows: a pseudo console has no process groups. What a shell started
/// last is in front: an agent cmd started is named by its own process, not
/// the shell's, and not once it ended.
#[test]
#[cfg(windows)]
fn on_windows_an_agent_a_shell_started_is_named_until_it_ends() {
    let core = Core::new();
    // A program Windows names claude.exe: a copy of ping (no quoting for cmd).
    let bin = core.root().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude.exe");
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    std::fs::copy(Path::new(&system).join(r"System32\PING.EXE"), &claude).unwrap();
    let wait = ["-n", "300", "127.0.0.1"];
    let mut line = vec!["cmd", "/c", claude.to_str().unwrap()];
    line.extend(wait);
    line.extend(["&", "ping"]);
    line.extend(wait);
    let t = core.run(&line);
    wait_until("the agent named", || core.foreground(&t)["agent"] == "claude");
    let shell = core.json(&["get", &t])["pid"].as_i64().unwrap();
    let agent = instance_pid(&core.foreground(&t));
    assert_ne!(agent, shell, "the agent's process, not the shell's");
    os::kill(agent);
    wait_until("the agent gone", || core.foreground(&t)["agent"].is_null());
    let fg = core.foreground(&t);
    assert!(fg["instance"].is_null() && fg["pid"].as_i64() != Some(agent), "{fg}");
}
