//! A pseudo console has no foreground process group. What stands in for one:
//! the newest live program a known shell root started itself. A directly
//! launched program keeps its place when it starts tools or helper processes.

use crate::holder_proto::Foreground;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{DefaultHasher, Hash, Hasher};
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

/// The processes of a terminal's job as read before, by pid. Each keeps its
/// handle open: Windows gives a pid to no other process meanwhile, so a pid
/// still in the job is still that process.
#[derive(Default)]
pub(super) struct Seen(HashMap<u32, (OwnedHandle, Proc)>);

/// The pid in front of terminal `root`, whose job holds everything it
/// started; whether nothing but `root` and console hosts runs there: no
/// program it started, nor any they started, is left (not when in doubt: a
/// process that could not be read, or more than the list holds); and what
/// stands for the job's processes (`answer`). One read of the job answers all three;
/// only a process new in it is opened (this runs twice a second per terminal).
pub(super) fn in_front(job: HANDLE, root: u32, seen: &mut Seen) -> Foreground {
    // More than fit: the first ones are enough to find the one in front.
    let (ids, complete) = unsafe { job_ids(job) };
    seen.0.retain(|pid, _| ids.contains(pid));
    for &pid in &ids {
        if let Entry::Vacant(new) = seen.0.entry(pid)
            && let Some(read) = unsafe { about(pid) }
        {
            new.insert(read);
        }
    }
    answer(root, &ids, complete, |pid| seen.0.get(&pid).map(|(_, p)| p))
}

/// `in_front` from the job's process ids, whether they are all of them, and
/// what could be read of each. Its members are known only when all were read
/// and `root` is among them: a job without it does not hold the terminal.
fn answer<'a>(root: u32, ids: &[u32], complete: bool, read: impl Fn(u32) -> Option<&'a Proc>) -> Foreground {
    let alone = complete && only_root(root, ids.iter().map(|&pid| (pid, read(pid).map(|p| p.name.as_str()))));
    let procs: Vec<&Proc> = ids.iter().filter_map(|&pid| read(pid)).collect();
    let known = complete && procs.len() == ids.len() && ids.contains(&root);
    let pgid = newest_child(root, &procs).unwrap_or(root) as i32;
    Foreground { pgid, alone, members: known.then(|| members(&procs)) }
}

/// Stands for a set of processes, in any order: another once one joins or
/// leaves, also when a new one got the pid of one that ended.
fn members(procs: &[&Proc]) -> u64 {
    let mut all: Vec<(u32, u64)> = procs.iter().map(|p| (p.pid, p.started)).collect();
    all.sort_unstable();
    let mut hasher = DefaultHasher::new();
    all.hash(&mut hasher);
    hasher.finish()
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
fn newest_child(root: u32, procs: &[&Proc]) -> Option<u32> {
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

unsafe fn about(pid: u32) -> Option<(OwnedHandle, Proc)> {
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return None;
        }
        let process = OwnedHandle::from_raw_handle(raw);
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
        let read = Proc {
            pid,
            parent: basic.InheritedFromUniqueProcessId as u32,
            started: (started.dwHighDateTime as u64) << 32 | started.dwLowDateTime as u64,
            name: path.rsplit('\\').next().unwrap_or_default().to_string(),
        };
        Some((process, read))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_program_the_shell_started_is_in_front() {
        let p = |pid, parent, started, name: &str| Proc { pid, parent, started, name: name.into() };
        let shell = p(10, 1, 1, "powershell.exe");
        assert_eq!(newest_child(10, &[&p(10, 1, 1, "powershell.exe")]), None, "only the shell: it is in front");
        let procs = [
            shell,
            p(11, 10, 2, "node.exe"),
            p(12, 10, 3, "claude.exe"),
            p(13, 10, 4, "conhost.exe"),
            p(14, 12, 5, "node.exe"), // the agent's own helper
        ];
        assert_eq!(newest_child(10, &procs.iter().collect::<Vec<_>>()), Some(12));
    }

    #[test]
    fn members_change_when_a_process_joins_leaves_or_reuses_a_pid() {
        let p = |pid, started| Proc { pid, parent: 1, started, name: "cmd.exe".into() };
        let before = members(&[&p(10, 1), &p(11, 2)]);
        assert_eq!(members(&[&p(11, 2), &p(10, 1)]), before, "in any order");
        assert_ne!(members(&[&p(10, 1), &p(11, 2), &p(12, 3)]), before, "one joined");
        assert_ne!(members(&[&p(10, 1)]), before, "one left");
        assert_ne!(members(&[&p(10, 1), &p(11, 3)]), before, "another by the same pid");
    }

    #[test]
    fn members_are_known_only_when_all_of_the_terminals_job_was_read() {
        let p = |pid, name: &str| Proc { pid, parent: 1, started: pid as u64, name: name.into() };
        let procs = [p(10, "pwsh.exe"), p(11, "node.exe")];
        let answer = |root, ids: &[u32], complete| {
            super::answer(root, ids, complete, |pid| procs.iter().find(|p| p.pid == pid)).members
        };
        assert!(answer(10, &[10, 11], true).is_some());
        assert_eq!(answer(10, &[10, 11, 12], true), None, "one could not be read");
        assert_eq!(answer(10, &[10, 11], false), None, "more than the list holds");
        assert_eq!(answer(12, &[10, 11], true), None, "the terminal's program is not in it");
        assert_eq!(answer(10, &[], true), None);
    }

    #[test]
    fn a_real_jobs_members_stay_the_same_until_one_joins_or_leaves() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        let job = unsafe { OwnedHandle::from_raw_handle(CreateJobObjectW(std::ptr::null(), std::ptr::null()).cast()) };
        let handle = job.as_raw_handle() as HANDLE;
        let join = || {
            let ping = std::process::Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            assert_ne!(unsafe { AssignProcessToJobObject(handle, ping.as_raw_handle() as HANDLE) }, 0);
            ping
        };
        let mut root = join();
        let mut seen = Seen::default();
        let mut in_front = |root: u32| {
            let front = super::in_front(handle, root, &mut seen);
            (front, seen.0.len())
        };
        let (first, open) = in_front(root.id());
        assert_eq!(open, 1);
        assert_eq!((first.pgid, first.alone), (root.id() as i32, true));
        assert!(first.members.is_some());
        assert_eq!(in_front(root.id()), (first, 1));
        let mut other = join();
        let (two, open) = in_front(root.id());
        assert!(two.members.is_some() && two.members != first.members && open == 2);
        other.kill().unwrap();
        other.wait().unwrap();
        // An ended process may stay in the job's list a moment longer.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while in_front(root.id()) != (first, 1) {
            assert!(std::time::Instant::now() < end, "a process that left is closed: {:?}", in_front(root.id()));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        root.kill().unwrap();
        root.wait().unwrap();
    }

    #[test]
    fn a_program_that_cannot_join_its_job_ends_without_having_run() {
        use std::os::windows::io::{AsHandle, AsRawHandle};
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("ping").creation_flags(CREATE_SUSPENDED).spawn().unwrap();
        let process = child.as_handle().try_clone_to_owned().unwrap();
        // A process is no job.
        let refused = unsafe { crate::platform::windows::start_in(&process, &process, null_mut()) };
        let ended = unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, 5000) } == 0;
        let _ = child.kill();
        assert_eq!(child.wait().unwrap().code(), Some(1));
        assert!(refused.is_err() && ended, "{refused:?}");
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
        assert_eq!(newest_child(10, &[&p(10, 1, "node.exe"), &p(11, 10, "ping.exe")]), None);
        for shell in ["cmd.exe", "PwSh.EXE", "powershell.exe", "nu.exe", "bash", "sh.exe"] {
            assert_eq!(newest_child(10, &[&p(10, 1, shell), &p(11, 10, "node.exe")]), Some(11), "{shell}");
        }
    }
}
