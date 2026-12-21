//! The remote build putting a copy of itself in place (`--features
//! nearshell-test`, Linux): `nhc install --from <copy> --expect <build>`, run
//! on a copy written into the root's bin folder, as nearshell-node's service
//! install does. Builds of differing identity come from scripts/check-remote.sh
//! (the ignored tests).
#![cfg(all(target_os = "linux", feature = "nearshell-test", not(feature = "managed")))]
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Child, Output, Stdio};
use std::time::Duration;

#[path = "common/guardian.rs"]
#[allow(dead_code)] // Its stop modes are for other builds.
mod guardian;
#[path = "common/os.rs"]
mod os;
#[path = "common/remote.rs"]
mod remote;
use remote::{NHC, World, build_info, error, eventually, value, variants};

/// The names in the root's bin folder, sorted.
fn bin_files(w: &World) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(w.root.join("bin"))
        .map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// The build `--expect` names: the hex of `build-info --json`.
fn expect(build: &Value) -> String {
    build.to_string().bytes().map(|b| format!("{b:02x}")).collect()
}

/// `bin` written into the bin folder under a temp name (`n`), its install started.
fn start(w: &World, bin: &Path, n: u32, expected: &Value) -> Child {
    let staged = w.root.join("bin").join(format!("{}{n}", herdr_core::branding::STAGED_PREFIX));
    herdr_core::platform::private_dir(staged.parent().unwrap()).unwrap();
    std::fs::copy(bin, &staged).unwrap();
    herdr_core::platform::make_executable(&staged).unwrap();
    let from = staged.to_str().unwrap();
    let mut cmd = w.command(&staged);
    cmd.args(["--json", "install", "--from", from, "--expect", &expect(expected)]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

fn land(w: &World, bin: &Path) -> Output {
    start(w, bin, std::process::id(), &build_info(bin)).wait_with_output().unwrap()
}

/// `<installed nhc> --json <args>`.
fn installed(w: &World, args: &[&str]) -> Value {
    value(w.cli_as(&w.installed(), args))
}

#[test]
fn a_copy_puts_itself_in_place_once_and_only_as_the_build_it_is() {
    let w = World::empty(Path::new(NHC));
    let here = build_info(Path::new(NHC));
    // Left by failed attempts: a copy of a process that is gone goes, a live one stays.
    let bin = w.root.join("bin");
    herdr_core::platform::private_dir(&bin).unwrap();
    let prefix = herdr_core::branding::STAGED_PREFIX;
    let (gone, live) = (bin.join(format!("{prefix}999999999")), bin.join(format!("{prefix}1")));
    for stale in [&gone, &live] {
        std::fs::write(stale, b"partial").unwrap();
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(stale).unwrap().set_modified(hour_ago).unwrap();
    }
    // Nothing there yet: put in place, no core to restart.
    let first = value(land(&w, Path::new(NHC)));
    assert_eq!(first, json!({"build": here, "was": null, "replaced": true, "restarted": false}));
    assert_eq!(std::fs::read(w.installed()).unwrap(), std::fs::read(NHC).unwrap());
    assert_eq!(bin_files(&w), [live.file_name().unwrap().to_str().unwrap(), "nhc"]);
    std::fs::remove_file(&live).unwrap();
    // A core and a terminal on it.
    let t = installed(&w, &["run", "--bg", "sleep", "60"]);
    let address = t["address"].as_str().unwrap().to_string();
    let pid = installed(&w, &["get", &address])["pid"].clone();
    // The same build again: nothing to do.
    let same = value(land(&w, Path::new(NHC)));
    assert_eq!(same, json!({"build": here, "was": here, "replaced": false, "restarted": false}));
    // A broken copy (the core runs on): replaced, nothing restarted.
    let broken = w.dir.join("broken");
    std::fs::write(&broken, b"\x7fELF but cut short").unwrap();
    w.place(&broken);
    let fixed = value(land(&w, Path::new(NHC)));
    assert_eq!(fixed, json!({"build": here, "was": null, "replaced": true, "restarted": false}));
    assert_eq!(bin_files(&w), ["nhc"]);
    let kept = installed(&w, &["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid));
    // Another build expected than this copy is: refused, nothing changed, nothing left.
    let mut other = here.clone();
    other["releaseSeq"] = 99.into();
    let e = error(start(&w, Path::new(NHC), std::process::id(), &other).wait_with_output().unwrap());
    assert_eq!(e["kind"], "remote_payload_build", "{e}");
    let e = error(start(&w, Path::new(NHC), std::process::id(), &json!("not a build")).wait_with_output().unwrap());
    assert_eq!(e["kind"], "invalid_params", "{e}");
    assert_eq!(bin_files(&w), ["nhc"]);
    // Only this very binary, in the bin folder, under a temp name.
    let elsewhere = w.dir.join(format!("{prefix}7"));
    std::fs::copy(NHC, &elsewhere).unwrap();
    let out = w
        .command(&elsewhere)
        .args(["--json", "install", "--from", elsewhere.to_str().unwrap(), "--expect", &expect(&here)])
        .output()
        .unwrap();
    assert_eq!(error(out)["kind"], "invalid_params");
    // Upstream's way to swap a binary is no way around the install.
    for args in [&["update", "--from", "/bin/true"][..], &["update", "--from", "/bin/true", "--force"]] {
        assert_eq!(error(w.cli_as(&w.installed(), args))["kind"], "managed_distribution", "{args:?}");
    }
    assert_eq!(installed(&w, &["server", "status"])["build"], here);
}

#[test]
#[ignore = "scripts/check-remote.sh supplies builds of differing identity"]
fn an_update_keeps_terminals_and_an_install_never_goes_back_or_sideways() {
    let [(cur, cur_b), (old, old_b), (fork, _), (other, _)] = variants();
    let w = World::empty(&cur);
    // An older release installed, its core running a terminal.
    w.place(&old);
    let t = installed(&w, &["run", "--bg", "sleep", "60"]);
    let address = t["address"].as_str().unwrap().to_string();
    let pid = installed(&w, &["get", &address])["pid"].clone();
    let updated = value(land(&w, &cur));
    assert_eq!(updated, json!({"build": cur_b, "was": old_b, "replaced": true, "restarted": true}));
    let kept = installed(&w, &["get", &address]);
    assert_eq!((&kept["state"], &kept["pid"]), (&json!("live"), &pid), "the terminal outlived the update");
    assert_eq!(installed(&w, &["server", "status"])["build"], cur_b);
    // The copy refuses an older release and another build of this one, under
    // any name it is written: nothing replaced, nothing restarted, nothing left.
    let core = installed(&w, &["server", "status"])["pid"].clone();
    for (bin, kind) in [(&old, "machine_newer"), (&fork, "build_conflict"), (&other, "build_conflict")] {
        let e = error(land(&w, bin));
        assert_eq!(e["kind"], kind, "{e}");
        assert_eq!(build_info(&w.installed()), cur_b);
        assert_eq!(bin_files(&w), ["nhc"]);
    }
    // A newer core still running counts as much as its file.
    std::fs::remove_file(w.installed()).unwrap();
    assert_eq!(error(land(&w, &old))["kind"], "machine_newer");
    assert_eq!(bin_files(&w), Vec::<String>::new());
    w.place(&cur);
    assert_eq!(installed(&w, &["server", "status"])["pid"], core);
}

#[test]
#[ignore = "scripts/check-remote.sh supplies builds of differing identity"]
fn concurrent_installs_take_turns_and_never_leave_an_older_build() {
    let [(cur, cur_b), (old, old_b), _, _] = variants();
    let w = World::empty(&cur);
    // Holding the install lock, as an install in progress would.
    let lock_path = w.root.join("install.lock");
    let lock = std::fs::File::options().create(true).truncate(false).write(true).open(&lock_path).unwrap();
    assert!(herdr_core::platform::try_lock(&lock));
    let mut both = [start(&w, &old, std::process::id(), &old_b), start(&w, &cur, std::process::id() + 1, &cur_b)];
    std::thread::sleep(Duration::from_millis(500));
    assert!(both.iter_mut().all(|c| c.try_wait().unwrap().is_none()), "one went past the lock");
    assert!(!w.installed().exists());
    drop(lock);
    let [a, b] = both.map(|c| c.wait_with_output().unwrap());
    // The newer one always lands; the older one only before it (then updated over).
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    if !a.status.success() {
        assert_eq!(error(a)["kind"], "machine_newer");
    }
    eventually("the newer build in place", || (build_info(&w.installed()) == cur_b).then_some(()));
    assert_eq!(bin_files(&w), ["nhc"]);
    assert!(lock_path.exists(), "the lock stays where every install finds it");
}
