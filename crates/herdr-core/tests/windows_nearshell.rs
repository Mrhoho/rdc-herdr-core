#![cfg(all(windows, feature = "nearshell-test"))]
//! Nearshell's build on Windows, end to end (the nearshell-test exe; CI swaps
//! in the MinGW one): its private root and pipe, terminals addressed past
//! t9, and the agent a terminal runs, named by the core.

#[path = "common/guardian.rs"]
#[allow(dead_code)] // Its watchdog half is for other binaries.
mod guardian;
#[path = "common/os.rs"]
mod os;
#[path = "common/remote.rs"]
mod remote;

use remote::{NHC, World, build_info, error, eventually, value, variants};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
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

/// A terminal started from a folder given by its 8.3 short name runs by the
/// long one: kept, shown, and its working folder and PWD alike.
#[test]
fn a_terminal_started_from_a_short_folder_name_runs_by_the_long_one() {
    use std::os::windows::ffi::OsStrExt;
    let core = Core::new();
    let long = format!("{}\\a long folder name", herdr_core::platform::long_path(&core.root.display().to_string()));
    std::fs::create_dir_all(&long).unwrap();
    let wide: Vec<u16> = std::ffi::OsStr::new(&long).encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), 1024) }
        as usize;
    let short = String::from_utf16(&buf[..n]).unwrap();
    if n == 0 || short == long {
        eprintln!("no 8.3 names on this volume ({short:?}): nothing to expand");
        return;
    }
    let out = core
        .cmd()
        .current_dir(&short)
        .args(["--json", "run", "--bg", "cmd", "/c", "echo cd=%CD%& echo pwd=%PWD%& ping -n 60 127.0.0.1 >nul"])
        .output()
        .unwrap();
    let t = value(out)["address"].as_str().unwrap().to_string();
    assert_eq!(core.json(&["get", &t])["cwd"], json!(long), "given {short}");
    let mut text = String::new();
    wait_until("its output", || {
        let read = core.cmd().args(["read", &t, "--lines", "50"]).output().unwrap();
        text = String::from_utf8_lossy(&read.stdout).replace(['\r', '\n'], "");
        text.contains("pwd=") && text.contains("cd=")
    });
    assert!(text.contains(&format!("cd={long}")) && text.contains(&format!("pwd={long}")), "given {short}: {text}");
}

// --- Installing: nhc.exe and its ConPTY land together ---------------------

/// What an install puts in `<root>\bin`, as an installer stages it.
const LANDED: [&str; 3] = ["nhc.exe", r"conpty\conpty.dll", r"conpty\x64\OpenConsole.exe"];
/// What an install moves aside: `<file>.nhc.old.<tag>`.
const ASIDE: &str = ".nhc.old.";

/// The build `--expect` names: the hex of `build-info --json`.
fn expect(build: &Value) -> String {
    build.to_string().bytes().map(|b| format!("{b:02x}")).collect()
}

/// `bin`, with the ConPTY beside this test's nhc, staged in
/// `<root>\bin\<temp name n>\` as the node service sends them; its install started.
fn start(w: &World, bin: &Path, n: u32, expected: &Value) -> Child {
    let staged = w.root.join("bin").join(format!("{}{n}", herdr_core::branding::STAGED_PREFIX));
    let conpty = Path::new(NHC).parent().unwrap();
    for file in LANDED {
        let from = if file == "nhc.exe" { bin.to_path_buf() } else { conpty.join(file) };
        std::fs::create_dir_all(staged.join(file).parent().unwrap()).unwrap();
        std::fs::copy(from, staged.join(file)).unwrap();
    }
    let exe = staged.join("nhc.exe");
    let mut cmd = w.command(&exe);
    cmd.args(["--json", "install", "--from", exe.to_str().unwrap(), "--expect", &expect(expected)]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

fn land(w: &World, bin: &Path, n: u32) -> Output {
    start(w, bin, n, &build_info(bin)).wait_with_output().unwrap()
}

/// `<installed nhc> --json <args>`.
fn installed(w: &World, args: &[&str]) -> Value {
    installed_as(w, &w.installed(), args)
}

/// `<exe> --json <args>` against the installed core.
fn installed_as(w: &World, exe: &Path, args: &[&str]) -> Value {
    value(w.cli_as(exe, args))
}

/// The files in `<root>\bin` (folders walked), relative and sorted, but for
/// the staged folders installs leave (their own copy runs while they finish).
fn bin_files(w: &World) -> Vec<String> {
    fn walk(dir: &Path, at: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().into_string().unwrap();
            if name.starts_with(herdr_core::branding::STAGED_PREFIX) {
                continue;
            }
            let path = format!("{at}{name}");
            if entry.path().is_dir() {
                walk(&entry.path(), &format!("{path}\\"), out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(&w.root.join("bin"), "", &mut out);
    out.sort();
    out
}

fn landed_only() -> Vec<String> {
    let mut want: Vec<String> = LANDED.iter().map(|f| f.to_string()).collect();
    want.sort();
    want
}

/// A program a terminal runs for a while (no Unix tools needed).
const PING: [&str; 4] = ["ping", "-n", "300", "127.0.0.1"];

#[test]
fn a_copy_lands_with_its_conpty_and_the_running_core_keeps_its_terminal() {
    let w = World::empty(Path::new(NHC));
    let here = build_info(Path::new(NHC));
    // Nothing there yet: nhc.exe and its ConPTY land, no core to restart.
    let first = value(land(&w, Path::new(NHC), 1));
    assert_eq!(first, json!({"build": here, "was": null, "replaced": true, "restarted": false}));
    assert_eq!(std::fs::read(w.installed()).unwrap(), std::fs::read(NHC).unwrap());
    assert_eq!(bin_files(&w), landed_only());
    // A core and a terminal on it (its ConPTY runs from bin\conpty).
    let t = installed(&w, &["run", "--bg", PING[0], PING[1], PING[2], PING[3]]);
    let address = t["address"].as_str().unwrap().to_string();
    let pid = installed(&w, &["get", &address])["pid"].clone();
    // The same build again: nothing to do.
    let same = value(land(&w, Path::new(NHC), 2));
    assert_eq!(same, json!({"build": here, "was": here, "replaced": false, "restarted": false}));
    // A broken copy in place (the core runs on from the file it started as,
    // moved aside: Windows lets a running program's file move, not be overwritten).
    let running = w.root.join(format!("bin\\nhc.exe{ASIDE}test-0"));
    std::fs::rename(w.installed(), &running).unwrap();
    std::fs::write(w.installed(), b"MZ but cut short").unwrap();
    let aside = |w: &World| bin_files(w).into_iter().filter(|f| f.contains(ASIDE)).collect::<Vec<_>>();
    // The group's last file held (open without letting it move): the swap
    // fails part way, and the files it had swapped go back.
    {
        use std::os::windows::fs::OpenOptionsExt;
        let held = w.root.join("bin").join(LANDED[LANDED.len() - 1]);
        let _hold = std::fs::OpenOptions::new().read(true).share_mode(1 /* FILE_SHARE_READ */).open(&held).unwrap();
        let e = error(land(&w, Path::new(NHC), 30));
        assert_eq!(e["kind"], "install_failed", "{e}");
        assert_eq!(std::fs::read(w.installed()).unwrap(), b"MZ but cut short", "nhc.exe back as it was");
        assert_eq!(aside(&w), [format!("nhc.exe{ASIDE}test-0")], "nothing else left aside");
        // Asked with a copy of the running core's file (nhc.exe is the broken one).
        let probe = w.root.join("probe.exe");
        std::fs::copy(&running, &probe).unwrap();
        let kept = installed_as(&w, &probe, &["get", &address]);
        std::fs::remove_file(&probe).unwrap();
        assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal outlived the failed swap");
    }
    let fixed = value(land(&w, Path::new(NHC), 3));
    assert_eq!(fixed, json!({"build": here, "was": null, "replaced": true, "restarted": false}));
    let kept = installed(&w, &["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal outlived the swap");
    // What the swap moved aside goes on a later install, unless it still runs:
    // the broken copy goes; the core's file and the ConPTY in use stay.
    assert!(aside(&w).len() >= 2, "{:?}", aside(&w));
    value(land(&w, Path::new(NHC), 4));
    let left = aside(&w);
    assert!(left.iter().all(|f| !f.starts_with("nhc.exe") || f.ends_with("test-0")), "the broken copy went: {left:?}");
    assert!(left.contains(&format!("nhc.exe{ASIDE}test-0")), "the running core's file stays: {left:?}");
    // Nothing runs from them once the core stops: an install then takes them all.
    installed(&w, &["server", "stop"]);
    let mut n = 100;
    eventually("the moved-aside files gone", || {
        n += 1;
        value(land(&w, Path::new(NHC), n));
        (bin_files(&w) == landed_only()).then_some(())
    });
    // Another build expected than this copy is: refused, nothing changed.
    let mut other = here.clone();
    other["releaseSeq"] = 99.into();
    let e = error(start(&w, Path::new(NHC), 6, &other).wait_with_output().unwrap());
    assert_eq!(e["kind"], "remote_payload_build", "{e}");
    assert_eq!(bin_files(&w), landed_only());
    // Without its ConPTY beside it, a copy does not land.
    std::fs::remove_file(w.installed()).unwrap();
    let lone = w.root.join(format!("bin\\{}7", herdr_core::branding::STAGED_PREFIX));
    std::fs::create_dir_all(&lone).unwrap();
    std::fs::copy(NHC, lone.join("nhc.exe")).unwrap();
    let exe = lone.join("nhc.exe");
    let out = w
        .command(&exe)
        .args(["--json", "install", "--from", exe.to_str().unwrap(), "--expect", &expect(&here)])
        .output()
        .unwrap();
    let e = error(out);
    assert_eq!(e["kind"], "conpty_missing", "{e}");
    assert!(!w.installed().exists(), "nothing landed");
}

#[test]
fn a_core_without_its_conpty_says_so_and_the_same_build_again_brings_it_back() {
    let w = World::empty(Path::new(NHC));
    let here = build_info(Path::new(NHC));
    value(land(&w, Path::new(NHC), 1));
    std::fs::remove_file(w.root.join(r"bin\conpty\conpty.dll")).unwrap();
    // No core can serve without it: told so at once, not after waiting for one.
    let started = std::time::Instant::now();
    let e = error(w.cli_as(&w.installed(), &["server", "start"]));
    assert_eq!(e["kind"], "conpty_missing", "{e}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "after {:?}", started.elapsed());
    // The same build again puts its ConPTY back.
    let again = value(land(&w, Path::new(NHC), 2));
    assert_eq!(again, json!({"build": here, "was": here, "replaced": true, "restarted": false}));
    installed(&w, &["server", "start"]);
    installed(&w, &["server", "stop"]);
}

#[test]
#[ignore = "the CI job supplies builds of differing identity (NEARSHELL_REMOTE_TEST_BINS)"]
fn an_update_restarts_the_core_onto_it_and_its_terminal_lives_on() {
    let [(cur, cur_b), (old, old_b), (fork, _), (other, _)] = variants();
    let w = World::empty(&cur);
    // An older release installed, its core running a terminal.
    value(land(&w, &old, 1));
    let t = installed(&w, &["run", "--bg", PING[0], PING[1], PING[2], PING[3]]);
    let address = t["address"].as_str().unwrap().to_string();
    let pid = installed(&w, &["get", &address])["pid"].clone();
    let updated = value(land(&w, &cur, 2));
    assert_eq!(updated, json!({"build": cur_b, "was": old_b, "replaced": true, "restarted": true}));
    let kept = installed(&w, &["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal outlived the update");
    assert_eq!(installed(&w, &["server", "status"])["build"], cur_b);
    // Older, or another build of this release: nothing replaced, nothing restarted.
    let core = installed(&w, &["server", "status"])["pid"].clone();
    for (n, (bin, kind)) in
        [(&old, "machine_newer"), (&fork, "build_conflict"), (&other, "build_conflict")].into_iter().enumerate()
    {
        let e = error(land(&w, bin, 10 + n as u32));
        assert_eq!(e["kind"], kind, "{e}");
        assert_eq!(build_info(&w.installed()), cur_b);
    }
    assert_eq!(installed(&w, &["server", "status"])["pid"], core);
}

#[test]
#[ignore = "the CI job supplies builds of differing identity (NEARSHELL_REMOTE_TEST_BINS)"]
fn concurrent_installs_take_turns_and_never_leave_an_older_build() {
    let [(cur, cur_b), (old, old_b), _, _] = variants();
    let w = World::empty(&cur);
    let lock_path = w.root.join("install.lock");
    let lock = std::fs::File::options().create(true).truncate(false).write(true).open(&lock_path).unwrap();
    assert!(herdr_core::platform::try_lock(&lock));
    let mut both = [start(&w, &old, 1, &old_b), start(&w, &cur, 2, &cur_b)];
    std::thread::sleep(Duration::from_millis(500));
    assert!(both.iter_mut().all(|c| c.try_wait().unwrap().is_none()), "one went past the lock");
    assert!(!w.installed().exists());
    drop(lock);
    let [a, b] = both.map(|c| c.wait_with_output().unwrap());
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    if !a.status.success() {
        assert_eq!(error(a)["kind"], "machine_newer");
    }
    eventually("the newer build in place", || (build_info(&w.installed()) == cur_b).then_some(()));
}

// --- Who may start the core -----------------------------------------------
//
// A test build takes where it runs from NEARSHELL_TEST_START_CONTEXT
// (`<interactive>:<session>:<elevation>[:<job flags>]`, or `@<file>`): the
// product reads the same from its token and job.

/// An administrator over ssh: no INTERACTIVE, session 0, not split.
const SSH: &str = "0:0:default";

impl Core {
    /// A root no core runs in yet.
    fn empty() -> Core {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ns-refused-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Core { root }
    }

    /// The command, run from `context`.
    fn from(&self, context: &str) -> Command {
        let mut cmd = self.cmd();
        cmd.env("NEARSHELL_TEST_START_CONTEXT", context);
        cmd
    }

    fn json_from(&self, context: &str, args: &[&str]) -> Value {
        let out = self.from(context).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn error_from(&self, context: &str, args: &[&str]) -> Value {
        error(self.from(context).arg("--json").args(args).output().unwrap())
    }

    /// `serve` run from `context`: what it said on exiting; None when it
    /// still served after 10 s (stopped then).
    fn serve_from(&self, context: &str) -> Option<Output> {
        let mut serve =
            self.from(context).args(["--json", "serve"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if serve.try_wait().unwrap().is_some() {
                return Some(serve.wait_with_output().unwrap());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = serve.kill();
        let _ = serve.wait();
        None
    }

    fn state(&self) -> PathBuf {
        self.root.join(r"state\herdr-core\default")
    }

    /// The core's pid, if one answers.
    fn core_pid(&self) -> Option<Value> {
        let out = self.cmd().args(["--json", "server", "status"]).output().unwrap();
        out.status.success().then(|| serde_json::from_slice::<Value>(&out.stdout).unwrap()["pid"].clone())
    }
}

#[test]
fn from_where_a_core_may_not_start_none_starts() {
    let core = Core::empty();
    // ssh; an administrator's elevated window; an interactive logon made from
    // session 0; a Low integrity process and an AppContainer on the desktop.
    for context in [SSH, "1:1:full", "1:0:limited", "1:1:limited:-:low", "1:1:limited:-:appcontainer"] {
        for args in [&["ls"][..], &["server", "start"], &["server", "restart"]] {
            let started = Instant::now();
            let e = core.error_from(context, args);
            assert_eq!(e["kind"], "core_unavailable", "{context} {args:?}: {e}");
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{context} {args:?}: told after {:?}",
                started.elapsed()
            );
        }
        // --fresh is refused before it writes this shell's environment for the next core.
        let e = core.error_from(context, &["server", "restart", "--fresh"]);
        assert_eq!(e["kind"], "core_unavailable", "{context}: {e}");
        assert!(!core.state().join("restart-env.json").exists(), "{context}: --fresh wrote its environment");
        // Serve itself refuses, however it was started: its code on stderr, nothing served.
        let out = core.serve_from(context).unwrap_or_else(|| panic!("{context}: serve ran"));
        assert_eq!(error(out)["kind"], "core_unavailable", "{context}");
        assert!(core.core_pid().is_none(), "{context}: a core started");
    }
    // A job that would keep a started core and end it on closing: refused at once.
    let e = core.error_from("1:1:limited:2000", &["ls"]);
    assert_eq!(e["kind"], "core_job_bound", "{e}");
    // A core in a job that ends it on closing does not serve, however it got in.
    for job in ["2000", "2800", "3000"] {
        let out = core.serve_from(&format!("1:1:limited:{job}")).unwrap_or_else(|| panic!("{job}: serve ran"));
        assert_eq!(error(out)["kind"], "core_job_bound", "{job}");
    }
    assert!(core.core_pid().is_none());
    // From the desktop it starts.
    core.json(&["server", "start"]);
}

#[test]
fn from_where_a_core_may_not_start_a_running_one_is_used_and_handed_over() {
    let core = Core::new();
    let address = core.run(&PING);
    let pid = core.json(&["get", &address])["pid"].clone();
    let first = core.core_pid().unwrap();
    // It is there: connecting, listing and asking start nothing.
    assert_eq!(core.json_from(SSH, &["server", "start"])["pid"], first);
    assert!(core.json_from(SSH, &["ls"])["terminals"].as_array().is_some_and(|t| t.len() == 1));
    // --fresh would give the next core this shell's environment: refused, the core untouched.
    let e = core.error_from(SSH, &["server", "restart", "--fresh"]);
    assert_eq!(e["kind"], "core_unavailable", "{e}");
    assert!(!e["message"].as_str().unwrap().contains("no core"), "a core runs: {e}");
    assert_eq!(core.core_pid(), Some(first.clone()));
    // A restart hands over: the holder starts the next core, the terminal lives on.
    let next = core.json_from(SSH, &["server", "restart"]);
    assert_ne!(next["pid"], first, "{next}");
    let kept = core.json(&["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal outlived the handover");
}

#[test]
fn a_core_with_no_terminal_handed_over_waits_for_the_next_connection() {
    let core = Core::new();
    let stopped = core.json_from(SSH, &["server", "restart"]);
    assert_eq!(stopped, json!({"stopped": true, "starts_on_next_connection": true}));
    assert!(core.core_pid().is_none());
    core.json(&["ls"]);
    assert!(core.core_pid().is_some());
}

#[test]
fn a_holder_that_may_not_start_a_core_stops_trying() {
    let core = Core::empty();
    let context = core.root.with_extension("context");
    std::fs::write(&context, "1:1:limited").unwrap();
    let from_file = format!("@{}", context.display());
    let started = core.json_from(&from_file, &["run", "--bg", PING[0], PING[1], PING[2], PING[3]]);
    let address = started["address"].as_str().unwrap().to_string();
    let pid = core.json(&["get", &address])["pid"].clone();
    // The core and its holder now run where none may start; the core goes.
    std::fs::write(&context, SSH).unwrap();
    let core_pid = core.core_pid().unwrap();
    let kill = Command::new("taskkill").args(["/F", "/PID", &core_pid.to_string()]).output().unwrap();
    assert!(kill.status.success(), "{kill:?}");
    let log = core.state().join("holder.log");
    wait_until("the holder's refusal", || {
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("core_unavailable") && l.contains("not trying again"))
    });
    // It does not try again, even once it could: its next try would be 6 s on.
    std::fs::write(&context, "1:1:limited").unwrap();
    std::thread::sleep(Duration::from_secs(9));
    assert!(core.core_pid().is_none(), "the holder started a core after its refusal");
    // A core started where one may adopts its terminal.
    core.json(&["server", "start"]);
    let kept = core.json(&["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal waited for a core");
    let _ = std::fs::remove_file(&context);
}

#[test]
#[ignore = "the CI job supplies builds of differing identity (NEARSHELL_REMOTE_TEST_BINS)"]
fn an_install_from_where_a_core_may_not_start_hands_over_to_the_holder() {
    let [(cur, cur_b), (old, old_b), _, _] = variants();
    // A terminal on the old core: its holder starts the new one from <root>\bin.
    let w = World::empty(&cur);
    value(land(&w, &old, 1));
    let t = installed(&w, &["run", "--bg", PING[0], PING[1], PING[2], PING[3]]);
    let address = t["address"].as_str().unwrap().to_string();
    let pid = installed(&w, &["get", &address])["pid"].clone();
    let old_core = installed(&w, &["server", "status"])["pid"].clone();
    let updated = value(land_from(&w, &cur, 2, SSH));
    assert_eq!(
        updated,
        json!({"build": cur_b, "was": old_b, "replaced": true, "restarted": true, "handover": "holder"})
    );
    let now = installed(&w, &["server", "status"]);
    assert_eq!(now["build"], cur_b);
    assert_ne!(now["pid"], old_core);
    let kept = installed(&w, &["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal outlived the update");
    // No terminal: no holder stays; the next connection starts the new build.
    let w = World::empty(&cur);
    value(land(&w, &old, 1));
    installed(&w, &["server", "start"]);
    let updated = value(land_from(&w, &cur, 2, SSH));
    assert_eq!(
        updated,
        json!({"build": cur_b, "was": old_b, "replaced": true, "restarted": false, "handover": "next_connection"})
    );
    assert!(w.cli_as(&w.installed(), &["server", "status"]).status.code() != Some(0));
    assert_eq!(installed(&w, &["server", "start"])["build"], cur_b);
    installed(&w, &["server", "stop"]);
}

/// [`land`], from `context`.
fn land_from(w: &World, bin: &Path, n: u32, context: &str) -> Output {
    let staged = w.root.join("bin").join(format!("{}{n}", herdr_core::branding::STAGED_PREFIX));
    let conpty = Path::new(NHC).parent().unwrap();
    for file in LANDED {
        let from = if file == "nhc.exe" { bin.to_path_buf() } else { conpty.join(file) };
        std::fs::create_dir_all(staged.join(file).parent().unwrap()).unwrap();
        std::fs::copy(from, staged.join(file)).unwrap();
    }
    let exe = staged.join("nhc.exe");
    let mut cmd = w.command(&exe);
    cmd.env("NEARSHELL_TEST_START_CONTEXT", context);
    cmd.args(["--json", "install", "--from", exe.to_str().unwrap(), "--expect", &expect(&build_info(bin))]);
    cmd.output().unwrap()
}

// --- Deciding only: install --plan ------------------------------------------

/// `<installed nhc.exe> --json install --plan --expect <build>`, run from `context`.
fn plan_from(w: &World, expected: &Value, context: &str) -> Value {
    let mut cmd = w.command(&w.installed());
    cmd.env("NEARSHELL_TEST_START_CONTEXT", context);
    value(cmd.args(["--json", "install", "--plan", "--expect", &expect(expected)]).output().unwrap())
}

/// A plan's two decisions: `[files, files_refusal, running, running_refusal]`, `-` for null.
fn decided(plan: &Value) -> [String; 4] {
    ["files", "files_refusal", "running", "running_refusal"].map(|k| plan[k].as_str().unwrap_or("-").to_string())
}

/// Every file under the root with its bytes, sorted: what a plan leaves as it was.
fn root_files(w: &World) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                walk(&entry.path(), out);
            } else if kind.is_file() {
                out.push((entry.path().display().to_string(), std::fs::read(entry.path()).unwrap_or_default()));
            }
        }
    }
    let mut out = Vec::new();
    walk(&w.root, &mut out);
    out.sort();
    out
}

/// No core answers there (`server status` starts none on Windows).
fn no_core(w: &World) -> bool {
    w.cli_as(&w.installed(), &["server", "status"]).status.code() != Some(0)
}

#[test]
fn a_plan_from_where_a_core_may_not_start_reports_and_starts_none() {
    let w = World::empty(Path::new(NHC));
    let here = build_info(Path::new(NHC));
    value(land(&w, Path::new(NHC), 1));
    // ssh, no core: nothing to do, and none starts (it never tries).
    let before = root_files(&w);
    let p = plan_from(&w, &here, SSH);
    assert_eq!(decided(&p), ["same", "-", "none", "-"]);
    assert_eq!((&p["installed"], &p["holders"], &p["terminals"]), (&here, &json!(null), &json!(null)));
    assert_eq!(root_files(&w), before, "the plan wrote");
    assert!(no_core(&w), "the plan started a core");
    // Its ConPTY gone: an install of this very build would put it back.
    std::fs::remove_file(w.root.join(r"bin\conpty\conpty.dll")).unwrap();
    let p = plan_from(&w, &here, SSH);
    assert_eq!(decided(&p), ["replace", "-", "none", "-"]);
    assert_eq!(p["installed"], here);
    assert!(no_core(&w), "the plan started a core");
    value(land(&w, Path::new(NHC), 2));
    // A core started from the desktop, a terminal on it: reported with its
    // holder from ssh, left as it was.
    let t = installed(&w, &["run", "--bg", PING[0], PING[1], PING[2], PING[3]]);
    let address = t["address"].as_str().unwrap().to_string();
    let status = installed(&w, &["server", "status"]);
    let p = plan_from(&w, &here, SSH);
    assert_eq!(decided(&p), ["same", "-", "same", "-"]);
    assert_eq!((&p["core"], &p["terminals"]), (&here, &json!(1)));
    assert_eq!(p["holders"], status["holders"]);
    assert!(p["holders"][0]["pid"].as_u64().is_some_and(|pid| pid > 0), "{p}");
    assert_eq!(installed(&w, &["server", "status"])["pid"], status["pid"]);
    assert_eq!(installed(&w, &["get", &address])["state"], "live");
    installed(&w, &["server", "stop"]);
}
