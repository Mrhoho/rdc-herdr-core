//! Nearshell's remote build on Windows: its root and pipe names, who may own
//! its pipes, the clock, install locking, and the ConPTY it ships.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Threading::*;

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}

/// Milliseconds since boot, sleep included (as Linux's CLOCK_BOOTTIME).
pub fn clock_ms() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

/// Waits for the lock on `file` (installs take turns on install.lock).
#[cfg(not(feature = "managed"))]
pub fn lock(file: &File) -> io::Result<()> {
    unsafe {
        let mut ov: windows_sys::Win32::System::IO::OVERLAPPED = zeroed();
        match LockFileEx(file.as_raw_handle() as HANDLE, LOCKFILE_EXCLUSIVE_LOCK, 0, 1, 0, &mut ov) {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }
}

/// No process has this pid here (a live or foreign one is not gone).
#[cfg(not(feature = "managed"))]
pub fn process_gone(pid: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let h = OwnedHandle::from_raw_handle(h as RawHandle);
        let mut code = 0u32;
        GetExitCodeProcess(h.as_raw_handle() as HANDLE, &mut code) != 0 && code != STILL_ACTIVE as u32
    }
}

/// Where Nearshell's build of `bundle` lives: `<Local AppData>\nearshell\<bundle>`
/// and a pipe named for the user's SID and `suffix`. An error is a message and a hint.
#[cfg(not(feature = "nearshell-test"))]
pub fn nearshell_place(bundle: &str, suffix: &str) -> Result<(PathBuf, PathBuf), (String, &'static str)> {
    let root = nearshell_root(bundle).map_err(|_| {
        ("this account has no local application data folder".to_string(), "check the account's profile")
    })?;
    let socket =
        nearshell_socket(suffix).map_err(|e| (format!("cannot read this account's SID: {e}"), "check the account"))?;
    Ok((root, socket))
}

/// `<Local AppData>\nearshell\<bundle-id>`, from the account's known folder
/// (not LOCALAPPDATA: a program's environment moves nothing).
#[cfg(not(feature = "nearshell-test"))]
fn nearshell_root(bundle: &str) -> io::Result<PathBuf> {
    use windows_sys::Win32::UI::Shell::{CSIDL_LOCAL_APPDATA, SHGetFolderPathW};
    let mut buf = [0u16; MAX_PATH as usize];
    let hr = unsafe { SHGetFolderPathW(null_mut(), CSIDL_LOCAL_APPDATA as i32, null_mut(), 0, buf.as_mut_ptr()) };
    let len = buf.iter().position(|c| *c == 0).unwrap_or(0);
    if hr != 0 || len == 0 {
        return Err(io::Error::other("local application data folder unavailable"));
    }
    let local = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    if !local.is_absolute() {
        return Err(io::Error::other("invalid local application data folder"));
    }
    Ok(local.join("nearshell").join(bundle))
}

/// The core's pipe: `\\.\pipe\nearshell-<user SID>-<bundle hash>-c`; holders
/// beside it (`…-c.holder.<id>.sock`). Pipe names are machine-wide, so the
/// user's SID keeps two accounts apart, and the owner check keeps them honest.
#[cfg(not(feature = "nearshell-test"))]
fn nearshell_socket(suffix: &str) -> io::Result<PathBuf> {
    Ok(pipe_name("nearshell", &user_sid_text()?, suffix))
}

/// A test build's pipe, named after its scratch root (the root holds no sockets on Windows).
#[cfg(feature = "nearshell-test")]
pub fn nearshell_test_socket(root: &Path) -> io::Result<PathBuf> {
    use sha2::Digest;
    let key = root.to_string_lossy().to_lowercase();
    let hash: String = sha2::Sha256::digest(key.as_bytes())[..4].iter().map(|b| format!("{b:02x}")).collect();
    Ok(pipe_name("nearshell-test", &user_sid_text()?, &hash))
}

pub fn pipe_name(prefix: &str, sid: &str, suffix: &str) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\{prefix}-{sid}-{suffix}-c"))
}

// --- ConPTY ------------------------------------------------------------------

pub(super) const CONPTY_MISSING: &str = "conpty_missing: the ConPTY this build ships (conpty\\conpty.dll, conpty\\x64\\OpenConsole.exe beside it) is missing or not the one it was built with";

/// `conpty_missing` as a caller sees it.
pub fn conpty_missing() -> crate::rpc::RpcError {
    crate::rpc::RpcError::new(
        "conpty_missing",
        CONPTY_MISSING.trim_start_matches("conpty_missing: "),
        "install this build again: an install brings its ConPTY",
    )
}

/// Before a core serves: the ConPTY beside it is the one this build ships,
/// byte for byte (checked once here; terminals only find the files).
pub fn check_conpty(exe: &Path) -> io::Result<()> {
    use sha2::Digest;
    let dir = exe.parent().ok_or_else(|| io::Error::other("no folder"))?;
    for (file, want) in crate::remote_build::CONPTY {
        let got = std::fs::read(dir.join(file)).map(|b| hex(&sha2::Sha256::digest(&b)));
        if got.as_deref().ok() != Some(want) {
            return Err(io::Error::other(CONPTY_MISSING));
        }
    }
    Ok(())
}

// --- Speed --------------------------------------------------------------------

/// Turns off execution speed throttling (EcoQoS) for this process: a core
/// and its holder answer a device at once, whatever window has focus. Set
/// only: Windows 10 does not read it back.
pub fn no_power_throttling() -> io::Result<()> {
    let state = power_state(0);
    let ok = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Execution speed throttling, its control bit set (we decide), its state bit as given.
fn power_state(state: u32) -> PROCESS_POWER_THROTTLING_STATE {
    PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: state,
    }
}

/// The files an install puts in `<root>\bin`, as they sit in the staged folder.
const LANDED: [&str; 3] = ["nhc.exe", r"conpty\conpty.dll", r"conpty\x64\OpenConsole.exe"];
/// What an install moves aside: `<file>.nhc.old.<pid>-<8 hex>`.
const ASIDE: &str = ".nhc.old.";

/// Puts the staged folder's nhc.exe and ConPTY in `bin` as one: its ConPTY
/// checked against the pins, each file in place moved aside, the new one
/// moved in; any failure moves everything back. What runs now (a holder,
/// its terminals' OpenConsole) keeps running from the moved-aside files.
#[cfg(not(feature = "managed"))]
pub fn land_files(staged: &Path, bin: &Path) -> io::Result<()> {
    check_conpty(&staged.join("nhc.exe"))?;
    let tag = format!("{}-{}", std::process::id(), &super::random_hex()[..8]);
    let pairs: Vec<(PathBuf, PathBuf)> = LANDED.iter().map(|f| (staged.join(f), bin.join(f))).collect();
    swap_group(&pairs, &tag)
}

/// Each (new, final) pair: the final one moved aside, the new one moved in;
/// on failure every step so far is undone, newest first.
pub(crate) fn swap_group(pairs: &[(PathBuf, PathBuf)], tag: &str) -> io::Result<()> {
    swap_group_with(pairs, tag, &|from, to| super::windows_swap::retry(|| std::fs::rename(from, to)))
}

/// What an install keeps when it could not put an old file back:
/// `<file>.nhc.keep.<tag>`, which no later sweep removes.
const KEEP: &str = ".nhc.keep.";

/// [`swap_group`], moving files with `mv`.
fn swap_group_with(
    pairs: &[(PathBuf, PathBuf)],
    tag: &str,
    mv: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let named = |p: &Path, mark: &str| PathBuf::from(format!("{}{mark}{tag}", p.display()));
    // An old file that can't go back where it was: kept, under a name sweeps leave.
    let mut kept = 0;
    let mut keep = |old: &Path, to: &Path| {
        kept += 1;
        let _ = std::fs::rename(old, named(to, KEEP));
    };
    // (final, its moved-aside old one) for each file swapped so far.
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for (new, to) in pairs {
        let mut old = None;
        let step = std::fs::create_dir_all(to.parent().expect("a folder")).and_then(|()| {
            if to.exists() {
                let aside = named(to, ASIDE);
                mv(to, &aside)?;
                old = Some(aside);
            }
            mv(new, to)
        });
        if let Err(e) = step {
            if let Some(old) = &old
                && mv(old, to).is_err()
            {
                keep(old, to);
            }
            for ((to, old), (new, _)) in done.iter().rev().zip(pairs.iter().rev().skip(pairs.len() - done.len())) {
                // The new file goes back where it was staged; the old one back in place.
                let back = mv(to, new);
                if let Some(old) = old
                    && (back.is_err() || mv(old, to).is_err())
                {
                    keep(old, to);
                }
            }
            if kept > 0 {
                return Err(io::Error::other(format!(
                    "{e}; and {kept} old file(s) could not be put back: kept beside where they were as <name>{KEEP}{tag}"
                )));
            }
            return Err(e);
        }
        done.push((to.clone(), old));
    }
    Ok(())
}

/// Puts an install's staged folder (`staged` is its nhc.exe) in `bin`: [`land_files`].
#[cfg(not(feature = "managed"))]
pub fn put_landed(staged: &Path, bin: &Path, _dest: &Path) -> io::Result<()> {
    land_files(staged.parent().ok_or_else(|| io::Error::other("staged in no folder"))?, bin)
}

/// Removes an earlier install's temp copy: its staged folder here.
#[cfg(not(feature = "managed"))]
pub fn remove_staged(path: &Path) -> io::Result<()> {
    if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
}

/// Removes what earlier installs moved aside, unless something still runs it.
#[cfg(not(feature = "managed"))]
pub fn sweep_aside(bin: &Path) {
    for dir in [bin.to_path_buf(), bin.join("conpty"), bin.join(r"conpty\x64")] {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((was, _)) = name.split_once(ASIDE) else { continue };
            // Nothing where it was: an install could not put it back, keep it.
            if entry.path().with_file_name(was).exists() {
                let _ = std::fs::remove_file(entry.path()); // still mapped: next time
            }
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// --- Tokens and SIDs ---------------------------------------------------------

/// A token's TOKEN_USER (the SID points into the buffer).
fn token_user(token: HANDLE) -> io::Result<Vec<usize>> {
    unsafe {
        let mut n = 0u32;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut n);
        let mut user = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), n, &mut n) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(user)
    }
}

fn sid_of(user: &[usize]) -> PSID {
    unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}

fn process_token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(token as RawHandle) })
}

/// Who this thread acts as: its own token when it impersonates, else the process's.
fn effective_token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } != 0 {
        return Ok(unsafe { OwnedHandle::from_raw_handle(token as RawHandle) });
    }
    process_token()
}

fn sid_text(sid: PSID) -> io::Result<String> {
    unsafe {
        let mut text = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(out)
    }
}

/// This process's user, as `S-1-5-21-…`.
pub fn user_sid_text() -> io::Result<String> {
    let token = process_token()?;
    sid_text(sid_of(&token_user(token.as_raw_handle() as HANDLE)?))
}

/// The SDDL of every Nearshell pipe: owned by the user whatever the creator's
/// elevation (an elevated creator's default owner is Administrators, which
/// the owner check would refuse), open to the user and SYSTEM, and labelled
/// as upstream labels them: an elevated core's pipe is out of a normal
/// process's reach.
pub(super) fn pipe_sddl(sid: &str, level: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;SY)(A;;GA;;;{sid})S:(ML;;NRNW;;;{level})")
}

// --- Where this process runs ---------------------------------------------------

/// What decides whether this process may start the core: its primary token
/// (a thread's impersonation does not change who a started core is) and the
/// job it runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartContext {
    /// INTERACTIVE (S-1-5-4) is among its groups, not deny-only: an interactive logon.
    pub interactive: bool,
    /// The Terminal Services session it runs in (0: services and ssh).
    pub session: u32,
    /// Its TOKEN_ELEVATION_TYPE: Default (1), Full (2: UAC's elevated half), Limited (3).
    pub elevation: i32,
    /// Its mandatory integrity level's RID (Low 0x1000, Medium 0x2000, High 0x3000).
    pub integrity: u32,
    /// An AppContainer (a sandboxed app's) token.
    pub app_container: bool,
    /// The limit flags of the job it is directly in; None: in no job.
    pub job: Option<u32>,
}

const INTERACTIVE: &str = "S-1-5-4";
/// SECURITY_MANDATORY_MEDIUM_RID: a normal window's integrity, the least that starts a core.
const MEDIUM: u32 = 0x2000;
/// SE_GROUP_USE_FOR_DENY_ONLY: a group that only takes access away.
const DENY_ONLY: u32 = 0x10;

/// This process's [`StartContext`], read from its primary token and its job.
pub fn start_context() -> io::Result<StartContext> {
    let token = process_token()?;
    let h = token.as_raw_handle() as HANDLE;
    let interactive = token_groups(h)?.iter().any(|(sid, attrs)| sid == INTERACTIVE && attrs & DENY_ONLY == 0);
    Ok(StartContext {
        interactive,
        session: token_u32(h, TokenSessionId)?,
        elevation: token_u32(h, TokenElevationType)? as i32,
        integrity: integrity_rid(h)?,
        app_container: token_u32(h, TokenIsAppContainer)? != 0,
        job: direct_job()?,
    })
}

/// A token's mandatory integrity level, as its label SID's last RID.
fn integrity_rid(token: HANDLE) -> io::Result<u32> {
    unsafe {
        let mut n = 0u32;
        GetTokenInformation(token, TokenIntegrityLevel, null_mut(), 0, &mut n);
        let mut buf = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(token, TokenIntegrityLevel, buf.as_mut_ptr().cast(), n, &mut n) == 0 {
            return Err(io::Error::last_os_error());
        }
        let sid = (*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return Err(io::Error::other("integrity label without a RID"));
        }
        Ok(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

/// A fixed-size TOKEN_INFORMATION_CLASS value (a DWORD or an enum).
fn token_u32(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<u32> {
    let mut value = 0u32;
    let mut n = 0u32;
    if unsafe { GetTokenInformation(token, class, (&raw mut value).cast(), size_of::<u32>() as u32, &mut n) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(value)
}

/// A token's groups: each SID as text, with its attributes.
fn token_groups(token: HANDLE) -> io::Result<Vec<(String, u32)>> {
    unsafe {
        let mut n = 0u32;
        GetTokenInformation(token, TokenGroups, null_mut(), 0, &mut n);
        let mut buf = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(token, TokenGroups, buf.as_mut_ptr().cast(), n, &mut n) == 0 {
            return Err(io::Error::last_os_error());
        }
        let groups = buf.as_ptr().cast::<TOKEN_GROUPS>();
        let count = (*groups).GroupCount as usize;
        let first = (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>();
        (0..count)
            .map(|i| {
                let g = &*first.add(i);
                Ok((sid_text(g.Sid)?, g.Attributes))
            })
            .collect()
    }
}

/// The limit flags of the job this process is directly in (a nested job's
/// innermost one); None when it is in none.
fn direct_job() -> io::Result<Option<u32>> {
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let mut inside = 0;
        if IsProcessInJob(GetCurrentProcess(), null_mut(), &mut inside) == 0 {
            return Err(io::Error::last_os_error());
        }
        if inside == 0 {
            return Ok(None);
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        if QueryInformationJobObject(
            null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(limits.BasicLimitInformation.LimitFlags))
    }
}

/// The start rule: only an interactive logon's process, in a desktop
/// session, that is not UAC's elevated half, at a normal window's integrity
/// or above and not in an AppContainer starts the core. Not over ssh
/// (NETWORK, session 0), from a service, a batch or S4U task, an
/// administrator window (Full), nor a sandboxed (Low, Untrusted or
/// AppContainer) process; Default (UAC off, the built-in Administrator) and
/// Limited (a normal window) start it on the desktop.
pub fn may_start(c: &StartContext) -> bool {
    c.interactive
        && c.session != 0
        && c.elevation != TokenElevationTypeFull
        && c.integrity >= MEDIUM
        && !c.app_container
}

const KILL_ON_CLOSE: u32 = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
const BREAKAWAY_OK: u32 = 0x800; // JOB_OBJECT_LIMIT_BREAKAWAY_OK
const SILENT_BREAKAWAY_OK: u32 = 0x1000; // JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK

/// A core this process starts would stay in its job, which ends it on
/// closing: kill-on-close, and leaving it allowed neither way.
pub fn job_keeps_core(flags: u32) -> bool {
    flags & KILL_ON_CLOSE != 0 && flags & (BREAKAWAY_OK | SILENT_BREAKAWAY_OK) == 0
}

/// A core in this job ends when the job closes (the core's own check: it
/// is in the job, whatever let it in).
pub fn job_ends_core(flags: u32) -> bool {
    flags & KILL_ON_CLOSE != 0
}

/// Where the start rule reads from. A test build takes it from
/// NEARSHELL_TEST_START_CONTEXT (`<interactive 0|1>:<session>:<default|full|limited>[:<job flags hex>]`,
/// or `@<file>` holding that), else a desktop window's: its tests run under
/// cargo, in a job that ends on closing, and drive refused contexts this way.
fn context() -> io::Result<StartContext> {
    #[cfg(feature = "nearshell-test")]
    return test_context(std::env::var("NEARSHELL_TEST_START_CONTEXT").ok());
    #[cfg(not(feature = "nearshell-test"))]
    start_context()
}

#[cfg(feature = "nearshell-test")]
fn test_context(given: Option<String>) -> io::Result<StartContext> {
    let Some(given) = given else {
        return Ok(StartContext {
            interactive: true,
            session: 1,
            elevation: TokenElevationTypeLimited,
            integrity: MEDIUM,
            app_container: false,
            job: None,
        });
    };
    let text = match given.strip_prefix('@') {
        Some(file) => std::fs::read_to_string(file)?,
        None => given,
    };
    parse_context(text.trim()).ok_or_else(|| io::Error::other(format!("not a start context: {text}")))
}

/// `<interactive 0|1>:<session>:<default|full|limited>[:<job flags hex, or -
/// for none>[:<integrity>]]`, the integrity one of [`integrity_named`]'s
/// (Medium when not given).
#[cfg_attr(not(any(test, feature = "nearshell-test")), allow(dead_code))]
fn parse_context(text: &str) -> Option<StartContext> {
    let mut parts = text.split(':');
    let interactive = match parts.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let session = parts.next()?.parse().ok()?;
    let elevation = match parts.next()? {
        "default" => TokenElevationTypeDefault,
        "full" => TokenElevationTypeFull,
        "limited" => TokenElevationTypeLimited,
        _ => return None,
    };
    let job = match parts.next() {
        None | Some("-") => None,
        Some(flags) => Some(u32::from_str_radix(flags, 16).ok()?),
    };
    let (integrity, app_container) = parts.next().map_or(Some((MEDIUM, false)), integrity_named)?;
    parts.next().is_none().then_some(StartContext { interactive, session, elevation, integrity, app_container, job })
}

/// An integrity level by name (as the shared vectors write it): its RID,
/// and whether it is an AppContainer's (which runs at Low).
#[cfg_attr(not(any(test, feature = "nearshell-test")), allow(dead_code))]
fn integrity_named(name: &str) -> Option<(u32, bool)> {
    Some(match name {
        "untrusted" => (0, false),
        "low" => (0x1000, false),
        "medium" => (MEDIUM, false),
        "medium_plus" => (0x2100, false),
        "high" => (0x3000, false),
        "system" => (0x4000, false),
        "appcontainer" => (0x1000, true),
        _ => return None,
    })
}

/// `core_unavailable`: who this process runs as starts no core here.
fn not_here() -> crate::rpc::RpcError {
    crate::rpc::RpcError::new(
        "core_unavailable",
        "this Windows computer's core starts only from its desktop sign-in, in a normal (not administrator) window or by Nearshell's service: not over ssh, from a service, from a task outside the desktop sign-in, or from an administrator window",
        format!(
            "run {} in a normal window on the desktop, or wait for this computer's Nearshell service to start the core",
            crate::branding::COMMAND
        ),
    )
}

/// `core_job_bound`: the core would live in a job that ends it.
fn job_bound(serving: bool) -> crate::rpc::RpcError {
    let message = if serving {
        "this core runs in a job that ends everything in it when the job closes: it would not outlive what started it"
    } else {
        "this process runs in a job that ends everything it starts when the job closes, and won't let the core leave it"
    };
    crate::rpc::RpcError::new(
        "core_job_bound",
        message,
        format!(
            "let this computer's Nearshell service start the core, or run {} server start in a normal window outside this launcher; after that {} here only connects to it",
            crate::branding::COMMAND,
            crate::branding::COMMAND
        ),
    )
}

/// `start_context_unreadable`: the token or job could not be read. Refused
/// (this time: it says nothing of who this process is).
fn unreadable(e: &io::Error) -> crate::rpc::RpcError {
    crate::rpc::RpcError::new(
        "start_context_unreadable",
        format!(
            "cannot read who this process runs as or the job it runs in (os error {})",
            e.raw_os_error().unwrap_or(0)
        ),
        "retry; if it keeps failing, start the core from a normal window on the desktop",
    )
}

/// Why `c` may not start a core (`serving`: be the core) here, if so: the
/// start rule on its primary token, then its job (a starter's: a core it
/// starts would stay there; a core's own: it is there).
fn verdict(c: io::Result<StartContext>, serving: bool) -> Option<crate::rpc::RpcError> {
    let c = match c {
        Ok(c) => c,
        Err(e) => return Some(unreadable(&e)),
    };
    if !may_start(&c) {
        return Some(not_here());
    }
    let bound = if serving { job_ends_core } else { job_keeps_core };
    c.job.filter(|f| bound(*f)).map(|_| job_bound(serving))
}

/// Why this process may not start a core here, if so.
pub(super) fn refuse_start() -> Option<crate::rpc::RpcError> {
    verdict(context(), false)
}

/// Why this process may not serve as the core, if so: also when it already
/// sits in a job that ends it (however it got there).
pub(super) fn refuse_serve() -> Option<crate::rpc::RpcError> {
    verdict(context(), true)
}

/// Whether this process runs elevated (its pipes get the HI label).
#[cfg(test)]
pub(super) fn elevated() -> bool {
    let Ok(token) = process_token() else { return false };
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut n = 0u32;
    let size = size_of::<TOKEN_ELEVATION>() as u32;
    let ok = unsafe {
        GetTokenInformation(token.as_raw_handle() as HANDLE, TokenElevation, (&raw mut elevation).cast(), size, &mut n)
    };
    ok != 0 && elevation.TokenIsElevated != 0
}

// --- Pipe owners -----------------------------------------------------------

/// Why a Nearshell client would not use a pipe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PipeRefusal {
    /// Another account owns a pipe by this name.
    NameTaken,
    /// The user's own core, started elevated: this process can't open it.
    Elevated,
    /// Access denied and its owner unreadable: either of the above.
    Denied,
}

impl std::fmt::Display for PipeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PipeRefusal::NameTaken => "pipe_name_taken",
            PipeRefusal::Elevated | PipeRefusal::Denied => "pipe_access_denied",
        })
    }
}

impl std::error::Error for PipeRefusal {}

pub(super) fn refused(why: PipeRefusal) -> io::Error {
    let kind = if why == PipeRefusal::NameTaken { io::ErrorKind::AddrInUse } else { io::ErrorKind::PermissionDenied };
    io::Error::new(kind, why)
}

/// Whether `handle`'s owner is the user this thread acts as.
fn owned_by_me(handle: HANDLE) -> io::Result<bool> {
    unsafe {
        let (mut owner, mut sd) = (null_mut(), null_mut());
        let status = GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let token = effective_token();
        let user = token.and_then(|t| token_user(t.as_raw_handle() as HANDLE));
        let mine = user.map(|u| EqualSid(owner, sid_of(&u)) != 0);
        LocalFree(sd);
        mine
    }
}

/// An opened pipe is ours only if the user owns it: by SID, never by
/// SDDL text (the built-in Administrator's shows as an alias).
pub(super) fn check_owner(handle: HANDLE) -> io::Result<()> {
    match owned_by_me(handle) {
        Ok(true) => Ok(()),
        Ok(false) => Err(refused(PipeRefusal::NameTaken)),
        Err(e) => Err(e),
    }
}

/// Access denied opening `name`: ours elevated, or another account's.
/// Asked by opening it again for its owner alone (this takes one of its
/// instances for a moment).
pub(super) fn denied(name: &[u16]) -> io::Error {
    let h = unsafe {
        let flags = SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;
        CreateFileW(name.as_ptr(), READ_CONTROL, 0, null(), OPEN_EXISTING, flags, null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return refused(PipeRefusal::Denied);
    }
    let h = unsafe { OwnedHandle::from_raw_handle(h as RawHandle) };
    refused(match owned_by_me(h.as_raw_handle() as HANDLE) {
        Ok(true) => PipeRefusal::Elevated,
        Ok(false) => PipeRefusal::NameTaken,
        Err(_) => PipeRefusal::Denied,
    })
}

/// The client error for a refused pipe, if this is one.
pub(super) fn refusal_error(error: &io::Error) -> Option<crate::rpc::RpcError> {
    let why = error.get_ref()?.downcast_ref::<PipeRefusal>()?;
    let cli = crate::branding::COMMAND;
    let (message, hint) = match why {
        PipeRefusal::NameTaken => (
            "another account on this computer holds the name of this core's pipe".to_string(),
            "an administrator can end that account's processes, or that account can sign out; then retry".to_string(),
        ),
        PipeRefusal::Elevated => (
            "this computer's core was started from an elevated (administrator) window: this process cannot open its pipe".into(),
            format!("stop it from an elevated window ({cli} server stop), or retry from a normal window"),
        ),
        PipeRefusal::Denied => (
            "this process cannot open the core's pipe: a core started from an elevated (administrator) window, or another account holding its name".into(),
            format!(
                "stop an elevated core from an elevated window ({cli} server stop), or have an administrator end the other account's processes; then retry"
            ),
        ),
    };
    Some(crate::rpc::RpcError::new(&why.to_string(), message, hint))
}

// --- The root's ACL ----------------------------------------------------------

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// The rule Go and Rust share for state and core roots: owned by the user or
/// Administrators, and no one but the user, SYSTEM and Administrators allowed in.
pub fn acl_ok(user: &str, owner: &str, allowed: &[String]) -> bool {
    let known = |sid: &str| sid == user || sid == SYSTEM || sid == ADMINISTRATORS;
    (owner == user || owner == ADMINISTRATORS) && allowed.iter().all(|sid| known(sid))
}

/// `O:<user>D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;<user>)`: what the root is made with.
fn root_sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{sid})")
}

/// The root is private (the pipe's owner is checked on every dial).
pub fn nearshell_private(root: &Path, _socket: &Path) -> Result<(), crate::rpc::RpcError> {
    nearshell_private_root(root)
}

/// The root: made private if missing (with its parents), refused if anyone
/// else may get in. Never repaired.
pub fn nearshell_private_root(root: &Path) -> Result<(), crate::rpc::RpcError> {
    let insecure = || {
        crate::rpc::RpcError::new(
            "state_dir_insecure",
            "the Nearshell folder of this account is open to other accounts",
            "only this account, SYSTEM and Administrators may have access to it; fix its permissions or remove it, then retry",
        )
    };
    let unusable = |e: io::Error| {
        crate::rpc::RpcError::new(
            "nearshell_address",
            format!("cannot create the Nearshell folder of this account: {e}"),
            "check the account's local application data folder",
        )
    };
    let user = user_sid_text().map_err(unusable)?;
    if !root.exists() {
        if let Some(parent) = root.parent() {
            std::fs::create_dir_all(parent).map_err(unusable)?;
        }
        create_private_dir(root, &user).map_err(unusable)?;
    }
    let (owner, allowed) = dir_security(root).map_err(|_| insecure())?;
    if acl_ok(&user, &owner, &allowed) { Ok(()) } else { Err(insecure()) }
}

fn create_private_dir(path: &Path, sid: &str) -> io::Result<()> {
    unsafe {
        let sddl = wide(root_sddl(sid).as_ref());
        let mut sd = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut())
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let made = CreateDirectoryW(wide(path.as_os_str()).as_ptr(), &sa);
        let err = io::Error::last_os_error();
        LocalFree(sd);
        match made {
            0 if err.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) => Ok(()),
            0 => Err(err),
            _ => Ok(()),
        }
    }
}

/// A folder's owner and the SIDs its DACL allows anything.
fn dir_security(path: &Path) -> io::Result<(String, Vec<String>)> {
    unsafe {
        let (mut owner, mut dacl, mut sd) = (null_mut(), null_mut(), null_mut());
        let status = GetNamedSecurityInfoW(
            wide(path.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = (|| {
            let owner = sid_text(owner)?;
            // A missing DACL lets everyone in.
            if dacl.is_null() {
                return Ok((owner, vec!["S-1-1-0".into()]));
            }
            let mut size: ACL_SIZE_INFORMATION = zeroed();
            if GetAclInformation(
                dacl,
                (&raw mut size).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut allowed = Vec::new();
            for i in 0..size.AceCount {
                let mut ace: *mut c_void = null_mut();
                if GetAce(dacl, i, &mut ace) == 0 {
                    return Err(io::Error::last_os_error());
                }
                let header = &*ace.cast::<ACE_HEADER>();
                match header.AceType {
                    0 => {
                        // ACCESS_ALLOWED_ACE: the SID starts at SidStart.
                        let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                        allowed.push(sid_text((&raw mut (*ace).SidStart).cast())?);
                    }
                    1 => {} // denies only take away
                    // Any other kind that might allow: unknown here, so not ours.
                    _ => allowed.push(format!("ace-type-{}", header.AceType)),
                }
            }
            Ok((owner, allowed))
        })();
        LocalFree(sd);
        result
    }
}

// --- Paths -------------------------------------------------------------------

/// The long form of a folder Windows may name by its 8.3 short name
/// (`C:\Users\RUNNER~1`): as is when it can't be expanded.
pub fn long_path(path: &str) -> String {
    if !path.contains('~') {
        return path.into();
    }
    let short = wide(path.as_ref());
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetLongPathNameW(short.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return path.into();
    }
    String::from_utf16(&buf[..n]).unwrap_or_else(|_| path.into())
}

/// An absolute folder as a program reports one here: `C:\…` or `\\server\share\…`.
pub fn is_absolute_folder(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || path.starts_with(r"\\")
}

/// What separates a folder's parts here: either slash.
pub const FOLDER_SEPARATORS: &[char] = &['\\', '/'];

/// Two folder names for the same folder: Windows ignores case.
pub fn same_folder(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names_are_per_user_and_bundle_and_fit() {
        let sid = "S-1-5-21-1004336348-1177238915-682003330-1001";
        let name = pipe_name("nearshell", sid, "445dd0fd");
        assert_eq!(name, Path::new(r"\\.\pipe\nearshell-S-1-5-21-1004336348-1177238915-682003330-1001-445dd0fd-c"));
        assert_eq!(
            name.with_extension("holder.sock"),
            Path::new(r"\\.\pipe\nearshell-S-1-5-21-1004336348-1177238915-682003330-1001-445dd0fd-c.holder.sock")
        );
        // The longest SID there can be (15 sub-authorities) still leaves a holder room.
        let longest = format!("S-1-{}{}", u64::MAX, format!("-{}", u32::MAX).repeat(15));
        let holder = pipe_name("nearshell-test", &longest, "ffffffff").with_extension("holder.sock");
        assert!(holder.as_os_str().len() + 1 + crate::paths::HOLDER_ID + 5 <= super::super::MAX_SOCKET_PATH);
    }

    #[test]
    fn the_pipe_is_always_the_users_and_labelled_by_elevation() {
        assert_eq!(
            pipe_sddl("S-1-5-21-1-2-3-1001", "HI"),
            "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;SY)(A;;GA;;;S-1-5-21-1-2-3-1001)S:(ML;;NRNW;;;HI)"
        );
    }

    /// What this process's token and job say (CI prints it with --nocapture:
    /// the start rule is checked against the runner's own context).
    #[test]
    fn the_start_context_of_this_process_reads() {
        let context = start_context().unwrap();
        let token = process_token().unwrap();
        let logons = [
            ("S-1-5-4", "INTERACTIVE"),
            ("S-1-5-2", "NETWORK"),
            ("S-1-5-3", "BATCH"),
            ("S-1-5-6", "SERVICE"),
            ("S-1-5-14", "REMOTE_INTERACTIVE"),
            ("S-1-2-1", "CONSOLE_LOGON"),
        ];
        let groups: Vec<String> = token_groups(token.as_raw_handle() as HANDLE)
            .unwrap()
            .into_iter()
            .filter_map(|(sid, attrs)| {
                let name = logons.iter().find(|(s, _)| *s == sid)?.1;
                Some(format!("{name}(0x{attrs:x})"))
            })
            .collect();
        println!("start context: {context:?}; logon groups: {groups:?}; elevated: {}", elevated());
    }

    /// A core and its holder turn off execution speed throttling as they
    /// start (`platform::full_speed`). Where Windows reads it back (not
    /// Windows 10), it reads as set and off.
    #[test]
    fn a_core_turns_off_execution_speed_throttling() {
        super::super::full_speed();
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        let ok = unsafe {
            GetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw mut state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        };
        if ok == 0 {
            eprintln!("this Windows does not read throttling back: {}", io::Error::last_os_error());
            return;
        }
        println!("throttling read back: control 0x{:x} state 0x{:x}", state.ControlMask, state.StateMask);
        assert_ne!(state.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0, "not set");
        assert_eq!(state.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0, "throttled");
        assert_eq!(
            (power_state(0).ControlMask, power_state(0).StateMask),
            (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0)
        );
    }

    #[test]
    fn the_start_rule_follows_the_shared_vectors() {
        let rows = vectors()["start"].as_array().unwrap().clone();
        assert!(rows.len() >= 16);
        for v in rows {
            let elevation = match v["elevation"].as_str().unwrap() {
                "default" => TokenElevationTypeDefault,
                "full" => TokenElevationTypeFull,
                "limited" => TokenElevationTypeLimited,
                other => panic!("{other}"),
            };
            let (integrity, app_container) = integrity_named(v["integrity"].as_str().unwrap()).unwrap();
            let c = StartContext {
                interactive: v["interactive"].as_bool().unwrap(),
                session: v["session"].as_u64().unwrap() as u32,
                elevation,
                integrity,
                app_container,
                job: None,
            };
            assert_eq!(may_start(&c), v["start"].as_bool().unwrap(), "{v}");
        }
    }

    /// A token or job that could not be read refuses, with its own code: not
    /// the start rule's, which a holder takes as final.
    #[test]
    fn an_unreadable_start_context_refuses_but_not_for_good() {
        let e = verdict(Err(io::Error::from_raw_os_error(5)), false).unwrap();
        assert_eq!(e.kind, "start_context_unreadable", "{e:?}");
        assert!(!crate::client::refused_for_good(&e));
        assert_eq!(verdict(Err(io::Error::from_raw_os_error(5)), true).unwrap().kind, "start_context_unreadable");
        let ssh = parse_context("0:0:default:2800").unwrap();
        assert!(crate::client::refused_for_good(&verdict(Ok(ssh), false).unwrap()));
        let desktop = parse_context("1:1:limited").unwrap();
        assert!(verdict(Ok(desktop), false).is_none() && verdict(Ok(desktop), true).is_none());
        let bound = parse_context("1:1:limited:2000").unwrap();
        assert_eq!(verdict(Ok(bound), false).unwrap().kind, "core_job_bound");
    }

    #[test]
    fn jobs_a_core_may_not_live_in_follow_the_shared_vectors() {
        for v in vectors()["jobs"].as_array().unwrap() {
            let flags = v["job_flags"].as_u64().map(|f| f as u32);
            assert_eq!(!flags.is_some_and(job_keeps_core), v["client_starts"].as_bool().unwrap(), "{v}");
            assert_eq!(!flags.is_some_and(job_ends_core), v["core_serves"].as_bool().unwrap(), "{v}");
        }
        use windows_sys::Win32::System::JobObjects::*;
        assert_eq!(
            (KILL_ON_CLOSE, BREAKAWAY_OK, SILENT_BREAKAWAY_OK),
            (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK)
        );
    }

    #[test]
    fn a_test_build_reads_its_start_context_from_its_environment() {
        let desktop = StartContext {
            interactive: true,
            session: 1,
            elevation: TokenElevationTypeLimited,
            integrity: MEDIUM,
            app_container: false,
            job: None,
        };
        assert_eq!(parse_context("1:1:limited"), Some(desktop));
        let ssh = StartContext {
            interactive: false,
            session: 0,
            elevation: TokenElevationTypeDefault,
            job: Some(0x2800),
            ..desktop
        };
        assert_eq!(parse_context("0:0:default:2800"), Some(ssh));
        let sandboxed = StartContext { integrity: 0x1000, app_container: true, ..desktop };
        assert_eq!(parse_context("1:1:limited:-:appcontainer"), Some(sandboxed));
        for bad in [
            "",
            "1:1",
            "2:1:limited",
            "1:x:limited",
            "1:1:high",
            "1:1:limited:zz",
            "1:1:limited:0:0",
            "1:1:limited:-:-",
        ] {
            assert_eq!(parse_context(bad), None, "{bad}");
        }
    }

    /// The vectors a host service checks its own derivation against.
    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("windows_vectors.json")).unwrap()
    }

    #[test]
    fn pipe_names_follow_the_shared_vectors() {
        for v in vectors()["pipes"].as_array().unwrap() {
            let (sid, suffix) = (v["sid"].as_str().unwrap(), v["suffix"].as_str().unwrap());
            assert_eq!(pipe_name("nearshell", sid, suffix), Path::new(v["pipe"].as_str().unwrap()), "{v}");
        }
    }

    #[test]
    fn a_root_is_private_to_the_user_system_and_administrators() {
        assert_eq!((SYSTEM, ADMINISTRATORS), ("S-1-5-18", "S-1-5-32-544"));
        let roots = vectors()["roots"].as_array().unwrap().clone();
        assert!(roots.len() >= 9);
        for v in roots {
            let allowed: Vec<String> = serde_json::from_value(v["allowed"].clone()).unwrap();
            let got = acl_ok(v["user"].as_str().unwrap(), v["owner"].as_str().unwrap(), &allowed);
            assert_eq!(got, v["ok"].as_bool().unwrap(), "{v}");
        }
    }

    #[test]
    fn short_folder_names_expand_and_compare_without_case() {
        let temp = std::env::temp_dir().display().to_string();
        let long = long_path(&temp);
        assert!(!long.contains('~') || !std::path::Path::new(&temp).exists(), "{long}");
        assert_eq!(long_path(r"C:\no\such\D~1"), r"C:\no\such\D~1", "unexpandable: as is");
        assert!(
            is_absolute_folder(r"C:\Users\me") && is_absolute_folder(r"\\srv\share") && !is_absolute_folder("rel\\x")
        );
        assert!(!is_absolute_folder("/home/me"));
        assert!(same_folder(r"C:\Users\Me", r"c:\users\me"));
    }

    #[test]
    fn a_made_root_passes_and_an_open_one_is_refused() {
        let base = std::env::temp_dir().join(format!("ns-acl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("nearshell").join("com.example");
        nearshell_private_root(&root).unwrap();
        nearshell_private_root(&root).unwrap();
        let open = base.join("open");
        std::fs::create_dir_all(&open).unwrap();
        let status =
            std::process::Command::new("icacls").arg(&open).args(["/grant", "*S-1-5-11:(OI)(CI)R"]).output().unwrap();
        assert!(status.status.success(), "{status:?}");
        assert_eq!(nearshell_private_root(&open).unwrap_err().kind, "state_dir_insecure");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_group_swaps_in_whole_or_not_at_all_and_moved_aside_files_go_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = std::env::temp_dir().join(format!("ns-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (staged, bin) = (base.join("staged"), base.join("bin"));
        let write = |dir: &Path, text: &str| {
            for f in LANDED {
                std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
                std::fs::write(dir.join(f), format!("{text} {f}")).unwrap();
            }
        };
        let read = |dir: &Path| LANDED.map(|f| std::fs::read_to_string(dir.join(f)).unwrap_or_default());
        let pairs = || LANDED.iter().map(|f| (staged.join(f), bin.join(f))).collect::<Vec<_>>();
        write(&bin, "old");
        write(&staged, "new");
        // The last file can't be moved (held without delete sharing): nothing changes.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(bin.join(LANDED[2])).unwrap();
        assert!(swap_group(&pairs(), "1-aaaaaaaa").is_err());
        drop(held);
        assert_eq!(read(&bin), LANDED.map(|f| format!("old {f}")));
        assert_eq!(read(&staged), LANDED.map(|f| format!("new {f}")));
        // Free: all three move in, the old ones aside; a sweep takes those.
        swap_group(&pairs(), "1-bbbbbbbb").unwrap();
        assert_eq!(read(&bin), LANDED.map(|f| format!("new {f}")));
        let aside = PathBuf::from(format!("{}{ASIDE}1-bbbbbbbb", bin.join(LANDED[0]).display()));
        assert!(aside.is_file());
        sweep_aside(&bin);
        assert!(!aside.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// An old file that can't be put back is kept under a name no sweep takes.
    #[test]
    fn an_old_file_that_cannot_go_back_is_kept_from_sweeps() {
        let base =
            std::env::temp_dir().join(format!("ns-keep-{}-{}", std::process::id(), &super::super::random_hex()[..8]));
        let (bin, staged) = (base.join("bin"), base.join("staged"));
        for (dir, what) in [(&bin, "old"), (&staged, "new")] {
            for f in LANDED {
                std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
                std::fs::write(dir.join(f), format!("{what} {f}")).unwrap();
            }
        }
        let pairs: Vec<_> = LANDED.iter().map(|f| (staged.join(f), bin.join(f))).collect();
        // The second file's new copy won't move in, nor its old one back.
        let second = bin.join(LANDED[1]);
        let mv = |from: &Path, to: &Path| {
            if to == second { Err(io::Error::other("held")) } else { std::fs::rename(from, to) }
        };
        let e = swap_group_with(&pairs, "1-cccccccc", &mv).unwrap_err().to_string();
        assert!(e.contains("1 old file(s) could not be put back"), "{e}");
        let kept = PathBuf::from(format!("{}{KEEP}1-cccccccc", second.display()));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), format!("old {}", LANDED[1]));
        // The first one went back; the sweep leaves what was kept.
        assert_eq!(std::fs::read_to_string(bin.join(LANDED[0])).unwrap(), format!("old {}", LANDED[0]));
        sweep_aside(&bin);
        assert!(kept.is_file(), "a sweep took the only old copy");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// When even the kept name can't be given, the old copy is not swept while
    /// nothing stands where it was.
    #[test]
    fn an_old_file_with_nothing_in_its_place_is_not_swept() {
        let base =
            std::env::temp_dir().join(format!("ns-keep2-{}-{}", std::process::id(), &super::super::random_hex()[..8]));
        let (bin, staged) = (base.join("bin"), base.join("staged"));
        for (dir, what) in [(&bin, "old"), (&staged, "new")] {
            for f in LANDED {
                std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
                std::fs::write(dir.join(f), format!("{what} {f}")).unwrap();
            }
        }
        let pairs: Vec<_> = LANDED.iter().map(|f| (staged.join(f), bin.join(f))).collect();
        let second = bin.join(LANDED[1]);
        // A folder under the kept name: that rename fails too.
        std::fs::create_dir_all(format!("{}{KEEP}1-dddddddd", second.display())).unwrap();
        let mv = |from: &Path, to: &Path| {
            if to == second { Err(io::Error::other("held")) } else { std::fs::rename(from, to) }
        };
        swap_group_with(&pairs, "1-dddddddd", &mv).unwrap_err();
        let aside = PathBuf::from(format!("{}{ASIDE}1-dddddddd", second.display()));
        assert!(!second.exists() && aside.is_file());
        sweep_aside(&bin);
        assert_eq!(
            std::fs::read_to_string(&aside).unwrap(),
            format!("old {}", LANDED[1]),
            "a sweep took the only old copy"
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_core_needs_the_conpty_it_was_built_with_beside_it() {
        let dir = std::env::temp_dir().join(format!("ns-conpty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(r"conpty\x64")).unwrap();
        let exe = dir.join("nhc.exe");
        let missing = check_conpty(&exe).unwrap_err().to_string();
        assert!(missing.starts_with("conpty_missing:"), "{missing}");
        for (file, _) in crate::remote_build::CONPTY {
            std::fs::write(dir.join(file), "not ConPTY").unwrap();
        }
        assert!(check_conpty(&exe).unwrap_err().to_string().starts_with("conpty_missing:"));
        // CI puts the pinned ConPTY beside this test program.
        let here = std::env::current_exe().unwrap();
        if check_conpty(&here).is_ok() {
            for (file, _) in crate::remote_build::CONPTY {
                std::fs::copy(here.parent().unwrap().join(file), dir.join(file)).unwrap();
            }
            check_conpty(&exe).unwrap();
        } else {
            eprintln!("no pinned ConPTY beside this test program: the passing case is CI's");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_gone_process_and_a_live_one() {
        assert!(!process_gone(std::process::id()));
        let mut child = std::process::Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        // Reused or not, a pid whose process ended reads as gone or as another live one.
        let _ = process_gone(pid);
        assert!(process_gone(u32::MAX - 3));
    }
}
