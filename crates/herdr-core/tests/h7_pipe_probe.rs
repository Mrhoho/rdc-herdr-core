//! Experiment, not a test suite: who owns a core's named pipe and which
//! integrity label it carries, for an elevated creator and for one running
//! with a restricted, medium-integrity token (UAC's filtered token stand-in),
//! whether a medium client can open an HI pipe, and what a client can learn
//! about a pipe another account created first (owner, server process token).
//! Recorded, not asserted. `cargo test --test h7_pipe_probe -- --ignored
//! --nocapture --test-threads 1`. A second local account is used when
//! `H7_OTHER_USER` and `H7_OTHER_PW` are set. Results: JSON in `H7_OUT`.
#![cfg(windows)]
#![allow(clippy::collapsible_if, clippy::type_complexity)]

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::*;

const BIN: &str = env!("CARGO_BIN_EXE_herdr-core");

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { String::from_utf16_lossy(std::slice::from_raw_parts(p, (0..).take_while(|&i| *p.add(i) != 0).count())) }
}

fn sid_text(sid: PSID) -> String {
    if sid.is_null() {
        return "<none>".into();
    }
    let mut s = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
        return format!("<err {}>", unsafe { GetLastError() });
    }
    let t = from_wide(s);
    unsafe { LocalFree(s.cast()) };
    t
}

fn out_dir() -> PathBuf {
    let dir = std::env::var_os("H7_OUT").map_or_else(|| std::env::temp_dir().join("h7-out"), PathBuf::from);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> Option<Vec<usize>> {
    let mut n = 0u32;
    unsafe { GetTokenInformation(token, class, null_mut(), 0, &mut n) };
    if n == 0 {
        return None;
    }
    let mut buf = vec![0usize; (n as usize).div_ceil(size_of::<usize>())];
    (unsafe { GetTokenInformation(token, class, buf.as_mut_ptr().cast(), n, &mut n) } != 0).then_some(buf)
}

fn token_user(token: HANDLE) -> String {
    token_info(token, TokenUser)
        .map_or("<err>".into(), |b| sid_text(unsafe { (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid }))
}

/// User, default owner, elevation, integrity: what decides a new object's SD.
fn token_facts(token: HANDLE) -> Value {
    let owner = token_info(token, TokenOwner)
        .map_or("<err>".into(), |b| sid_text(unsafe { (*b.as_ptr().cast::<TOKEN_OWNER>()).Owner }));
    let elevated =
        token_info(token, TokenElevation).map(|b| unsafe { (*b.as_ptr().cast::<TOKEN_ELEVATION>()).TokenIsElevated });
    let etype = token_info(token, TokenElevationType).map(|b| unsafe { *b.as_ptr().cast::<i32>() });
    let il = token_info(token, TokenIntegrityLevel)
        .map_or("<err>".into(), |b| sid_text(unsafe { (*b.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid }));
    let linked = token_info(token, TokenLinkedToken).is_some();
    json!({"user": token_user(token), "default_owner": owner, "is_elevated": elevated,
        "elevation_type": etype, "integrity": il, "has_linked_token": linked})
}

fn process_token() -> HANDLE {
    let mut t = null_mut();
    assert_ne!(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut t) }, 0);
    t
}

/// SDDL for a pipe as a creator with this token would make it. `owner`: "" (the
/// default, as upstream), "user", or an SDDL alias/SID string.
fn pipe_sddl(token: HANDLE, owner: &str) -> String {
    let user = token_user(token);
    let elevated = token_info(token, TokenElevation)
        .is_some_and(|b| unsafe { (*b.as_ptr().cast::<TOKEN_ELEVATION>()).TokenIsElevated } != 0);
    let level = if elevated { "HI" } else { "ME" };
    let o = match owner {
        "" => String::new(),
        "user" => format!("O:{user}"),
        other => format!("O:{other}"),
    };
    format!("{o}D:P(A;;GA;;;SY)(A;;GA;;;{user})S:(ML;;NRNW;;;{level})")
}

fn make_pipe(name: &str, sddl: &str, first: bool) -> Result<HANDLE, u32> {
    let mut sd = null_mut();
    let s = wide(sddl);
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(s.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) }
        == 0
    {
        return Err(unsafe { GetLastError() });
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let n = wide(name);
    let flags = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let h = unsafe {
        CreateNamedPipeW(
            n.as_ptr(),
            flags,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            &sa,
        )
    };
    unsafe { LocalFree(sd) };
    if h == INVALID_HANDLE_VALUE { Err(unsafe { GetLastError() }) } else { Ok(h) }
}

/// Owner, label and DACL of an open handle, or of a name.
fn describe_sd(sd: PSECURITY_DESCRIPTOR, owner: PSID) -> Value {
    let mut text = null_mut();
    let all = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let sddl = if unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, all, &mut text, null_mut())
    } != 0
    {
        let t = from_wide(text);
        unsafe { LocalFree(text.cast()) };
        t
    } else {
        format!("<err {}>", unsafe { GetLastError() })
    };
    json!({"owner": sid_text(owner), "sddl": sddl})
}

fn handle_sd(h: HANDLE) -> Value {
    let (mut owner, mut sd) = (null_mut(), null_mut());
    let all = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let e = unsafe { GetSecurityInfo(h, SE_FILE_OBJECT, all, &mut owner, null_mut(), null_mut(), null_mut(), &mut sd) };
    if e != 0 {
        // Without label rights (no ACCESS_SYSTEM_SECURITY is needed for labels, but try owner alone).
        let e2 = unsafe {
            GetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut sd,
            )
        };
        if e2 != 0 {
            return json!({"error": e, "owner_error": e2});
        }
    }
    let v = describe_sd(sd, owner);
    unsafe { LocalFree(sd) };
    v
}

fn name_sd(name: &str) -> Value {
    let (mut owner, mut sd) = (null_mut(), null_mut());
    let n = wide(name);
    let all = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    let e = unsafe {
        GetNamedSecurityInfoW(n.as_ptr(), SE_FILE_OBJECT, all, &mut owner, null_mut(), null_mut(), null_mut(), &mut sd)
    };
    if e != 0 {
        return json!({"error": e});
    }
    let v = describe_sd(sd, owner);
    unsafe { LocalFree(sd) };
    v
}

/// The token this thread acts with: its impersonation token, else the process's.
fn effective_token() -> HANDLE {
    let mut t = null_mut();
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut t) } != 0 {
        return t;
    }
    process_token()
}

/// The check the plan adds (2.1): the pipe's owner is this user.
fn owner_is_me(h: HANDLE) -> Value {
    let (mut owner, mut sd) = (null_mut(), null_mut());
    let e = unsafe {
        GetSecurityInfo(
            h,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        )
    };
    if e != 0 {
        return json!({"error": e});
    }
    let me = effective_token();
    let same =
        token_info(me, TokenUser).map(|b| unsafe { EqualSid(owner, (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid) } != 0);
    unsafe { LocalFree(sd) };
    json!(same)
}

/// Runs `f` on this thread impersonating `token` (an impersonation copy of it).
fn impersonating<T>(token: HANDLE, f: impl FnOnce() -> T) -> Result<T, String> {
    let mut imp = null_mut();
    if unsafe { DuplicateTokenEx(token, TOKEN_ALL_ACCESS, null(), SecurityImpersonation, TokenImpersonation, &mut imp) }
        == 0
    {
        return Err(format!("DuplicateTokenEx {}", unsafe { GetLastError() }));
    }
    if unsafe { SetThreadToken(null(), imp) } == 0 {
        return Err(format!("SetThreadToken {}", unsafe { GetLastError() }));
    }
    let v = f();
    unsafe {
        RevertToSelf();
        CloseHandle(imp);
    }
    Ok(v)
}

fn imp_value(r: Result<Value, String>) -> Value {
    r.unwrap_or_else(|e| json!({"error": e}))
}

/// Opens `name` as a core client would, then reads what it can about the server.
fn client_probe(name: &str) -> Value {
    let n = wide(name);
    let h = unsafe {
        CreateFileW(
            n.as_ptr(),
            FILE_GENERIC_READ | FILE_GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return json!({"open": false, "error": unsafe { GetLastError() }});
    }
    let sd = handle_sd(h);
    let mine = owner_is_me(h);
    let mut pid = 0u32;
    let server = if unsafe { GetNamedPipeServerProcessId(h, &mut pid) } != 0 {
        let p = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if p.is_null() {
            json!({"pid_known": true, "open_process_error": unsafe { GetLastError() }})
        } else {
            let mut t = null_mut();
            let v = if unsafe { OpenProcessToken(p, TOKEN_QUERY, &mut t) } != 0 {
                let u = token_user(t);
                unsafe { CloseHandle(t) };
                json!({"pid_known": true, "token_user": u})
            } else {
                json!({"pid_known": true, "open_token_error": unsafe { GetLastError() }})
            };
            unsafe { CloseHandle(p) };
            v
        }
    } else {
        json!({"pid_known": false, "error": unsafe { GetLastError() }})
    };
    unsafe { CloseHandle(h) };
    json!({"open": true, "seen_by_client": sd, "owner_is_me": mine, "server_process": server, "client_token": token_facts(effective_token())})
}

/// This process's token, restricted the way UAC filters an administrator:
/// Administrators deny-only, privileges stripped, medium integrity.
fn restricted_token() -> Result<HANDLE, String> {
    let me = process_token();
    let mut admins = [0u8; 68];
    let mut n = admins.len() as u32;
    if unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), admins.as_mut_ptr().cast(), &mut n) } == 0 {
        return Err(format!("CreateWellKnownSid {}", unsafe { GetLastError() }));
    }
    let disable = SID_AND_ATTRIBUTES { Sid: admins.as_mut_ptr().cast(), Attributes: 0 };
    let mut r = null_mut();
    if unsafe {
        CreateRestrictedToken(me, LUA_TOKEN | DISABLE_MAX_PRIVILEGE, 1, &disable, 0, null(), 0, null(), &mut r)
    } == 0
    {
        return Err(format!("CreateRestrictedToken {}", unsafe { GetLastError() }));
    }
    let mut medium = null_mut();
    let m = wide("S-1-16-8192");
    if unsafe { ConvertStringSidToSidW(m.as_ptr(), &mut medium) } == 0 {
        return Err(format!("ConvertStringSidToSidW {}", unsafe { GetLastError() }));
    }
    let label =
        TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: medium, Attributes: 0x20 /* SE_GROUP_INTEGRITY */ } };
    let len = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + unsafe { GetLengthSid(medium) };
    if unsafe { SetTokenInformation(r, TokenIntegrityLevel, (&raw const label).cast(), len) } == 0 {
        return Err(format!("SetTokenInformation {}", unsafe { GetLastError() }));
    }
    unsafe { LocalFree(medium) };
    Ok(r)
}

/// Runs `cmdline` with `token` (a restricted copy of ours needs no privilege),
/// waits up to `wait`, returns the exit code.
fn run_as(token: HANDLE, cmdline: &str, wait: Duration) -> Result<u32, String> {
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let mut cl = wide(cmdline);
    if unsafe {
        CreateProcessAsUserW(
            token,
            null(),
            cl.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &si,
            &mut pi,
        )
    } == 0
    {
        return Err(format!("CreateProcessAsUserW {}", unsafe { GetLastError() }));
    }
    finish(pi, wait)
}

fn finish(pi: PROCESS_INFORMATION, wait: Duration) -> Result<u32, String> {
    let r = unsafe { WaitForSingleObject(pi.hProcess, wait.as_millis() as u32) };
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(pi.hProcess, &mut code) };
    unsafe {
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    if r == WAIT_TIMEOUT { Err("still running".into()) } else { Ok(code) }
}

/// Starts `cmdline` as another local account with an explicit environment.
fn start_as_other(
    user: &str,
    pw: &str,
    cmdline: &str,
    env: &[(String, String)],
) -> Result<PROCESS_INFORMATION, String> {
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in env {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    block.push(0);
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let (u, d, p) = (wide(user), wide("."), wide(pw));
    let mut cl = wide(cmdline);
    let cwd = wide(r"C:\Users\Public");
    if unsafe {
        CreateProcessWithLogonW(
            u.as_ptr(),
            d.as_ptr(),
            p.as_ptr(),
            LOGON_WITH_PROFILE,
            null(),
            cl.as_mut_ptr(),
            CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
            block.as_ptr().cast(),
            cwd.as_ptr(),
            &si,
            &mut pi,
        )
    } == 0
    {
        return Err(format!("CreateProcessWithLogonW {}", unsafe { GetLastError() }));
    }
    Ok(pi)
}

fn self_exe() -> String {
    std::env::current_exe().unwrap().display().to_string()
}

fn child_cmdline(exe: &str) -> String {
    format!("\"{exe}\" h7_pipe_child --exact --ignored --nocapture --test-threads 1")
}

fn read_json(path: &Path, wait: Duration) -> Value {
    let end = Instant::now() + wait;
    loop {
        if let Ok(t) = std::fs::read_to_string(path) {
            if let Ok(v) = serde_json::from_str(&t) {
                return v;
            }
        }
        if Instant::now() > end {
            return json!({"error": "no result"});
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Roles for child processes (H7_ROLE): facts | client | creator | squatter.
#[test]
#[ignore]
fn h7_pipe_child() {
    let Ok(role) = std::env::var("H7_ROLE") else { return };
    let result = PathBuf::from(std::env::var("H7_RESULT").unwrap());
    let pipe = std::env::var("H7_PIPE").unwrap_or_default();
    let me = process_token();
    let mut v = json!({"role": role, "token": token_facts(me)});
    match role.as_str() {
        "client" => v["client"] = client_probe(&pipe),
        "creator" | "squatter" => {
            let mode = std::env::var("H7_OWNER").unwrap_or_default();
            let sddl = if role == "squatter" {
                std::env::var("H7_SQUAT_SDDL").unwrap_or_else(|_| "D:(A;;GA;;;WD)".to_string())
            } else {
                pipe_sddl(me, &mode)
            };
            v["sddl_asked"] = json!(sddl);
            match make_pipe(&pipe, &sddl, true) {
                Ok(h) => {
                    v["created"] = json!(true);
                    v["sd_from_creator"] = handle_sd(h);
                    std::fs::write(&result, v.to_string()).unwrap();
                    // Keep serving: one fresh instance after each client.
                    let stop = PathBuf::from(std::env::var("H7_STOP").unwrap());
                    let end = Instant::now() + Duration::from_secs(90);
                    let mut handles = vec![h];
                    while !stop.exists() && Instant::now() < end {
                        if let Ok(h2) = make_pipe(&pipe, &sddl, false) {
                            handles.push(h2);
                        }
                        std::thread::sleep(Duration::from_millis(200));
                        if handles.len() > 64 {
                            break;
                        }
                    }
                    return;
                }
                Err(e) => {
                    v["created"] = json!(false);
                    v["error"] = json!(e);
                }
            }
        }
        _ => {}
    }
    std::fs::write(&result, v.to_string()).unwrap();
}

fn pipe_name(session: &str) -> String {
    let user: String = std::env::var("USERNAME").unwrap().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    format!(r"\\.\pipe\herdr-core-{user}-{session}.sock")
}

fn hc(session: &str, root: &Path) -> std::process::Command {
    let mut c = std::process::Command::new(BIN);
    c.current_dir(root)
        .env("HC_SESSION", session)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env_remove("SSH_CONNECTION")
        .env_remove("SSH_CLIENT")
        .env_remove("SSH_TTY")
        .env_remove("HC_SOCKET")
        .env_remove("HC_TERMINAL_ID");
    c
}

fn set_env(k: &str, v: &str) {
    // SAFETY: the probe runs with --test-threads 1; nothing else reads the environment meanwhile.
    unsafe { std::env::set_var(k, v) };
}

#[test]
#[ignore]
fn h7_pipe_security() {
    let base = std::env::temp_dir().join(format!("h7pipe-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let me = process_token();
    let lua = std::process::Command::new("reg")
        .args(["query", r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System", "/v", "EnableLUA"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let mut report = json!({"self": token_facts(me), "enable_lua": lua});
    let restricted_made = restricted_token();
    let restricted: Option<HANDLE> = restricted_made.as_ref().ok().copied();
    let exe = self_exe();
    let child = |token: HANDLE, role: &str, pipe: &str, owner: &str, tag: &str| -> Value {
        let result = base.join(format!("{tag}.json"));
        let stop = base.join(format!("{tag}.stop"));
        let _ = std::fs::remove_file(&result);
        set_env("H7_ROLE", role);
        set_env("H7_RESULT", &result.display().to_string());
        set_env("H7_PIPE", pipe);
        set_env("H7_OWNER", owner);
        set_env("H7_STOP", &stop.display().to_string());
        let wait = if role == "creator" { Duration::from_millis(0) } else { Duration::from_secs(30) };
        match run_as(token, &child_cmdline(&exe), wait) {
            Ok(_) | Err(_) if role == "creator" => read_json(&result, Duration::from_secs(20)),
            Ok(code) => {
                let mut v = read_json(&result, Duration::from_secs(5));
                v["exit"] = json!(code);
                v
            }
            Err(e) => json!({"error": e}),
        }
    };
    match &restricted_made {
        Ok(r) => {
            report["restricted"] = token_facts(*r);
            report["restricted_child_sees"] = child(*r, "facts", "", "", "facts");
            report["restricted_impersonated_sees"] = imp_value(impersonating(*r, || token_facts(effective_token())));
        }
        Err(e) => report["restricted"] = json!({"error": e}),
    }

    // A. The real core, elevated as this runner is: its pipe's owner and label.
    let root_a = base.join("a");
    std::fs::create_dir_all(&root_a).unwrap();
    let start_a = hc("h7a", &root_a).args(["server", "start"]).output().unwrap();
    report["core_elevated"] = json!({"start_exit": start_a.status.code(), "by_name": name_sd(&pipe_name("h7a"))});

    // B. The real core started under the restricted token.
    if let Some(r) = restricted {
        let root_b = base.join("b");
        std::fs::create_dir_all(&root_b).unwrap();
        set_env("HC_SESSION", "h7b");
        set_env("XDG_STATE_HOME", &root_b.join("state").display().to_string());
        set_env("XDG_CONFIG_HOME", &root_b.join("config").display().to_string());
        let code = run_as(r, &format!("\"{BIN}\" server start"), Duration::from_secs(60));
        report["core_restricted"] = json!({"start_exit": format!("{code:?}"), "by_name": name_sd(&pipe_name("h7b"))});
        // Medium client → HI pipe (A) and → ME pipe (B).
        report["medium_process_client_to_elevated_core"] = child(r, "client", &pipe_name("h7a"), "", "c-a");
        report["medium_impersonated_client_to_elevated_core"] =
            imp_value(impersonating(r, || client_probe(&pipe_name("h7a"))));
        let _ = hc("h7b", &root_b).args(["server", "stop"]).output();
    }
    report["elevated_client_to_elevated_core"] = client_probe(&pipe_name("h7a"));
    let _ = hc("h7a", &root_a).args(["server", "stop"]).output();

    // C. Probe pipes: default owner, explicit O:<user>, forged O:BA; elevated creator.
    let mut c = serde_json::Map::new();
    for (tag, owner) in [("default", ""), ("user", "user"), ("forged_BA", "BA")] {
        let name = format!(r"\\.\pipe\h7-probe-{}-{tag}", std::process::id());
        let sddl = pipe_sddl(me, owner);
        let v = match make_pipe(&name, &sddl, true) {
            Ok(h) => {
                let seen = client_probe(&name);
                unsafe { CloseHandle(h) };
                json!({"sddl": sddl, "client": seen})
            }
            Err(e) => json!({"sddl": sddl, "create_error": e}),
        };
        c.insert(format!("elevated_creator_{tag}"), v);
    }
    // Same, created by a restricted child; read by this (elevated) process.
    if let Some(r) = restricted {
        for (tag, owner) in [("default", ""), ("user", "user")] {
            let name = format!(r"\\.\pipe\h7-probe-{}-r-{tag}", std::process::id());
            let made = impersonating(r, || {
                let me = effective_token();
                let sddl = pipe_sddl(me, owner);
                // Two listening instances: one for each client below.
                let first = make_pipe(&name, &sddl, true);
                let second = make_pipe(&name, &sddl, false).ok();
                (sddl, first.map(|h| (h, second)), token_facts(me))
            });
            let v = match made {
                Ok((sddl, Ok((h, second)), facts)) => {
                    let seen = client_probe(&name);
                    let medium = imp_value(impersonating(r, || client_probe(&name)));
                    unsafe { CloseHandle(h) };
                    if let Some(h2) = second {
                        unsafe { CloseHandle(h2) };
                    }
                    json!({"creator_token": facts, "sddl": sddl, "elevated_client": seen, "medium_client": medium})
                }
                Ok((sddl, Err(e), facts)) => json!({"creator_token": facts, "sddl": sddl, "create_error": e}),
                Err(e) => json!({"error": e}),
            };
            c.insert(format!("restricted_impersonated_creator_{tag}"), v);
        }
    }
    report["probe_pipes"] = Value::Object(c);

    // D. Another account takes our core's pipe name first.
    if let (Ok(user), Ok(pw)) = (std::env::var("H7_OTHER_USER"), std::env::var("H7_OTHER_PW")) {
        let public = PathBuf::from(r"C:\Users\Public\h7probe");
        std::fs::create_dir_all(&public).unwrap();
        let copy = public.join("probe.exe");
        std::fs::copy(&exe, &copy).unwrap();
        let result = public.join("squat.json");
        let stop = public.join("squat.stop");
        let _ = std::fs::remove_file(&result);
        let _ = std::fs::remove_file(&stop);
        let pipe = pipe_name("h7d");
        let mut env: Vec<(String, String)> = ["SystemRoot", "SystemDrive", "PATH", "PATHEXT", "COMSPEC"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
        env.extend([
            ("TEMP".into(), public.display().to_string()),
            ("TMP".into(), public.display().to_string()),
            ("H7_ROLE".into(), "squatter".into()),
            ("H7_RESULT".into(), result.display().to_string()),
            ("H7_PIPE".into(), pipe.clone()),
            ("H7_STOP".into(), stop.display().to_string()),
        ]);
        let mut d = json!({});
        match start_as_other(&user, &pw, &child_cmdline(&copy.display().to_string()), &env) {
            Ok(pi) => {
                d["squatter"] = read_json(&result, Duration::from_secs(30));
                d["elevated_client"] = client_probe(&pipe);
                if let Some(r) = restricted {
                    d["medium_impersonated_client"] = imp_value(impersonating(r, || client_probe(&pipe)));
                }
                // The real core for that session now: start, and a status call.
                let root_d = base.join("d");
                std::fs::create_dir_all(&root_d).unwrap();
                let run = |args: &[&str]| -> Value {
                    let mut ch = hc("h7d", &root_d)
                        .args(args)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                        .unwrap();
                    let end = Instant::now() + Duration::from_secs(20);
                    while ch.try_wait().unwrap().is_none() && Instant::now() < end {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    let timed_out = ch.try_wait().unwrap().is_none();
                    if timed_out {
                        let _ = ch.kill();
                    }
                    let o = ch.wait_with_output().unwrap();
                    json!({"timed_out": timed_out, "exit": o.status.code(),
                        "stdout": String::from_utf8_lossy(&o.stdout).chars().take(400).collect::<String>(),
                        "stderr": String::from_utf8_lossy(&o.stderr).chars().take(400).collect::<String>()})
                };
                d["hc_server_start"] = run(&["server", "start"]);
                d["hc_status"] = run(&["server", "status"]);
                std::fs::write(&stop, "").unwrap();
                d["squatter_exit"] = json!(format!("{:?}", finish(pi, Duration::from_secs(10))));
                let _ = hc("h7d", &root_d).args(["server", "stop"]).output();
            }
            Err(e) => d["error"] = json!(e),
        }
        report["other_account_squat"] = d;

        // D2. The other account names *our* SID as the pipe's owner.
        let ours = token_facts(process_token())["user"].as_str().unwrap().to_string();
        let forged = format!("O:{ours}D:(A;;GA;;;WD)");
        let result2 = public.join("squat2.json");
        let stop2 = public.join("squat2.stop");
        let _ = std::fs::remove_file(&result2);
        let _ = std::fs::remove_file(&stop2);
        let pipe2 = pipe_name("h7f");
        let mut env2 = env.clone();
        env2.retain(|(k, _)| !["H7_RESULT", "H7_PIPE", "H7_STOP"].contains(&k.as_str()));
        env2.extend([
            ("H7_RESULT".into(), result2.display().to_string()),
            ("H7_PIPE".into(), pipe2.clone()),
            ("H7_STOP".into(), stop2.display().to_string()),
            ("H7_SQUAT_SDDL".into(), forged),
        ]);
        let mut f = json!({});
        match start_as_other(&user, &pw, &child_cmdline(&copy.display().to_string()), &env2) {
            Ok(pi) => {
                f["squatter"] = read_json(&result2, Duration::from_secs(30));
                if f["squatter"]["created"] == json!(true) {
                    f["elevated_client"] = client_probe(&pipe2);
                    if let Some(r) = restricted {
                        f["medium_impersonated_client"] = imp_value(impersonating(r, || client_probe(&pipe2)));
                    }
                }
                std::fs::write(&stop2, "").unwrap();
                f["squatter_exit"] = json!(format!("{:?}", finish(pi, Duration::from_secs(10))));
            }
            Err(e) => f["error"] = json!(e),
        }
        report["other_account_forges_our_sid"] = f;

        // E. The real core started by a standard (never elevated) account:
        // its pipe's owner and label, seen from here; a same-user medium
        // client of ours is refused by its DACL.
        let core = public.join("herdr-core.exe");
        std::fs::copy(BIN, &core).unwrap();
        let home = public.join("e");
        std::fs::create_dir_all(&home).unwrap();
        let mut env_e: Vec<(String, String)> = ["SystemRoot", "SystemDrive", "PATH", "PATHEXT", "COMSPEC"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
        env_e.extend([
            ("USERNAME".into(), user.clone()),
            ("TEMP".into(), home.display().to_string()),
            ("TMP".into(), home.display().to_string()),
            ("HC_SESSION".into(), "h7e".into()),
            ("XDG_STATE_HOME".into(), home.join("state").display().to_string()),
            ("XDG_CONFIG_HOME".into(), home.join("config").display().to_string()),
        ]);
        let other_pipe = {
            let u: String = user.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            format!(r"\\.\pipe\herdr-core-{u}-h7e.sock")
        };
        let mut e = json!({"pipe_name_user": user});
        let cl = format!("\"{}\" server start", core.display());
        e["start"] = match start_as_other(&user, &pw, &cl, &env_e) {
            Ok(pi) => json!(format!("{:?}", finish(pi, Duration::from_secs(60)))),
            Err(err) => json!(err),
        };
        e["by_name_from_elevated"] = name_sd(&other_pipe);
        // Read by its own (standard) user: owner, label, owner check.
        let own = public.join("e-client.json");
        let _ = std::fs::remove_file(&own);
        let mut env_c = env_e.clone();
        env_c.extend([
            ("H7_ROLE".into(), "client".into()),
            ("H7_RESULT".into(), own.display().to_string()),
            ("H7_PIPE".into(), other_pipe.clone()),
        ]);
        e["own_user_client"] = match start_as_other(&user, &pw, &child_cmdline(&copy.display().to_string()), &env_c) {
            Ok(pi) => {
                let code = finish(pi, Duration::from_secs(60));
                let mut v = read_json(&own, Duration::from_secs(5));
                v["exit"] = json!(format!("{code:?}"));
                v
            }
            Err(err) => json!(err),
        };
        e["elevated_client"] = client_probe(&other_pipe);
        if let Some(r) = restricted {
            e["medium_impersonated_client_same_user_as_us"] = imp_value(impersonating(r, || client_probe(&other_pipe)));
        }
        let cl = format!("\"{}\" server stop", core.display());
        e["stop"] = match start_as_other(&user, &pw, &cl, &env_e) {
            Ok(pi) => json!(format!("{:?}", finish(pi, Duration::from_secs(60)))),
            Err(err) => json!(err),
        };
        report["standard_user_core"] = e;
    } else {
        report["other_account_squat"] = json!("skipped: H7_OTHER_USER/H7_OTHER_PW unset");
    }
    let path = out_dir().join("pipe-security-windows.json");
    std::fs::write(&path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    println!("== pipe security -> {}\n{}", path.display(), serde_json::to_string_pretty(&report).unwrap());
}
