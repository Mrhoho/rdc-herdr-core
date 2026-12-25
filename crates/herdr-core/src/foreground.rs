//! What runs in a terminal right now: its foreground process and that
//! process's folder. Raw facts, read about twice a second; clients name and
//! draw programs themselves. A Nearshell build also names the coding agent
//! running in the foreground group (`crate::agents`).

#[cfg(feature = "nearshell")]
use crate::holder_proto::Foreground as Front;
use crate::runtime::Core;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod unanswered;

#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct Foreground {
    /// The foreground process group's leader.
    pub pid: i32,
    /// Its name as the OS has it (`node`, `vim`, `sh`).
    pub name: String,
    pub argv: Vec<String>,
    /// Its working directory now (resolved by the OS).
    pub cwd: String,
    /// Nearshell: the coding agent running in this foreground group, by its
    /// catalog key (`claude`, `codex`), found among the group's processes.
    #[cfg(feature = "nearshell")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Nearshell: that agent's process, `<pid>@<start time>`: the same from
    /// any connection and across core restarts, new for a new process.
    #[cfg(feature = "nearshell")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

impl Foreground {
    pub(crate) fn new(pid: i32, name: String, argv: Vec<String>, cwd: String) -> Foreground {
        Foreground {
            pid,
            name,
            argv,
            cwd,
            #[cfg(feature = "nearshell")]
            agent: None,
            #[cfg(feature = "nearshell")]
            instance: None,
        }
    }
}

/// Where `pid` works, as the system names it.
#[cfg(target_os = "linux")]
pub fn folder(pid: i32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// Where `pid` works, as the system names it.
#[cfg(target_os = "macos")]
pub fn folder(pid: i32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut vnode: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    if unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&raw mut vnode).cast(), size) } != size {
        return None;
    }
    let path = unsafe { std::ffi::CStr::from_ptr(vnode.pvi_cdir.vip_path.as_ptr().cast()) };
    Some(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
}

/// Where `pid` works, as the system names it.
#[cfg(windows)]
pub fn folder(pid: i32) -> Option<std::path::PathBuf> {
    about(pid).map(|f| f.cwd.into())
}

/// The facts about `pid`, if it is still there to read.
#[cfg(target_os = "linux")]
pub fn about(pid: i32) -> Option<Foreground> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?.trim_end().to_string();
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv =
        cmdline.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    let cwd = folder(pid)?.display().to_string();
    Some(Foreground::new(pid, name, argv, cwd))
}

/// A pseudo console has no foreground group: this is the program the
/// platform put in front, with the folder and command line Windows keeps in
/// its memory. None for a 32-bit process, whose own copy of them lives elsewhere.
#[cfg(windows)]
pub fn about(pid: i32) -> Option<Foreground> {
    Open::new(pid)?.read()
}

/// A process open to be read, and what it said last (its image path, command
/// line and folder as Windows keeps them, and what they came to).
#[cfg(windows)]
struct Open {
    pid: i32,
    process: std::os::windows::io::OwnedHandle,
    /// Where its environment block is.
    peb: usize,
    last: Option<([Vec<u16>; 3], Foreground)>,
}

#[cfg(windows)]
impl Open {
    fn new(pid: i32) -> Option<Open> {
        use std::mem::size_of;
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Threading::*;

        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid as u32) };
        if raw.is_null() {
            return None;
        }
        let process = unsafe { OwnedHandle::from_raw_handle(raw) };
        let h = process.as_raw_handle() as HANDLE;
        let mut wow64 = 0;
        if unsafe { IsWow64Process(h, &mut wow64) } == 0 || wow64 != 0 {
            return None;
        }
        let mut basic: PROCESS_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = size_of::<PROCESS_BASIC_INFORMATION>() as u32;
        let status =
            unsafe { NtQueryInformationProcess(h, ProcessBasicInformation, (&raw mut basic).cast(), size, &mut 0) };
        if status != 0 || basic.PebBaseAddress.is_null() {
            return None;
        }
        Some(Open { pid, process, peb: basic.PebBaseAddress as usize, last: None })
    }

    /// What it says now: read each time, worked out again only when it changed.
    fn read(&mut self) -> Option<Foreground> {
        use std::ffi::c_void;
        use std::mem::{MaybeUninit, offset_of, size_of};
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{HANDLE, UNICODE_STRING};
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::{PEB, RTL_USER_PROCESS_PARAMETERS};

        let h = self.process.as_raw_handle() as HANDLE;
        let read = |at: usize, into: *mut c_void, len: usize| {
            let mut n = 0;
            unsafe { ReadProcessMemory(h, at as *const c_void, into, len, &mut n) != 0 && n == len }
        };
        fn value<T>(read: impl Fn(usize, *mut c_void, usize) -> bool, at: usize) -> Option<T> {
            let mut v = MaybeUninit::<T>::uninit();
            read(at, v.as_mut_ptr().cast(), size_of::<T>()).then(|| unsafe { v.assume_init() })
        }
        let text = |s: UNICODE_STRING| -> Option<Vec<u16>> {
            let mut buf = vec![0u16; s.Length as usize / 2];
            read(s.Buffer as usize, buf.as_mut_ptr().cast(), buf.len() * 2).then_some(buf)
        };
        let at: usize = value(read, self.peb + offset_of!(PEB, ProcessParameters))?;
        let params: RTL_USER_PROCESS_PARAMETERS = value(read, at)?;
        // CurrentDirectory.DosPath: right after the standard handles, in what the SDK calls Reserved2.
        const DIR: usize = 0x38;
        const { assert!(DIR + size_of::<UNICODE_STRING>() <= size_of::<RTL_USER_PROCESS_PARAMETERS>()) };
        let dir: UNICODE_STRING = unsafe { (&raw const params).byte_add(DIR).cast::<UNICODE_STRING>().read() };
        let said = [text(params.ImagePathName)?, text(params.CommandLine)?, text(dir)?];
        if let Some((last, about)) = &self.last
            && *last == said
        {
            return Some(about.clone());
        }

        let [image, line, dir] = &said;
        let mut cwd = String::from_utf16(dir).ok()?;
        if cwd.len() > 3 && cwd.ends_with('\\') {
            cwd.pop(); // Windows keeps C:\dir\; only a drive's root has one
        }
        // Nearshell: never an 8.3 short name (`RUNNER~1`) where a client shows or compares it.
        #[cfg(feature = "nearshell")]
        let cwd = crate::platform::long_path(&cwd);
        let image = String::from_utf16(image).ok()?;
        let name = image.rsplit('\\').next().unwrap_or(&image).to_string();
        let argv = crate::platform::split_command_line(line.clone())
            .ok()?
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let about = Foreground::new(self.pid, name, argv, cwd);
        self.last = Some((said, about.clone()));
        Some(about)
    }
}

/// Reads the programs in front, sample after sample.
#[cfg(not(windows))]
#[derive(Default)]
struct Fronts {}

#[cfg(not(windows))]
impl Fronts {
    fn about(&mut self, pid: i32) -> Option<Foreground> {
        about(pid)
    }

    fn sampled(&mut self) {}
}

/// Reads the programs in front, sample after sample: one still in front stays
/// open (Windows gives its pid to no other meanwhile), so an idle terminal
/// costs a few reads of its memory.
#[cfg(windows)]
#[derive(Default)]
struct Fronts {
    open: std::collections::HashMap<i32, Open>,
    asked: Vec<i32>,
}

#[cfg(windows)]
impl Fronts {
    fn about(&mut self, pid: i32) -> Option<Foreground> {
        use std::collections::hash_map::Entry;
        self.asked.push(pid);
        let open = match self.open.entry(pid) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(Open::new(pid)?),
        };
        let now = open.read();
        if now.is_none() {
            self.open.remove(&pid); // ended, or not readable yet
        }
        now
    }

    /// After a sample: those no longer in front are closed.
    fn sampled(&mut self) {
        let asked = std::mem::take(&mut self.asked);
        self.open.retain(|pid, _| asked.contains(pid));
    }
}

#[cfg(target_os = "macos")]
pub fn about(pid: i32) -> Option<Foreground> {
    let mut name = [0u8; 256];
    let n = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    let name = String::from_utf8_lossy(&name[..n.max(0) as usize]).into_owned();
    let cwd = folder(pid)?;
    let (argv, _) = procargs(pid)?;
    Some(Foreground::new(pid, name, argv, cwd.to_string_lossy().into_owned()))
}

/// KERN_PROCARGS2: argc, the executable path, the arguments, then the
/// environment, each NUL-terminated. Returns (arguments, environment).
#[cfg(target_os = "macos")]
pub fn procargs(pid: i32) -> Option<(Vec<String>, Vec<u8>)> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let call = |buf: *mut libc::c_void, size: &mut libc::size_t, mib: &mut [i32; 3]| unsafe {
        libc::sysctl(mib.as_mut_ptr(), 3, buf, size, std::ptr::null_mut(), 0)
    };
    if call(std::ptr::null_mut(), &mut size, &mut mib) != 0 || size < 4 {
        return None;
    }
    let mut buf = vec![0u8; size];
    if call(buf.as_mut_ptr().cast(), &mut size, &mut mib) != 0 {
        return None;
    }
    buf.truncate(size);
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    let mut rest = &buf[4..];
    let one = |r: &[u8]| -> Option<usize> { r.iter().position(|b| *b == 0) };
    rest = &rest[one(rest)? + 1..]; // the executable path
    while rest.first() == Some(&0) {
        rest = &rest[1..]; // its padding
    }
    let mut argv = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = one(rest)?;
        argv.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    Some((argv, rest.to_vec()))
}

/// The leading `words` arguments from KERN_PROCARGS2, for naming an agent:
/// nothing when the area is over 256 KiB; the environment is never read.
#[cfg(all(target_os = "macos", feature = "nearshell"))]
pub fn procargs_head(pid: i32, words: usize) -> Vec<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let call = |buf: *mut libc::c_void, size: &mut libc::size_t, mib: &mut [i32; 3]| unsafe {
        libc::sysctl(mib.as_mut_ptr(), 3, buf, size, std::ptr::null_mut(), 0)
    };
    if call(std::ptr::null_mut(), &mut size, &mut mib) != 0 || !(5..=256 << 10).contains(&size) {
        return Vec::new();
    }
    let mut buf = vec![0u8; size];
    if call(buf.as_mut_ptr().cast(), &mut size, &mut mib) != 0 {
        return Vec::new();
    }
    buf.truncate(size);
    leading_words(&buf, words)
}

/// argc, the executable path and its padding, then NUL-terminated words:
/// at most `words` of them, each whole (a malformed rest is not read).
#[cfg(all(target_os = "macos", feature = "nearshell"))]
fn leading_words(buf: &[u8], words: usize) -> Vec<String> {
    let Some(argc) = buf.get(..4).and_then(|b| b.try_into().ok()).map(i32::from_ne_bytes) else {
        return Vec::new();
    };
    let mut rest = &buf[4..];
    let Some(end) = rest.iter().position(|b| *b == 0) else { return Vec::new() };
    rest = &rest[end..]; // the executable path
    while rest.first() == Some(&0) {
        rest = &rest[1..]; // its padding
    }
    let mut out = Vec::new();
    while out.len() < words.min(argc.max(0) as usize) {
        let Some(end) = rest.iter().position(|b| *b == 0) else { break };
        out.push(String::from_utf8_lossy(&rest[..end]).into_owned());
        rest = &rest[end + 1..];
    }
    out
}

/// Whether `root` is an interactive shell waiting at its prompt for the
/// person, not one running a command or script it was given.
pub(crate) fn shell_root(root: &Foreground) -> bool {
    if cfg!(windows) { windows_shell_root(&root.name, &root.argv) } else { unix_shell_root(root) }
}

fn unix_shell_root(root: &Foreground) -> bool {
    let program =
        if root.name.is_empty() { root.argv.first().map(String::as_str).unwrap_or_default() } else { &root.name };
    posix_shell_root(program.rsplit('/').next().unwrap_or(program), &root.argv)
}

/// A Unix shell by its name (`bash`, not a path) and arguments.
fn posix_shell_root(name: &str, argv: &[String]) -> bool {
    // Command and script wrappers can share their foreground group with a live agent.
    if argv.iter().skip(1).any(|arg| {
        (!arg.starts_with('-') && !arg.starts_with('+'))
            || matches!(arg.split('=').next(), Some("--command" | "--commands"))
            || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains('c'))
    }) {
        return false;
    }
    matches!(name, "sh" | "bash" | "zsh" | "fish" | "nu" | "dash" | "ksh" | "tcsh")
}

/// Windows: PowerShell (7 and 5.1) and cmd, as their documentation reads.
/// PowerShell with `-NoExit` stays at its prompt whatever it ran first (the
/// core's own default shell runs a `-Command` so); with `-Command`, `-File`,
/// `-EncodedCommand` (or a prefix of one) or a bare argument it runs that and
/// ends. cmd with `/c` (or `/r`) runs a command and ends; `/k` stays. Anything
/// not known is not a root: a wrong "root" could clear what a live program set.
/// Unix shells ported to Windows (Git Bash's) keep their Unix rules.
fn windows_shell_root(name: &str, argv: &[String]) -> bool {
    let program = if name.is_empty() { argv.first().map(String::as_str).unwrap_or_default() } else { name };
    let program = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    let args = argv.iter().skip(1).map(String::as_str);
    match program.strip_suffix(".exe").unwrap_or(&program) {
        "pwsh" | "powershell" => powershell_stays(args),
        "cmd" => cmd_stays(args),
        other => posix_shell_root(other, argv),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Param {
    Switch,
    NoExit,
    /// Takes the next argument as its value.
    Valued,
    /// Runs something, then PowerShell ends (unless `-NoExit`).
    Runs,
}

/// PowerShell's own parameters and their documented short forms.
const POWERSHELL: &[(&str, Param)] = &[
    ("nologo", Param::Switch),
    ("noprofile", Param::Switch),
    ("noninteractive", Param::Switch),
    ("interactive", Param::Switch),
    ("login", Param::Switch),
    ("mta", Param::Switch),
    ("sta", Param::Switch),
    ("noprofileloadtime", Param::Switch),
    ("noexit", Param::NoExit),
    ("executionpolicy", Param::Valued),
    ("workingdirectory", Param::Valued),
    ("windowstyle", Param::Valued),
    ("inputformat", Param::Valued),
    ("outputformat", Param::Valued),
    ("configurationname", Param::Valued),
    ("settingsfile", Param::Valued),
    ("custompipename", Param::Valued),
    ("command", Param::Runs),
    ("file", Param::Runs),
    ("encodedcommand", Param::Runs),
    ("commandwithargs", Param::Runs),
];

const POWERSHELL_SHORT: &[(&str, Param)] = &[
    ("c", Param::Runs),
    ("f", Param::Runs),
    ("e", Param::Runs),
    ("ec", Param::Runs),
    ("cwa", Param::Runs),
    ("l", Param::Switch),
    ("ex", Param::Valued),
    ("ep", Param::Valued),
    ("wd", Param::Valued),
    ("w", Param::Valued),
    ("if", Param::Valued),
    ("inp", Param::Valued),
    ("o", Param::Valued),
    ("of", Param::Valued),
];

/// A PowerShell parameter by its name, a short form, or a prefix only one
/// kind of parameter has (`-NoE` is `-NoExit`, `-No` could be several).
fn powershell_param(arg: &str) -> Option<Param> {
    let name = arg.strip_prefix(['-', '/'])?;
    let name = name.split(':').next().unwrap_or(name).to_ascii_lowercase();
    if name.is_empty() {
        return Some(Param::Runs); // `-`: commands from its input
    }
    if let Some((_, param)) = POWERSHELL_SHORT.iter().chain(POWERSHELL).find(|(n, _)| *n == name) {
        return Some(*param);
    }
    let mut kinds = POWERSHELL.iter().filter(|(n, _)| n.starts_with(&name)).map(|(_, p)| *p);
    let first = kinds.next()?;
    kinds.all(|p| p == first).then_some(first)
}

fn powershell_stays<'a>(mut args: impl Iterator<Item = &'a str>) -> bool {
    let (mut no_exit, mut runs) = (false, false);
    while let Some(arg) = args.next() {
        match powershell_param(arg) {
            Some(Param::NoExit) => no_exit = true,
            Some(Param::Switch) => {}
            Some(Param::Valued) => {
                if !arg.contains(':') {
                    args.next();
                }
            }
            // What follows is the command or the script's own arguments.
            Some(Param::Runs) => {
                runs = true;
                break;
            }
            // A bare argument runs as a file (7) or a command (5.1); unknown: not a root.
            None if !arg.starts_with(['-', '/']) => {
                runs = true;
                break;
            }
            None => return false,
        }
    }
    no_exit || !runs
}

fn cmd_stays<'a>(args: impl Iterator<Item = &'a str>) -> bool {
    for arg in args {
        let lower = arg.to_ascii_lowercase();
        if lower.starts_with("/c") || lower.starts_with("/r") {
            return false;
        }
        if lower.starts_with("/k") {
            return true;
        }
        if !lower.starts_with('/') {
            return false;
        }
    }
    true
}

/// Whether nothing but the terminal's own shell runs: there is no agent to
/// look for, and a status still kept is one a program that left did not
/// clear. Where the front cannot tell a shell from its jobs (Windows), only
/// when its holder found the shell alone (`alone`).
fn at_prompt(alone: bool, now: Option<&Foreground>, program: Option<u32>) -> bool {
    (crate::platform::foreground_tracks_jobs() || alone)
        && now.is_some_and(|n| Some(n.pid as u32) == program && shell_root(n))
}

/// What the watch keeps from one round to the next.
#[derive(Default)]
pub(crate) struct Watch {
    fronts: Fronts,
    #[cfg(feature = "nearshell")]
    agents: Option<crate::agents::Detector<crate::platform::AgentProcs>>,
    awaited: crate::input::Awaited,
    unanswered: unanswered::Unanswered,
    #[cfg(feature = "nearshell")]
    pub(crate) projects: crate::project::Watched,
    /// The lines it logged.
    #[cfg(test)]
    pub(crate) logged: Vec<String>,
}

impl Core {
    /// Keeps every live terminal's `foreground` current, with an event on each change.
    pub async fn watch_foreground(self: Arc<Self>) {
        let ms = crate::tuning::ms("HC_FOREGROUND_MS", 500);
        let mut watch = Watch::default();
        loop {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            self.sample_foregrounds(&mut watch).await;
        }
    }

    /// One round: asks every live terminal's holder what is in front and
    /// keeps what they say. A terminal whose holder has not answered keeps
    /// its last sample, until that is stale (`unanswered::STALE`); one with
    /// no holder to ask has nothing in front.
    pub(crate) async fn sample_foregrounds(&self, watch: &mut Watch) {
        use crate::input::Asked;
        let nothing = || crate::holder_proto::Foreground::front(-1);
        let live: Vec<u32> = self.lock().reg.terminals.values().filter(|t| t.is_live()).map(|t| t.id()).collect();
        let (mut samples, mut missing) = (Vec::with_capacity(live.len()), Vec::new());
        let mut programs = std::collections::HashMap::new();
        for (id, asked) in self.fronts(live.clone(), &mut watch.awaited).await {
            match asked {
                Asked::Said(front, program) => {
                    let pgid = front.pgid;
                    programs.insert(id, program);
                    samples.push((id, front, (pgid > 0).then(|| watch.fronts.about(pgid)).flatten()));
                }
                Asked::Silent => missing.push(id),
                Asked::Nobody => samples.push((id, nothing(), None)),
            }
        }
        let (stale, line) = watch.unanswered.round(&missing, tokio::time::Instant::now());
        if let Some(line) = line {
            eprintln!("{line}");
            #[cfg(test)]
            watch.logged.push(line);
        }
        samples.extend(stale.into_iter().map(|id| (id, nothing(), None)));
        watch.fronts.sampled();
        #[cfg(feature = "nearshell")]
        {
            watch.agents = self.name_agents(watch.agents.take(), &live, &mut samples).await;
        }
        for (id, front, now) in samples {
            self.sampled(id, now, front.alone, programs.get(&id).copied().flatten());
        }
        #[cfg(feature = "nearshell")]
        self.sample_projects(&mut watch.projects);
    }

    /// Names each sample's agent (`agent`, `instance`). A kept walk answers
    /// here; the walks it cannot answer read processes, up to 64 a terminal,
    /// so they run off this event loop, which also writes every client's
    /// output. `live`: the terminals still running, sampled this round or
    /// not. Gives the detector back (a new one if a walk panicked).
    #[cfg(feature = "nearshell")]
    pub(crate) async fn name_agents(
        &self,
        agents: Option<crate::agents::Detector<crate::platform::AgentProcs>>,
        live: &[u32],
        samples: &mut [(u32, Front, Option<Foreground>)],
    ) -> Option<crate::agents::Detector<crate::platform::AgentProcs>> {
        let mut agents = agents.unwrap_or_else(|| crate::agents::Detector::new(crate::platform::AgentProcs::default()));
        let programs: Vec<Option<u32>> = {
            let st = self.lock();
            samples.iter().for_each(|(id, f, _)| agents.members(*id, f.members, st.last_output.get(id).copied()));
            samples.iter().map(|(id, ..)| st.reg.terminals.get(id).and_then(|t| t.pid)).collect()
        };
        agents.round(live);
        let mut found = Vec::with_capacity(samples.len());
        let mut walks = Vec::new();
        for (i, ((id, front, now), program)) in samples.iter().zip(programs).enumerate() {
            let at_shell = at_prompt(front.alone, now.as_ref(), program);
            let group = if now.is_some() { front.pgid } else { -1 };
            match agents.ask(*id, group, at_shell) {
                Some(known) => found.push(known),
                None => {
                    found.push(None);
                    walks.push((i, *id, group));
                }
            }
        }
        let agents = if walks.is_empty() {
            Some(agents)
        } else {
            let walked = tokio::task::spawn_blocking(move || {
                let answers: Vec<_> = walks.iter().map(|(i, id, group)| (*i, agents.walk(*id, *group))).collect();
                (agents, answers)
            })
            .await;
            match walked {
                Ok((agents, answers)) => {
                    for (i, answer) in answers {
                        found[i] = answer;
                    }
                    Some(agents)
                }
                Err(_) => None,
            }
        };
        for ((_, _, now), found) in samples.iter_mut().zip(found) {
            if let (Some(f), Some(found)) = (now.as_mut(), found) {
                f.instance = Some(found.instance());
                f.agent = Some(found.key.into());
            }
        }
        agents
    }

    /// Terminal `id`'s foreground as sampled: kept, and evented when it
    /// changed. `alone`: its holder found nothing but the terminal's own
    /// program running. `program`: what the terminal ran when its holder was
    /// asked; a sample of another program than runs there now says nothing
    /// of this one (that one ended meanwhile, and its foreground with it).
    pub(crate) fn sampled(&self, id: u32, now: Option<Foreground>, alone: bool, program: Option<u32>) {
        let mut st = self.lock();
        let Some(t) = st.reg.terminals.get_mut(&id).filter(|t| t.is_live()) else {
            return;
        };
        if now.is_some() && t.pid != program {
            return;
        }
        let at_shell = at_prompt(alone, now.as_ref(), t.pid);
        let change = (at_shell && (t.status.is_some() || !t.records.is_empty())).then(|| {
            t.first_task_turn = None;
            crate::status::reset(t)
        });
        let foreground_changed = t.foreground != now;
        // What a list shows of it: its folder alone.
        #[cfg(feature = "nearshell")]
        if t.foreground.as_ref().map(|f| &f.cwd) != now.as_ref().map(|f| &f.cwd) {
            self.notify.listed();
        }
        if let Some(f) = &now {
            t.last_cwd = Some(f.cwd.clone());
        }
        t.foreground = now.clone();
        if change.is_some() || foreground_changed {
            self.save_soon();
        }
        if let Some(change) = change {
            self.status_changed(&mut st, id, change);
        }
        if foreground_changed {
            self.emit(&mut st, "foreground", id, serde_json::to_value(&now).unwrap_or_default());
        }
        self.kitty_sample(&mut st, id, now.as_ref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "macos", feature = "nearshell"))]
    #[test]
    fn leading_words_stop_at_the_limit_and_at_a_malformed_rest() {
        let mut buf = 3i32.to_ne_bytes().to_vec();
        buf.extend_from_slice(b"/bin/node\0\0\0node\0/x/bin/gemini\0-p\0HOME=/h\0");
        assert_eq!(leading_words(&buf, 8), ["node", "/x/bin/gemini", "-p"]);
        assert_eq!(leading_words(&buf, 2), ["node", "/x/bin/gemini"]);
        let cut = &buf[..buf.len() - 9]; // "-p" without its NUL
        assert_eq!(leading_words(cut, 8), ["node", "/x/bin/gemini"], "the words before a cut one");
        assert!(leading_words(&[1, 0], 8).is_empty());
        assert!(procargs_head(std::process::id() as i32, 8).first().is_some_and(|w| !w.is_empty()));
    }

    /// A program still in front is not opened again, and its folder is read
    /// each time; one no longer in front is closed.
    #[cfg(windows)]
    #[test]
    fn a_program_in_front_stays_open_until_another_is() {
        use std::os::windows::io::AsRawHandle;
        let mut fronts = Fronts::default();
        let mut child = std::process::Command::new("cmd")
            .args(["/d", "/q", "/k"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let first = fronts.about(pid).unwrap();
        assert_eq!(Some(&first), about(pid).as_ref());
        fronts.sampled();
        let handle = fronts.open[&pid].process.as_raw_handle();
        let root = std::env::var("SystemRoot").unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), format!("cd /d {root}\r\n").as_bytes()).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !fronts.about(pid).unwrap().cwd.eq_ignore_ascii_case(&root) {
            assert!(std::time::Instant::now() < end, "its folder: {:?}", fronts.about(pid));
            std::thread::sleep(Duration::from_millis(20));
        }
        fronts.sampled();
        assert_eq!(fronts.open[&pid].process.as_raw_handle(), handle, "not opened again");
        fronts.about(std::process::id() as i32).unwrap();
        fronts.sampled();
        assert!(!fronts.open.contains_key(&pid), "no longer in front");
        child.kill().unwrap();
        child.wait().unwrap();
        // It counts as ended a moment before its memory is gone.
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while let Some(still) = fronts.about(pid) {
            assert!(std::time::Instant::now() < end, "it ended: {still:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn windows_shells_are_roots_unless_given_something_to_run() {
        let root = |line: &[&str]| windows_shell_root(line[0], &line.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        let hook = "$global:__hc_prompt = $function:prompt; function global:prompt { 1 }";
        for line in [
            &["pwsh.exe"][..],
            &[r"C:\Program Files\PowerShell\7\pwsh.exe", "-NoLogo"],
            &["PwSh.EXE", "-NoLogo", "-ExecutionPolicy", "Bypass"],
            &["pwsh", "-nologo", "-ep", "Bypass", "-NoProfile", "-WorkingDirectory", r"C:\x"],
            &["pwsh", "-ExecutionPolicy:Bypass", "-Login"],
            &["pwsh.exe", "-NoExit", "-Command", hook],
            &["pwsh", "-noe", "-c", "Set-Location x"],
            &["powershell.exe", "-NoProfile", "-NoExit", "-File", "x.ps1"],
            &[r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"],
            &["cmd.exe"],
            &["CMD.EXE", "/Q", "/K", "echo hi"],
            &["cmd", "/d", "/k"],
            // Unix shells on Windows (Git Bash's) keep the Unix rules.
            &["bash.exe"],
            &[r"C:\Program Files\Git\usr\bin\bash.exe", "--login", "-i"],
            &["sh"],
        ] {
            assert!(root(line), "{line:?}");
        }
        for line in [
            &["pwsh", "-c", "Get-Date"][..],
            &["pwsh", "-Command", "x"],
            &["pwsh", "-command:x"],
            &["pwsh", "-NoLogo", "-File", "agent.ps1"],
            &["pwsh", "-f", "agent.ps1"],
            // After -File, the rest is the script's own arguments.
            &["pwsh", "-File", "x.ps1", "-NoExit"],
            &["pwsh", "-EncodedCommand", "ZQBjAGgAbwA="],
            &["pwsh", "-e", "ZQBjAGgAbwA="],
            &["pwsh", "-ec", "ZQBjAGgAbwA="],
            &["pwsh", "-comm", "x"],
            &["pwsh", "-enc", "x"],
            &["pwsh", "agent.ps1"],
            &["pwsh", "-"],
            &["powershell", "Get-Date"],
            &["powershell.exe", "-NoProfile", "-Command", "x"],
            // Not known, or not sure which parameter: not a root.
            &["pwsh", "-No"],
            &["pwsh", "-Unknown"],
            &["cmd", "/c", "echo hi"],
            &["cmd.exe", "/C", "x.bat"],
            &["cmd", "/q", "/c", "x"],
            &["cmd", "/r", "x"],
            &["cmd", "x.bat"],
            &["bash.exe", "-c", "claude"],
            &["node.exe"],
            &["claude.exe"],
        ] {
            assert!(!root(line), "{line:?}");
        }
    }

    #[test]
    fn a_shell_is_at_its_prompt_when_nothing_else_can_run() {
        let at = |alone, name: &str, arg: &str, program| {
            let now = Foreground::new(7, name.into(), vec![name.into(), arg.into()], "/".into());
            at_prompt(alone, Some(&now), Some(program))
        };
        let (shell, flag) = if cfg!(windows) { ("cmd.exe", "/d") } else { ("sh", "-i") };
        assert!(at(true, shell, flag, 7));
        // Windows: a program may run behind a shell in front, unless it is alone.
        assert_eq!(at(false, shell, flag, 7), !cfg!(windows));
        assert!(!at(true, shell, flag, 8), "not the terminal's own shell");
        assert!(!at(true, "node", "x.js", 7), "not a shell");
        assert!(!at(true, shell, if cfg!(windows) { "/c" } else { "-c" }, 7), "given something to run");
        assert!(!at_prompt(true, None, Some(7)));
    }

    #[test]
    fn command_flags_keep_shell_roots_from_clearing_live_status() {
        for shell in ["sh", "bash", "zsh", "fish", "nu", "dash", "ksh", "tcsh"] {
            let mut root = Foreground::new(1, shell.into(), vec![shell.into()], "/".into());
            assert!(shell_root(&root), "{shell}");
            for arg in ["-i", "-li", "--login", "--no-config"] {
                root.argv = vec![shell.into(), arg.into()];
                assert!(shell_root(&root), "{shell} {arg}");
            }
            for arg in ["-c", "-cecho", "-ic echo", "--command", "--command=echo", "--commands", "--commands=echo"] {
                root.argv = vec![shell.into(), arg.into()];
                assert!(!shell_root(&root), "{shell} {arg}");
            }
        }
    }
}
