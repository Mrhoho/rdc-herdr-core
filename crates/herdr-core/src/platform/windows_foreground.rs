//! A pseudo console has no foreground process group. What stands in for one:
//! the newest live program a known shell root started itself. A directly
//! launched program keeps its place when it starts tools or helper processes.

use std::mem::{size_of, zeroed};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{FILETIME, HANDLE, STILL_ACTIVE};
use windows_sys::Win32::System::JobObjects::{JobObjectBasicProcessIdList, QueryInformationJobObject};
use windows_sys::Win32::System::Threading::*;

/// A process in the terminal's job.
struct Proc {
    pid: u32,
    parent: u32,
    started: u64,
    name: String,
}

/// The pid in front of terminal `root`, whose job holds everything it
/// started; and whether nothing but `root` and console hosts runs there: no
/// program it started, nor any they started, is left (not when in doubt: a
/// process that could not be read, or more than the list holds). One read of
/// the job answers both.
pub(super) fn in_front(job: HANDLE, root: u32) -> (u32, bool) {
    // The live processes, a few per terminal: read one by one (a whole-system
    // snapshot would cost more, twice a second per terminal). More than fit:
    // the first ones are enough to find the one in front.
    let (ids, complete) = unsafe { job_ids(job) };
    let read: Vec<(u32, Option<Proc>)> = ids.into_iter().map(|pid| (pid, unsafe { about(pid) })).collect();
    let alone = complete && only_root(root, read.iter().map(|(pid, p)| (*pid, p.as_ref().map(|p| p.name.as_str()))));
    let procs: Vec<Proc> = read.into_iter().filter_map(|(_, p)| p).collect();
    (newest_child(root, &procs).unwrap_or(root), alone)
}

/// Processes (pid, name; None when it could not be read): `root` is among
/// them, and every other is a console host.
fn only_root<'a>(root: u32, procs: impl Iterator<Item = (u32, Option<&'a str>)> + Clone) -> bool {
    procs.clone().any(|(pid, _)| pid == root)
        && procs.into_iter().all(|(pid, name)| pid == root || name.is_some_and(host))
}

/// Started by Windows for console programs; never what a person is using.
fn host(name: &str) -> bool {
    ["conhost.exe", "OpenConsole.exe"].iter().any(|h| name.eq_ignore_ascii_case(h))
}

/// A process's creation time (100 ns since 1601) while it runs: its pid with
/// this names one process.
pub fn process_started(pid: u32) -> Option<u64> {
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return None;
        }
        let _process = OwnedHandle::from_raw_handle(raw);
        let [mut started, mut exited, mut kernel, mut user]: [FILETIME; 4] = zeroed();
        let mut code = 0u32;
        if GetProcessTimes(raw, &mut started, &mut exited, &mut kernel, &mut user) == 0
            || GetExitCodeProcess(raw, &mut code) == 0
            || code != STILL_ACTIVE as u32
        {
            return None;
        }
        Some((started.dwHighDateTime as u64) << 32 | started.dwLowDateTime as u64)
    }
}

/// A known shell root's newest child, console hosts aside.
fn newest_child(root: u32, procs: &[Proc]) -> Option<u32> {
    let shell = |name: &str| {
        let name = name.to_ascii_lowercase();
        matches!(
            name.strip_suffix(".exe").unwrap_or(&name),
            "zsh"
                | "bash"
                | "fish"
                | "sh"
                | "dash"
                | "nu"
                | "pwsh"
                | "powershell"
                | "cmd"
                | "elvish"
                | "xonsh"
                | "tcsh"
                | "csh"
                | "ksh"
                | "ion"
        )
    };
    if !procs.iter().any(|p| p.pid == root && shell(&p.name)) {
        return None;
    }
    procs
        .iter()
        .filter(|p| p.parent == root && p.pid != root && !host(&p.name))
        .max_by_key(|p| p.started)
        .map(|p| p.pid)
}

/// The ids of the job's live processes, as many as fit, and whether that
/// is all of them.
unsafe fn job_ids(job: HANDLE) -> (Vec<u32>, bool) {
    #[repr(C)]
    struct Ids {
        assigned: u32,
        listed: u32,
        ids: [usize; 64],
    }
    unsafe {
        let mut list: Ids = zeroed();
        // More than fit fails, with the list filled as far as it goes.
        let complete = QueryInformationJobObject(
            job,
            JobObjectBasicProcessIdList,
            (&raw mut list).cast(),
            size_of::<Ids>() as u32,
            null_mut(),
        ) != 0;
        let n = (list.listed as usize).min(list.ids.len());
        (list.ids[..n].iter().map(|&pid| pid as u32).collect(), complete)
    }
}

unsafe fn about(pid: u32) -> Option<Proc> {
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return None;
        }
        let _process = OwnedHandle::from_raw_handle(raw);
        let h = raw as HANDLE;
        let mut basic: PROCESS_BASIC_INFORMATION = zeroed();
        let size = size_of::<PROCESS_BASIC_INFORMATION>() as u32;
        if NtQueryInformationProcess(h, ProcessBasicInformation, (&raw mut basic).cast(), size, null_mut()) != 0 {
            return None;
        }
        let [mut started, mut exited, mut kernel, mut user]: [FILETIME; 4] = zeroed();
        if GetProcessTimes(h, &mut started, &mut exited, &mut kernel, &mut user) == 0 {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, path.as_mut_ptr(), &mut len) == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&path[..len as usize]);
        Some(Proc {
            pid,
            parent: basic.InheritedFromUniqueProcessId as u32,
            started: (started.dwHighDateTime as u64) << 32 | started.dwLowDateTime as u64,
            name: path.rsplit('\\').next().unwrap_or_default().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_program_the_shell_started_is_in_front() {
        let p = |pid, parent, started, name: &str| Proc { pid, parent, started, name: name.into() };
        let shell = p(10, 1, 1, "powershell.exe");
        assert_eq!(newest_child(10, &[p(10, 1, 1, "powershell.exe")]), None, "only the shell: it is in front");
        let procs = [
            shell,
            p(11, 10, 2, "node.exe"),
            p(12, 10, 3, "claude.exe"),
            p(13, 10, 4, "conhost.exe"),
            p(14, 12, 5, "node.exe"), // the agent's own helper
        ];
        assert_eq!(newest_child(10, &procs), Some(12));
    }

    #[test]
    fn only_console_hosts_may_be_left_with_the_shell() {
        let name = |pid: u32| match pid {
            10 => Some("pwsh.exe"),
            11 => Some("conhost.exe"),
            12 => Some("OpenConsole.exe"),
            13 => Some("node.exe"),
            _ => None,
        };
        let only = |ids: &[u32]| only_root(10, ids.iter().map(|&pid| (pid, name(pid))));
        assert!(only(&[10]));
        assert!(only(&[11, 10, 12]));
        assert!(!only(&[10, 13]), "a program outlived its parent");
        assert!(!only(&[10, 14]), "one that could not be read");
        assert!(!only(&[11]), "not the job asked about");
        assert!(!only(&[]));
    }

    #[test]
    fn a_direct_program_keeps_its_place_when_it_starts_a_helper() {
        let p = |pid, parent, name: &str| Proc { pid, parent, started: pid as u64, name: name.into() };
        assert_eq!(newest_child(10, &[p(10, 1, "node.exe"), p(11, 10, "ping.exe")]), None);
        for shell in ["cmd.exe", "PwSh.EXE", "powershell.exe", "nu.exe", "bash", "sh.exe"] {
            assert_eq!(newest_child(10, &[p(10, 1, shell), p(11, 10, "node.exe")]), Some(11), "{shell}");
        }
    }
}
