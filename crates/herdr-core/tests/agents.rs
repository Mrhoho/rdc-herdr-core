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
    fn rpc(&self, method: &str, params: Value) -> Value {
        scratch::rpc(&self.0, method, params).unwrap()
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
    fn rpc(&self, method: &str, params: Value) -> Value {
        let stream = herdr_core::platform::connect(&herdr_core::paths::test_socket(&self.0).unwrap()).unwrap();
        herdr_core::client::call(&stream, method, params).unwrap()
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
    let hello = core.rpc("hello", json!({}));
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

/// A holder that does not answer in time has said nothing of what is in
/// front: the agent there stays named, with no event, while it is silent and
/// once it answers again (a stopped holder stands for a slow one).
#[test]
#[cfg(unix)]
fn an_agent_stays_named_while_its_holder_does_not_answer() {
    struct Stopped(i32);
    impl Drop for Stopped {
        fn drop(&mut self) {
            unsafe { libc::kill(self.0, libc::SIGCONT) };
        }
    }
    /// What the core logged: its `core.log`, wherever under `dir` its state is.
    fn log(dir: &Path) -> String {
        let all = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path());
        all.map(|path| match path.is_dir() {
            true => log(&path),
            false if path.ends_with("core.log") => std::fs::read_to_string(&path).unwrap_or_default(),
            false => String::new(),
        })
        .collect()
    }
    let core = Core::new();
    let claude = core.named("claude", "/bin/sh");
    let t = core.run(&["sh", "-c", &format!("{claude} {WAITS}; sleep 100")]);
    wait_until("the agent named", || core.foreground(&t)["agent"] == "claude");
    let named = core.foreground(&t);
    // Every event the core has told so far.
    let told = || core.rpc("events.subscribe", json!({}))["seq"].as_u64().unwrap();
    let before = told();
    let holder = core.json(&["server", "status"])["holder"]["pid"].as_i64().unwrap() as i32;
    unsafe { libc::kill(holder, libc::SIGSTOP) };
    let stopped = Stopped(holder);
    // Until a round gave up waiting for its answer (the core says so), and through the rounds after it.
    let mut checks_after = 6;
    let silent = Instant::now();
    while checks_after > 0 {
        assert!(silent.elapsed() < Duration::from_secs(10), "no round was left unanswered");
        assert_eq!(core.foreground(&t), named, "while its holder is silent");
        checks_after -= usize::from(log(core.root()).contains("core: foreground_unanswered"));
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(stopped);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(core.foreground(&t), named, "and once it answers again");
    assert_eq!(told(), before, "nothing changed meanwhile");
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

/// A program on this machine's PATH (the core's cleared one lacks it).
#[cfg(windows)]
fn tool(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(format!("{name}.exe")))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("{name}.exe is not on PATH"))
}

/// An npm global folder as npm writes it on Windows: a package under
/// `node_modules`, and its cmd and pwsh shims (npm's own text, with this
/// machine's node in place of a `node` the cleared PATH cannot find).
/// `cli` is the package's script. The shims' paths mix `\`, `/` and `\\`.
#[cfg(windows)]
fn npm_package(core: &Core, package: &str, bin: &str, cli: &str) -> PathBuf {
    let npm = core.root().join("npm");
    let dir = npm.join("node_modules").join(package.replace('/', "\\"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("cli.js"), cli).unwrap();
    let node = tool("node");
    let node = node.display();
    let cmd = format!(
        "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\n\
         SET \"_prog={node}\"\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \
         \"%dp0%\\node_modules\\{}\\cli.js\" %*\r\n",
        package.replace('/', "\\")
    );
    std::fs::write(npm.join(format!("{bin}.cmd")), cmd).unwrap();
    let ps1 = format!(
        "#!/usr/bin/env pwsh\n$basedir=Split-Path $MyInvocation.MyCommand.Definition -Parent\n\n$ret=0\n\
         & \"{node}\"  \"$basedir/node_modules/{package}/cli.js\" $args\n$ret=$LASTEXITCODE\nexit $ret\n"
    );
    std::fs::write(npm.join(format!("{bin}.ps1")), ps1).unwrap();
    npm
}

/// Ends `pid` and what it started.
#[cfg(windows)]
fn kill_tree(pid: i64) {
    let out = std::process::Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// Windows: npm installs an agent as a package node runs, behind a cmd and
/// a pwsh shim. Started either way, node is in front, and its script's
/// package names the agent; not once it ended.
#[test]
#[cfg(windows)]
fn on_windows_an_agent_npm_installed_is_named_by_its_package_from_cmd_and_pwsh() {
    let core = Core::new();
    let npm = npm_package(&core, "@anthropic-ai/claude-code", "claude", "setInterval(() => {}, 1000);\n");
    let shim = |ext: &str| npm.join(format!("claude.{ext}")).display().to_string();
    let pwsh = tool("pwsh").display().to_string();
    let starts = [
        vec!["cmd".to_string(), "/c".into(), shim("cmd")],
        [&pwsh, "-NoLogo", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command"]
            .map(String::from)
            .into_iter()
            .chain([format!("& '{}'", shim("ps1"))])
            .collect(),
    ];
    for line in starts {
        let t = core.run(&line.iter().map(String::as_str).collect::<Vec<_>>());
        wait_until("the agent named", || core.foreground(&t)["agent"] == "claude");
        let fg = core.foreground(&t);
        assert!(fg["name"].as_str().unwrap().eq_ignore_ascii_case("node.exe"), "{fg}");
        let agent = instance_pid(&fg);
        assert_ne!(agent, core.json(&["get", &t])["pid"].as_i64().unwrap(), "node, not the shell");
        os::kill(agent);
        wait_until("the agent gone", || core.foreground(&t)["agent"].is_null());
    }
}

/// Windows: Codex's npm package is a node launcher that runs a native
/// program. Node stays in front, and its script names the agent.
#[test]
#[cfg(windows)]
fn on_windows_a_node_launcher_with_a_native_child_is_named_by_its_script() {
    let core = Core::new();
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let native = core.root().join("codex-x86_64-pc-windows-msvc.exe");
    std::fs::copy(Path::new(&system).join(r"System32\PING.EXE"), &native).unwrap();
    let cli = format!(
        "require('child_process').spawn({}, ['-n', '300', '127.0.0.1'], {{ stdio: 'inherit' }});\nsetInterval(() => {{}}, 1000);\n",
        serde_json::to_string(native.to_str().unwrap()).unwrap()
    );
    let npm = npm_package(&core, "@openai/codex", "codex", &cli);
    let t = core.run(&["cmd", "/c", npm.join("codex.cmd").to_str().unwrap()]);
    wait_until("the agent named", || core.foreground(&t)["agent"] == "codex");
    let fg = core.foreground(&t);
    assert!(fg["name"].as_str().unwrap().eq_ignore_ascii_case("node.exe"), "{fg}");
    kill_tree(fg["pid"].as_i64().unwrap());
    wait_until("the agent gone", || core.foreground(&t)["agent"].is_null());
}
