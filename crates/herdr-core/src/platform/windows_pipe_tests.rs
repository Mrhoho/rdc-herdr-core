//! Who a Nearshell client takes for its core: pipes made with each owner and
//! label, a medium-integrity client (this thread impersonating a filtered
//! copy of its token, as UAC filters an administrator) and, when CI names a
//! second local account (`NS_TEST_OTHER_USER`, `NS_TEST_OTHER_PW`), that
//! account holding the name first. Run elevated, as CI's runner is.

use super::windows_nearshell::{PipeRefusal, pipe_sddl, refusal_error, user_sid_text};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::*;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn pipe(tag: &str) -> PathBuf {
    let hex = &super::random_hex()[..8];
    PathBuf::from(format!(r"\\.\pipe\nearshell-test-{tag}-{}-{hex}", std::process::id()))
}

/// A listening pipe instance made with `sddl` (closed on drop).
struct Pipe(HANDLE);
impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn make(name: &Path, sddl: &str) -> Pipe {
    unsafe {
        let mut sd = null_mut();
        let text = wide(sddl);
        assert_ne!(ConvertStringSecurityDescriptorToSecurityDescriptorW(text.as_ptr(), 1, &mut sd, null_mut()), 0);
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let n = wide(&name.display().to_string());
        let h = CreateNamedPipeW(
            n.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            &sa,
        );
        LocalFree(sd);
        assert_ne!(h, INVALID_HANDLE_VALUE, "CreateNamedPipeW {}", GetLastError());
        Pipe(h)
    }
}

/// What a client gets, from one attempt (a squatter's pipe may have just
/// one instance): Ok, or why it refused and the code and message it reports.
fn dial(name: &Path) -> Result<(), (Option<PipeRefusal>, String)> {
    let Err(e) = super::connect(name) else { return Ok(()) };
    let why = e.get_ref().and_then(|e| e.downcast_ref::<PipeRefusal>()).copied();
    Err((why, refusal_error(&e).map_or_else(|| format!("io: {e}"), |r| format!("{}: {}", r.kind, r.message))))
}

fn label() -> &'static str {
    if super::windows_nearshell::elevated() { "HI" } else { "ME" }
}

#[test]
fn a_pipe_this_user_owns_is_its_core_whatever_label() {
    let sid = user_sid_text().unwrap();
    let name = pipe("mine");
    let _p = make(&name, &pipe_sddl(&sid, label()));
    assert_eq!(dial(&name), Ok(()));
}

#[test]
fn a_pipe_without_its_owner_or_with_a_forged_one_is_someone_elses() {
    let sid = user_sid_text().unwrap();
    // Without O:, an elevated creator's pipe is owned by Administrators.
    let unowned = format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})S:(ML;;NRNW;;;{})", label());
    let forged = format!("O:BAD:P(A;;GA;;;SY)(A;;GA;;;{sid})S:(ML;;NRNW;;;{})", label());
    for sddl in [unowned, forged] {
        let name = pipe("other-owner");
        let _p = make(&name, &sddl);
        if super::windows_nearshell::elevated() {
            let (why, text) = dial(&name).unwrap_err();
            assert_eq!(why, Some(PipeRefusal::NameTaken), "{sddl}");
            assert!(text.starts_with("pipe_name_taken:"), "{sddl}: {text}");
        } else {
            // Not elevated: Administrators can't be named owner; nothing to test.
            eprintln!("not elevated: {sddl} owned by this user");
        }
    }
}

/// A copy of this process's token filtered as UAC filters an administrator:
/// Administrators deny-only, privileges stripped, medium integrity.
fn medium_token() -> HANDLE {
    unsafe {
        let mut me = null_mut();
        assert_ne!(OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut me), 0);
        let mut admins = [0u8; 68];
        let mut n = admins.len() as u32;
        assert_ne!(CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), admins.as_mut_ptr().cast(), &mut n), 0);
        let disable = SID_AND_ATTRIBUTES { Sid: admins.as_mut_ptr().cast(), Attributes: 0 };
        let mut restricted = null_mut();
        let made = CreateRestrictedToken(
            me,
            LUA_TOKEN | DISABLE_MAX_PRIVILEGE,
            1,
            &disable,
            0,
            null(),
            0,
            null(),
            &mut restricted,
        );
        assert_ne!(made, 0, "CreateRestrictedToken {}", GetLastError());
        CloseHandle(me);
        let mut medium = null_mut();
        let m = wide("S-1-16-8192");
        assert_ne!(ConvertStringSidToSidW(m.as_ptr(), &mut medium), 0);
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: medium, Attributes: 0x20 } };
        let len = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(medium);
        assert_ne!(SetTokenInformation(restricted, TokenIntegrityLevel, (&raw const label).cast(), len), 0);
        LocalFree(medium);
        let mut imp = null_mut();
        let dup =
            DuplicateTokenEx(restricted, TOKEN_ALL_ACCESS, null(), SecurityImpersonation, TokenImpersonation, &mut imp);
        assert_ne!(dup, 0, "DuplicateTokenEx {}", GetLastError());
        CloseHandle(restricted);
        imp
    }
}

/// Runs `f` on this thread as `token`.
fn impersonating<T>(token: HANDLE, f: impl FnOnce() -> T) -> T {
    assert_ne!(unsafe { SetThreadToken(null(), token) }, 0);
    let v = f();
    unsafe {
        RevertToSelf();
        CloseHandle(token);
    }
    v
}

#[test]
fn a_medium_client_of_an_elevated_core_is_told_the_core_is_elevated() {
    if !super::windows_nearshell::elevated() {
        eprintln!("not elevated: no HI pipe to make");
        return;
    }
    let sid = user_sid_text().unwrap();
    let name = pipe("hi");
    let _p = make(&name, &pipe_sddl(&sid, "HI"));
    let (why, text) = impersonating(medium_token(), || dial(&name)).unwrap_err();
    // Whether READ_CONTROL reads an HI pipe's owner from medium decides
    // between the two; both are pipe_access_denied.
    eprintln!("medium client of an HI pipe: {why:?} ({text:?})");
    assert!(matches!(why, Some(PipeRefusal::Elevated | PipeRefusal::Denied)), "{why:?}");
    assert!(text.starts_with("pipe_access_denied:"), "{text}");
    // The same thread, back to its own token, opens it.
    assert_eq!(dial(&name), Ok(()));
}

/// Another local account (CI makes one) holding `name` first, its DACL
/// letting everyone in (`open`) or only itself; stopped on drop.
struct Squatter {
    process: HANDLE,
    stop: PathBuf,
}

impl Squatter {
    fn start(user: &str, pw: &str, name: &Path, open: bool) -> Squatter {
        let base =
            PathBuf::from(format!(r"C:\Users\Public\ns-squat-{}-{}", std::process::id(), &super::random_hex()[..8]));
        let (ready, stop) = (base.with_extension("ready"), base.with_extension("stop"));
        let short = name.file_name().unwrap().to_string_lossy();
        let everyone = if open {
            "$s.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule((New-Object System.Security.Principal.SecurityIdentifier('S-1-1-0')), 'FullControl', 'Allow')));"
        } else {
            ""
        };
        let script = format!(
            "$s = New-Object System.IO.Pipes.PipeSecurity; \
             $s.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule([System.Security.Principal.WindowsIdentity]::GetCurrent().User, 'FullControl', 'Allow'))); {everyone} \
             $p = New-Object System.IO.Pipes.NamedPipeServerStream('{short}', 'InOut', 10, 'Byte', 'None', 0, 0, $s); \
             Set-Content -LiteralPath '{}' 1; \
             while (-not (Test-Path -LiteralPath '{}')) {{ Start-Sleep -Milliseconds 100 }}",
            ready.display(),
            stop.display()
        );
        let mut cl = wide(&format!("powershell.exe -NoProfile -NonInteractive -Command \"{script}\""));
        let (u, d, p, cwd) = (wide(user), wide("."), wide(pw), wide(r"C:\Users\Public"));
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe {
            CreateProcessWithLogonW(
                u.as_ptr(),
                d.as_ptr(),
                p.as_ptr(),
                LOGON_WITH_PROFILE,
                null(),
                cl.as_mut_ptr(),
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                null(),
                cwd.as_ptr(),
                &si,
                &mut pi,
            )
        };
        assert_ne!(ok, 0, "CreateProcessWithLogonW {}", unsafe { GetLastError() });
        unsafe { CloseHandle(pi.hThread) };
        let squatter = Squatter { process: pi.hProcess, stop };
        let end = Instant::now() + Duration::from_secs(60);
        while !ready.exists() {
            assert!(Instant::now() < end, "the other account's pipe never came up");
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_file(&ready);
        squatter
    }
}

impl Drop for Squatter {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.stop, "");
        unsafe {
            if WaitForSingleObject(self.process, 10_000) == WAIT_TIMEOUT {
                TerminateProcess(self.process, 1);
            }
            CloseHandle(self.process);
        }
        let _ = std::fs::remove_file(&self.stop);
    }
}

#[test]
fn another_account_holding_the_name_is_reported_as_holding_it() {
    let (Ok(user), Ok(pw)) = (std::env::var("NS_TEST_OTHER_USER"), std::env::var("NS_TEST_OTHER_PW")) else {
        eprintln!("NS_TEST_OTHER_USER unset: no second account here");
        return;
    };
    // Everyone may open it: the owner check says whose it is.
    let name = pipe("squat-open");
    let squatter = Squatter::start(&user, &pw, &name, true);
    let (why, text) = dial(&name).unwrap_err();
    assert_eq!(why, Some(PipeRefusal::NameTaken), "{text}");
    assert!(text.starts_with("pipe_name_taken:"), "{text}");
    drop(squatter);
    // Only its owner may: error 5, then the owner if READ_CONTROL reads it.
    let name = pipe("squat-closed");
    let squatter = Squatter::start(&user, &pw, &name, false);
    let (why, text) = dial(&name).unwrap_err();
    eprintln!("restrictive squatter: {why:?} ({text:?})");
    match why {
        Some(PipeRefusal::NameTaken) => assert!(text.starts_with("pipe_name_taken:"), "{text}"),
        Some(PipeRefusal::Denied) => {
            assert!(text.starts_with("pipe_access_denied:") && text.contains("another account"), "{text}")
        }
        other => panic!("{other:?}: {text}"),
    }
    drop(squatter);
}

fn paths_at(name: &Path) -> crate::paths::Paths {
    let dir = std::env::temp_dir();
    crate::paths::Paths { socket: name.into(), holder_socket: name.into(), state: dir.clone(), config: dir }
}

/// Hints name what this machine has: Nearshell's devices, no Herdr app.
#[test]
fn no_hint_sends_the_user_to_herdr() {
    for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::NotFound] {
        let e = super::connect_error(&kind.into(), true).unwrap();
        assert!(e.hint.contains("from Nearshell") && !e.hint.contains("Herdr"), "{}", e.hint);
    }
}

/// Stop, restart and install ask whether a core runs: one that is there but
/// refuses this caller is said so, never taken for none.
#[test]
fn a_core_that_is_there_but_refuses_is_not_taken_for_none() {
    assert!(crate::client::existing(&paths_at(&pipe("nobody"))).unwrap().is_none());
    if !super::windows_nearshell::elevated() {
        eprintln!("not elevated: no forged owner or HI pipe to make");
        return;
    }
    let sid = user_sid_text().unwrap();
    let name = pipe("forged");
    let _p = make(&name, &format!("O:BAD:P(A;;GA;;;SY)(A;;GA;;;{sid})S:(ML;;NRNW;;;HI)"));
    let e = crate::client::existing(&paths_at(&name)).map(|s| s.is_some()).unwrap_err();
    assert_eq!(e.kind, "pipe_name_taken", "{}", e.message);
    let name = pipe("elevated");
    let _p = make(&name, &pipe_sddl(&sid, "HI"));
    let e =
        impersonating(medium_token(), || crate::client::existing(&paths_at(&name)).map(|s| s.is_some())).unwrap_err();
    assert_eq!(e.kind, "pipe_access_denied", "{}", e.message);
}

/// A core or holder making a name someone holds is told whose it is, as a
/// client would be: another account's, or this user's elevated one.
#[test]
fn making_a_held_name_says_whose_it_is() {
    if !super::windows_nearshell::elevated() {
        eprintln!("not elevated: no forged owner or HI pipe to make");
        return;
    }
    let kind = |e: std::io::Error| refusal_error(&e).map_or_else(|| format!("io: {e}"), |r| r.kind);
    let make_async = |name: &Path| {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async { super::AsyncListener::serve(name.into()).map(drop) })
    };
    let sid = user_sid_text().unwrap();
    // A name each: reading the owner opens the held pipe's one instance.
    let forged = |n: &str| {
        let name = pipe(n);
        let p = make(&name, &format!("O:BAD:P(A;;GA;;;SY)(A;;GA;;;{sid})S:(ML;;NRNW;;;HI)"));
        (name, p)
    };
    let (name, _p) = forged("held-forged-h");
    assert_eq!(kind(super::listen(&name).map(drop).unwrap_err()), "pipe_name_taken");
    // `serve` reports it as a client does: the code, and what to do about it.
    let said = crate::server::serve_error(make_async(&name).unwrap_err());
    assert_eq!(said.kind, "pipe_name_taken");
    assert!(!said.hint.is_empty(), "{said:?}");
    let (name, _p) = forged("held-forged-c");
    assert_eq!(kind(make_async(&name).unwrap_err()), "pipe_name_taken");
    let elevated = |n: &str| {
        let name = pipe(n);
        let p = make(&name, &pipe_sddl(&sid, "HI"));
        (name, p)
    };
    let (name, _p) = elevated("held-elevated-h");
    let holder = impersonating(medium_token(), || super::listen(&name).map(drop));
    assert_eq!(kind(holder.unwrap_err()), "pipe_access_denied");
    let (name, _p) = elevated("held-elevated-c");
    let core = impersonating(medium_token(), || make_async(&name));
    assert_eq!(kind(core.unwrap_err()), "pipe_access_denied");
}
