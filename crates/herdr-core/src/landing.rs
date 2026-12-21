//! The remote build puts a copy of itself in place (hidden `nhc install`, run
//! on a copy just written to `<root>/bin`, as the node service's install
//! does): one install at a time under `<root>/install.lock`, never an older
//! release or another build of the same one, the running core restarted onto
//! it and checked. A first install, an update and a broken copy there all take
//! this path; upstream's `update --from` is refused in this build.
//! `nhc install --plan --expect <build>` only says what such an install
//! would do here, by the same rules, and changes nothing.

use crate::api::BuildInfo;
use crate::paths::Paths;
use crate::rpc::RpcError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// What the copy reports once it put itself in place.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Landed {
    /// The build installed here now (and running, when a core runs).
    pub build: BuildInfo,
    /// The build that was installed before; null for none, or one that did not run.
    pub was: Option<BuildInfo>,
    /// Whether the file here was replaced (false: it was already this build).
    pub replaced: bool,
    /// Whether a running core here was restarted onto it.
    pub restarted: bool,
    /// From where this process may not start a core (Windows Nearshell: ssh,
    /// an administrator window), the running core handed over: `holder`, its
    /// holder started the new one; `next_connection`, it ran no terminal and
    /// the next connection from the desktop starts the new one. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<String>,
}

/// Why an installed or running build keeps its place: its name is the error code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Refusal {
    /// A newer release is here.
    MachineNewer,
    /// Another build of the same release, or one built for another config.
    BuildConflict,
}

impl Refusal {
    fn state(self) -> &'static str {
        match self {
            Refusal::MachineNewer => "machine_newer",
            Refusal::BuildConflict => "build_conflict",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Refusal::MachineNewer => "install a core of that release or newer",
            Refusal::BuildConflict => "not handled automatically: compare the build-info of both copies",
        }
    }
}

/// Whether the candidate replaces what is installed (None: nothing, or a
/// copy that does not run): never older, never another build of the same
/// release or another config; the same build stays as it is. Semver is not
/// looked at.
fn replaces(candidate: &BuildInfo, installed: Option<&BuildInfo>) -> Result<bool, Refusal> {
    let Some(there) = installed else { return Ok(true) };
    if there.config != candidate.config {
        return Err(Refusal::BuildConflict);
    }
    match there.release_seq.cmp(&candidate.release_seq) {
        Ordering::Less => Ok(true),
        Ordering::Greater => Err(Refusal::MachineNewer),
        Ordering::Equal if (&there.commit, &there.patchset) == (&candidate.commit, &candidate.patchset) => Ok(false),
        Ordering::Equal => Err(Refusal::BuildConflict),
    }
}

/// What an install of the candidate does with the installed file: replace
/// it (true) or keep it (false: the same build, its ConPTY in place).
fn files_step(
    candidate: &BuildInfo,
    installed: Option<&BuildInfo>,
    conpty_ready: impl FnOnce() -> bool,
) -> Result<bool, Refusal> {
    // The same build again replaces only what it needs beside it, if broken.
    Ok(replaces(candidate, installed)? || !conpty_ready())
}

/// What an install of the candidate does with the running core (None: no
/// core; Some(None): one whose build it cannot read): restart it onto the
/// candidate (true) or leave it (false).
fn running_step(candidate: &BuildInfo, running: Option<Option<&BuildInfo>>) -> Result<bool, Refusal> {
    match running {
        None => Ok(false),
        Some(None) => Ok(true),
        // A newer one stays even when its file is gone.
        Some(Some(core)) => replaces(candidate, Some(core)).map(|_| core != candidate),
    }
}

/// An install's decision for one place, as `--plan` prints it: the word,
/// and the refusal's code when the word is `refused`.
type Decision = (&'static str, Option<&'static str>);

/// What an install of the candidate would do with the installed file and
/// with the running core, each decided on its own.
fn planned(
    candidate: &BuildInfo,
    installed: Option<&BuildInfo>,
    conpty_ready: impl FnOnce() -> bool,
    running: Option<Option<&BuildInfo>>,
) -> (Decision, Decision) {
    let decision = |step: Result<bool, Refusal>, yes, no| match step {
        Ok(true) => (yes, None),
        Ok(false) => (no, None),
        Err(r) => ("refused", Some(r.state())),
    };
    let files = decision(files_step(candidate, installed, conpty_ready), "replace", "same");
    let running = match running {
        None => ("none", None),
        core => decision(running_step(candidate, core), "restart", "same"),
    };
    (files, running)
}

/// `nhc install --plan --expect <build>`: what an install of that build
/// would do here, by [`land_staged`]'s rules, read from the installed file
/// and the running core (asked, never started). Nothing is locked, written,
/// swept or started; the candidate need not be here.
pub fn plan(paths: &Paths, expect: &str) -> Result<Value, RpcError> {
    let candidate =
        parse_expect(expect).ok_or_else(|| RpcError::invalid_params("the --expect value is not a build identity"))?;
    let dest = installed(&paths.root().join("bin"));
    let was = build_of(&dest);
    let status = crate::client::existing(paths)?
        .map(|stream| crate::client::call(&stream, "server.status", json!({})))
        .transpose()?;
    let core = status.as_ref().map(|s| serde_json::from_value::<BuildInfo>(s["build"].clone()).ok());
    // ConPTY checked against this build's own pins: the installed file's
    // when it runs the plan. Another build's pins can only say replace.
    let ((files, files_refusal), (running, running_refusal)) = planned(
        &candidate,
        was.as_ref(),
        || crate::platform::conpty_ready(&dest).is_ok(),
        core.as_ref().map(Option::as_ref),
    );
    Ok(json!({
        "expect": candidate,
        "files": files,
        "files_refusal": files_refusal,
        "installed": was,
        "running": running,
        "running_refusal": running_refusal,
        "core": core.flatten(),
        "holders": status.as_ref().map(|s| s["holders"].clone()),
        "terminals": status.as_ref().map(|s| s["live"].clone()),
    }))
}

/// A build in a few words: `0123456789ab p2` (commit and patchset).
fn short(b: &BuildInfo) -> String {
    format!("{} {}", b.commit.get(..12).unwrap_or(&b.commit), b.patchset)
}

/// `release 5 (0123456789ab p2, dev:com.example:remote)`.
fn describe(b: &BuildInfo) -> String {
    format!("release {} ({}, {})", b.release_seq, short(b), b.config)
}

/// The build `--expect` names (hex of its JSON), if it is one.
fn parse_expect(arg: &str) -> Option<BuildInfo> {
    let digits = arg.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> =
        digits.chunks(2).map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()).collect();
    serde_json::from_slice(&bytes?).ok()
}

/// A temp copy an earlier install left: `<staged prefix><pid>` of a shell that
/// is gone, untouched for a minute. One still arriving is neither.
fn stale(name: &str, own: &str, gone: impl Fn(u32) -> bool, age: Duration) -> bool {
    let Some(pid) = name.strip_prefix(crate::branding::STAGED_PREFIX).and_then(|p| p.parse().ok()) else {
        return false;
    };
    name != own && age >= Duration::from_secs(60) && gone(pid)
}

/// Refused by the build installed or running here.
fn refused(refusal: Refusal, there: &BuildInfo, candidate: &BuildInfo) -> RpcError {
    let message = match refusal {
        Refusal::MachineNewer => format!(
            "a newer Nearshell remote core is here (release {}; this copy: release {})",
            there.release_seq, candidate.release_seq
        ),
        _ if there.config != candidate.config => {
            format!("the remote core here is built as {}, not {}", there.config, candidate.config)
        }
        _ => format!(
            "another build of release {} is here ({}; this copy: {})",
            there.release_seq,
            short(there),
            short(candidate)
        ),
    };
    RpcError::new(refusal.state(), message, refusal.hint())
}

fn failed(why: String) -> RpcError {
    RpcError::new("install_failed", why, "retry; nothing is replaced unless the install says so")
}

/// The installed nhc in `<root>/bin`.
fn installed(bin: &Path) -> PathBuf {
    bin.join(if cfg!(windows) { "nhc.exe" } else { "nhc" })
}

/// `nhc install --from <copy> --expect <build>`: what the installer reads back.
pub fn land(paths: &Paths, from: &Path, expect: &str) -> Result<Value, RpcError> {
    let bin = paths.root().join("bin");
    let staged = staged(from, &bin)?;
    let landed = land_staged(paths, &staged, &bin, expect);
    // Never left behind; once in place this name is gone already. On Windows
    // the staged folder goes once empty (this running copy, unreplaced, stays
    // until a later install's sweep).
    let _ = std::fs::remove_file(&staged);
    if cfg!(windows)
        && let Some(dir) = staged.parent()
    {
        let _ = std::fs::remove_dir(dir.join(r"conpty\x64"));
        let _ = std::fs::remove_dir(dir.join("conpty"));
        let _ = std::fs::remove_dir(dir);
    }
    Ok(serde_json::to_value(landed?).expect("result serializes"))
}

/// `from` must be this very binary, sent into `<root>/bin` under a temp name
/// (Windows: `<root>\bin\<temp name>\nhc.exe`, its ConPTY beside it).
fn staged(from: &Path, bin: &Path) -> Result<PathBuf, RpcError> {
    let exe = std::env::current_exe().and_then(|e| e.canonicalize()).ok();
    let from = from.canonicalize().ok();
    let named =
        |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(crate::branding::STAGED_PREFIX));
    let temp = |from: &Path| if cfg!(windows) { from.parent().map(Path::to_path_buf) } else { Some(from.into()) };
    match (exe, from, bin.canonicalize().ok()) {
        (Some(exe), Some(from), Some(bin))
            if exe == from
                && temp(&from).is_some_and(|t| t.parent() == Some(&bin) && named(&t))
                && (!cfg!(windows) || from.file_name().is_some_and(|n| n == "nhc.exe")) =>
        {
            Ok(from)
        }
        _ => Err(RpcError::invalid_params(format!(
            "install --from takes this nhc itself, sent to {} under a temp name",
            bin.display()
        ))),
    }
}

fn land_staged(paths: &Paths, staged: &Path, bin: &Path, expect: &str) -> Result<Landed, RpcError> {
    let candidate = crate::api::build_info();
    let expected =
        parse_expect(expect).ok_or_else(|| RpcError::invalid_params("the --expect value is not a build identity"))?;
    if expected != candidate {
        return Err(RpcError::new(
            "remote_payload_build",
            format!("this copy is {}, not {}", describe(&candidate), describe(&expected)),
            "pass --expect with this copy's own build-info",
        ));
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.root().join("install.lock"))
        .map_err(|e| failed(format!("cannot open install.lock: {e}")))?;
    // Held to the end: a second install waits, then finds this one in place.
    crate::platform::lock(&lock).map_err(|e| failed(format!("cannot lock install.lock: {e}")))?;
    sweep(bin, staged);
    // A copy lands with all it needs beside it (Windows: its ConPTY).
    crate::platform::conpty_ready(staged)?;
    // The running core counts too: a newer one stays even when its file is
    // gone. One that is there but not ours to reach stops the install.
    let running = crate::client::existing(paths)?
        .map(|stream| crate::client::call(&stream, "server.status", json!({})))
        .transpose()?
        .map(|status| serde_json::from_value::<BuildInfo>(status["build"].clone()).ok());
    let restart = running_step(&candidate, running.as_ref().map(Option::as_ref))
        .map_err(|r| refused(r, running.as_ref().and_then(Option::as_ref).unwrap(), &candidate))?;
    let dest = installed(bin);
    let was = build_of(&dest);
    let replaced = files_step(&candidate, was.as_ref(), || crate::platform::conpty_ready(&dest).is_ok())
        .map_err(|r| refused(r, was.as_ref().unwrap(), &candidate))?;
    if replaced {
        put(staged, bin, &dest).map_err(|e| failed(format!("cannot put it at {}: {e}", dest.display())))?;
    }
    let (restarted, handover) = if restart { restart_onto(paths, &dest, &candidate)? } else { (false, None) };
    drop(lock);
    Ok(Landed { build: candidate, was, replaced, restarted, handover: handover.map(String::from) })
}

/// Puts the staged copy in place: one rename on Unix; on Windows nhc.exe and
/// its ConPTY together (checked against the pins first), all or none.
fn put(staged: &Path, bin: &Path, dest: &Path) -> std::io::Result<()> {
    crate::platform::put_landed(staged, bin, dest)
}

/// Removes temp copies of failed earlier installs, never one still arriving,
/// and (Windows) what earlier installs moved aside, once nothing runs it.
fn sweep(bin: &Path, own: &Path) {
    let own = if cfg!(windows) { own.parent().unwrap_or(own) } else { own };
    let own = own.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for entry in std::fs::read_dir(bin).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if stale(&name, &own, crate::platform::process_gone, age.unwrap_or_default()) {
            let _ = crate::platform::remove_staged(&entry.path());
        }
    }
    crate::platform::sweep_aside(bin);
}

/// What the installed binary says it is; None when it is missing or does not run.
fn build_of(bin: &Path) -> Option<BuildInfo> {
    let out =
        Command::new(bin).args(["build-info", "--json"]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| serde_json::from_slice(&out.stdout).ok()).flatten()
}

/// A running core on an older build restarts onto the installed one (its
/// terminals stay with the holder) and must come back as the candidate. The
/// new core starts from `<root>/bin/nhc`: this process's own path is gone.
/// Where this process may not start a core, it hands over instead: the
/// holder starts the new one ([`handed_over`]).
fn restart_onto(paths: &Paths, dest: &Path, candidate: &BuildInfo) -> Result<(bool, Option<&'static str>), RpcError> {
    let Some(stream) = crate::client::existing(paths)? else { return Ok((false, None)) };
    let refused = crate::platform::start_refusal().is_some();
    let before = if refused { Some(crate::client::call(&stream, "server.status", json!({}))?) } else { None };
    crate::client::call(&stream, "server.restart", json!({}))?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let _ = std::io::Read::read_to_end(&mut &stream, &mut Vec::new());
    if let Some(before) = before {
        let came = crate::client::await_handover(
            &before,
            crate::client::HANDOVER_WAIT,
            crate::client::status_probe(paths),
            crate::platform::pid_gone,
        )?;
        return handed_over(came, candidate);
    }
    // Where asking its status starts no core (Windows), the new one is started explicitly.
    let ask = if crate::platform::status_may_start_core() { "status" } else { "start" };
    let out = Command::new(dest).args(["--json", "server", ask]).stdin(Stdio::null()).output();
    let status: Option<Value> =
        out.ok().filter(|o| o.status.success()).and_then(|o| serde_json::from_slice(&o.stdout).ok());
    let running = status.as_ref().and_then(|s| serde_json::from_value::<BuildInfo>(s["build"].clone()).ok());
    if running.as_ref() != Some(candidate) {
        return Err(unverified(running.as_ref()));
    }
    Ok((true, None))
}

fn unverified(running: Option<&BuildInfo>) -> RpcError {
    let now = running.map_or("no core".into(), describe);
    RpcError::new(
        "install_unverified",
        format!("installed, but after its restart the core here runs {now}"),
        "check `nhc server status` there; an update retries the restart",
    )
}

/// A handover's outcome for an install: the holder brought back the
/// candidate, or no holder stayed (the installed file is the candidate:
/// the next connection starts it). Anything else is unverified.
fn handed_over(came: crate::client::Handover, candidate: &BuildInfo) -> Result<(bool, Option<&'static str>), RpcError> {
    use crate::client::Handover;
    match came {
        Handover::Back(status) => {
            let running = serde_json::from_value::<BuildInfo>(status["build"].clone()).ok();
            if running.as_ref() != Some(candidate) {
                return Err(unverified(running.as_ref()));
            }
            Ok((true, Some("holder")))
        }
        Handover::NoHolder => Ok((false, Some("next_connection"))),
        Handover::NotBack => Err(RpcError::new(
            "install_unverified",
            format!(
                "installed, but the core's holder did not start it again within {} s",
                crate::client::HANDOVER_WAIT.as_secs()
            ),
            "terminals kept running; the next start of the core runs the installed build, or an update retries the restart",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(seq: u64, commit: &str, config: &str) -> BuildInfo {
        BuildInfo { commit: commit.into(), patchset: "p".into(), release_seq: seq, config: config.into() }
    }

    #[test]
    fn a_copy_replaces_only_nothing_a_broken_copy_or_an_older_release() {
        let config = "dev:com.e:remote:scratch-test";
        let candidate = build(5, "c5", config);
        assert_eq!(replaces(&candidate, None), Ok(true));
        assert_eq!(replaces(&candidate, Some(&build(4, "c4", config))), Ok(true));
        assert_eq!(replaces(&candidate, Some(&candidate)), Ok(false));
        assert_eq!(replaces(&candidate, Some(&build(6, "c6", config))), Err(Refusal::MachineNewer));
        assert_eq!(replaces(&candidate, Some(&build(5, "c9", config))), Err(Refusal::BuildConflict));
        // Built for another config, even an older release: not ours to replace.
        let other = build(4, "c4", "dev:com.e:remote");
        assert_eq!(replaces(&candidate, Some(&other)), Err(Refusal::BuildConflict));
        let e = refused(Refusal::BuildConflict, &other, &candidate);
        assert_eq!(e.message, "the remote core here is built as dev:com.e:remote, not dev:com.e:remote:scratch-test");
        let e = refused(Refusal::MachineNewer, &build(6, "c6", config), &candidate);
        assert_eq!((e.kind.as_str(), e.hint.as_str()), ("machine_newer", "install a core of that release or newer"));
    }

    /// `--plan`: the installed file and the running core, each by the
    /// install's own rules, for a candidate that is the same, newer, older or
    /// another build than what is here.
    #[test]
    fn a_plan_decides_the_file_and_the_core_each_by_the_install_rules() {
        let config = "dev:com.e:remote";
        let (old, cur, new) = (build(4, "c4", config), build(5, "c5", config), build(6, "c6", config));
        let (fork, other) = (build(5, "c9", config), build(5, "c5", "dev:com.e:other"));
        let (replace, same, restart, none) = (("replace", None), ("same", None), ("restart", None), ("none", None));
        let (newer, conflict) = (("refused", Some("machine_newer")), ("refused", Some("build_conflict")));
        // What the file there would get: nothing or a broken copy, an older
        // release, the candidate itself, its ConPTY gone, or a refusal.
        let file = [
            (None, true, replace),
            (Some(&old), true, replace),
            (Some(&cur), true, same),
            (Some(&cur), false, replace),
            (Some(&new), true, newer),
            (Some(&fork), true, conflict),
            (Some(&other), true, conflict),
        ];
        // What the core there would get: none, one whose build is unreadable, ...
        let core = [
            (None, none),
            (Some(None), restart),
            (Some(Some(&old)), restart),
            (Some(Some(&cur)), same),
            (Some(Some(&new)), newer),
            (Some(Some(&fork)), conflict),
            (Some(Some(&other)), conflict),
        ];
        // Every pairing: neither place changes the other's decision.
        for (installed, conpty, want_files) in file {
            for (running, want_running) in core {
                let got = planned(&cur, installed, || conpty, running);
                assert_eq!(got, (want_files, want_running), "{installed:?} conpty {conpty} / {running:?}");
            }
        }
        // ConPTY is only looked at when the file would otherwise stay.
        let looked = std::cell::Cell::new(false);
        planned(&cur, Some(&old), || looked.replace(true), None);
        planned(&cur, Some(&new), || looked.replace(true), None);
        assert!(!looked.get());
        // The same rules seen from another candidate: an older one is refused
        // by both places, a newer one replaces and restarts.
        assert_eq!(planned(&old, Some(&cur), || true, Some(Some(&cur))), (newer, newer));
        assert_eq!(planned(&new, Some(&cur), || true, Some(Some(&cur))), (replace, restart));
    }

    #[test]
    fn a_handover_is_verified_by_what_the_holder_brought_back() {
        use crate::client::Handover;
        let config = "dev:com.e:remote";
        let (candidate, old) = (build(5, "c5", config), build(4, "c4", config));
        let back = |b: &BuildInfo| Handover::Back(json!({"build": b}));
        assert_eq!(handed_over(back(&candidate), &candidate), Ok((true, Some("holder"))));
        let e = handed_over(back(&old), &candidate).unwrap_err();
        assert_eq!((e.kind.as_str(), e.message.contains("c4")), ("install_unverified", true), "{e:?}");
        assert_eq!(handed_over(Handover::NoHolder, &candidate), Ok((false, Some("next_connection"))));
        let e = handed_over(Handover::NotBack, &candidate).unwrap_err();
        assert_eq!(
            (e.kind.as_str(), e.message.as_str()),
            ("install_unverified", "installed, but the core's holder did not start it again within 75 s")
        );
    }

    /// Without a handover the result is what it always was.
    #[test]
    fn a_result_without_a_handover_names_none() {
        let b = build(5, "c5", "dev:com.e:remote");
        let landed = Landed { build: b, was: None, replaced: true, restarted: true, handover: None };
        let keys: Vec<String> = serde_json::to_value(landed).unwrap().as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["build", "replaced", "restarted", "was"]);
    }

    /// Only Windows stages a folder; elsewhere a folder by that name is left alone.
    #[test]
    fn a_stale_staged_folder_is_removed_only_where_installs_stage_folders() {
        let bin =
            std::env::temp_dir().join(format!("hc-sweep-{}-{}", std::process::id(), crate::platform::random_hex()));
        let staged = bin.join(format!("{}2147483000", crate::branding::STAGED_PREFIX));
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join("nhc"), b"x").unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        #[cfg(windows)]
        let folder = {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_WRITE_ATTRIBUTES; FILE_FLAG_BACKUP_SEMANTICS opens a folder.
            std::fs::OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(&staged)
        };
        #[cfg(unix)]
        let folder = std::fs::File::open(&staged);
        folder.unwrap().set_modified(old).unwrap();
        sweep(&bin, &bin.join("own"));
        assert_eq!(staged.exists(), !cfg!(windows));
        let _ = std::fs::remove_dir_all(&bin);
    }

    #[test]
    fn expect_is_the_hex_of_a_builds_json() {
        let b = build(5, "c5", "dev:com.e:remote");
        let hex: String = serde_json::to_vec(&b).unwrap().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(parse_expect(&hex), Some(b));
        assert_eq!(parse_expect(&hex[1..]), None);
        assert_eq!(parse_expect("zz"), None);
    }

    #[test]
    fn only_old_copies_of_shells_that_are_gone_are_stale() {
        let prefix = crate::branding::STAGED_PREFIX;
        let (old, new) = (Duration::from_secs(600), Duration::from_secs(5));
        let gone = |pid| pid == 7;
        assert!(stale(&format!("{prefix}7"), &format!("{prefix}8"), gone, old));
        assert!(!stale(&format!("{prefix}7"), &format!("{prefix}7"), gone, old), "its own");
        assert!(!stale(&format!("{prefix}9"), &format!("{prefix}8"), gone, old), "a live shell's");
        assert!(!stale(&format!("{prefix}7"), &format!("{prefix}8"), gone, new), "still arriving");
        for other in ["nhc", "notes", &format!("{prefix}x")] {
            assert!(!stale(other, &format!("{prefix}8"), gone, old), "{other}");
        }
    }
}
