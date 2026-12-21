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
