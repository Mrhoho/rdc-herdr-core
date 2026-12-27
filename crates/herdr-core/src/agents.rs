//! Nearshell: which coding agent runs in a terminal. The catalog of agents
//! Nearshell knows by their process names, and a bounded walk of the
//! terminal's foreground process group to find one: from the group's leader
//! through its children in the same group and user, at most 64 processes,
//! the first whose name, executable or leading argv words name an agent.
//!
//! A walk is kept per terminal and done again only when the platform says
//! its answer may have gone stale (`Watch`), so an unchanged terminal costs
//! next to nothing each round. Clients read the result from the terminal's
//! `foreground` (`agent`, `instance`) and keep their own table for display.

use std::collections::HashMap;
use std::time::Instant;

/// Agent keys and the process names that launch them. A key never changes
/// once shipped; the Nearshell App's catalog has the same keys and names.
/// Only names that launch the agent's CLI itself are here: IDE launchers
/// (`cursor`, `kiro`, `qoder`) are not.
pub const CATALOG: &[(&str, &[&str])] = &[
    ("claude", &["claude", "claude-code"]),
    ("codex", &["codex"]),
    ("gemini", &["gemini"]),
    ("opencode", &["opencode", "opencode2", "open-code"]),
    ("cursor", &["cursor-agent"]),
    ("copilot", &["copilot", "github-copilot", "ghcs"]),
    ("amp", &["amp", "amp-local"]),
    ("grok", &["grok", "grok-build"]),
    ("antigravity", &["agy", "antigravity", "antigravity-cli"]),
    ("kimi", &["kimi", "kimi-code"]),
    ("kiro", &["kiro-cli"]),
    ("qoder", &["qodercli", "qoderclicn"]),
    ("qwen", &["qwen", "qwen-code"]),
    ("pi", &["pi"]),
    ("hermes", &["hermes", "hermes-agent"]),
    ("mastracode", &["mastracode", "mastra-code"]),
    ("devin", &["devin", "devin-cli"]),
    ("cline", &["cline"]),
    ("kilo", &["kilo", "kilo-code"]),
    ("droid", &["droid"]),
    ("crush", &["crush"]),
    ("command-code", &["command-code"]),
    ("omp", &["omp"]),
    ("maki", &["maki"]),
    ("muse", &["muse", "muse-code", "muse-cli"]),
];

/// Processes a walk visits at most.
const WALK_LIMIT: usize = 64;
/// Rounds a walk's answer is trusted when nothing but forks says otherwise
/// (a busy group, a build, must not be walked every round).
pub const SETTLE_ROUNDS: u64 = 4;

/// Basename, lowercased, without a runtime or script suffix. A path's
/// separators are this system's (Windows: `\\` and `/`, mixed or doubled).
fn normalized(value: &str) -> String {
    basename(value, cfg!(windows))
}

fn basename(value: &str, windows: bool) -> String {
    let last = if windows { value.rsplit(['\\', '/']).next() } else { value.rsplit('/').next() };
    let mut name = last.unwrap_or(value).trim().to_lowercase();
    if let Some(suffix) = [".exe", ".cmd", ".js", ".mjs", ".cjs"].iter().find(|s| name.ends_with(*s)) {
        name.truncate(name.len() - suffix.len());
    }
    name
}

/// The agent an executable name, path or argv[0] launches.
pub fn by_name(value: &str) -> Option<&'static str> {
    let name = normalized(value);
    if let Some((key, _)) = CATALOG.iter().find(|(_, names)| names.contains(&name.as_str())) {
        return Some(key);
    }
    // Muse's launcher execs `muse-bin-<version>`; a bare `muse-bin` is not it.
    let rest = name.strip_prefix("muse-bin-")?;
    rest.starts_with(|c: char| c.is_ascii_digit()).then_some("muse")
}

/// Other spellings a program may report as its OSC 7501 `app`: the App's
/// display names and report names, by key.
const REPORTED: &[(&str, &[&str])] = &[
    ("claude", &["claude code"]),
    ("gemini", &["gemini-cli", "gemini cli"]),
    ("cursor", &["cursor"]),
    ("copilot", &["github copilot"]),
    ("kimi", &["kimi code"]),
    ("kiro", &["kiro"]),
    ("qoder", &["qoder", "qodercn"]),
    ("qwen", &["qwen code"]),
    ("mastracode", &["mastra code"]),
    ("devin", &["devin cli"]),
    ("kilo", &["kilo code"]),
    ("command-code", &["command code"]),
];

/// The agent a program's own 7501 `app` names: a process name, a catalog
/// key, or one of its other spellings (`Claude Code`), as the App reads it.
pub fn by_report(app: &str) -> Option<&'static str> {
    let name = app.trim().to_lowercase();
    let process = CATALOG.iter().find(|(_, names)| names.contains(&name.as_str())).map(|(key, _)| *key);
    let reported = || {
        CATALOG
            .iter()
            .map(|(key, _)| *key)
            .find(|key| *key == name)
            .or_else(|| REPORTED.iter().find(|(_, names)| names.contains(&name.as_str())).map(|(key, _)| *key))
    };
    process.or_else(reported).or_else(|| by_name(&name))
}

/// `node …/bin/gemini`, `python3 …/bin/hermes`: a script runtime's first
/// operand names the agent. Flags are skipped; nothing after it is read.
pub fn by_argv(words: &[String]) -> Option<&'static str> {
    let first = words.first()?;
    if let Some(agent) = by_name(first) {
        return Some(agent);
    }
    let runtime = normalized(first);
    if !(matches!(runtime.as_str(), "node" | "bun" | "deno") || runtime.starts_with("python")) {
        return None;
    }
    let script = words.iter().skip(1).find(|w| !w.starts_with('-'))?;
    // Windows: npm's shims start the package's own script (`…\\node_modules\\
    // @anthropic-ai\\claude-code\\cli.js`); elsewhere they start its bin link.
    by_name(script).or_else(|| if cfg!(windows) { by_package(script) } else { None })
}

/// npm packages whose script names no agent (`cli.js`, `main.mjs`), by the agent they are.
const PACKAGES: &[(&str, &str)] = &[
    ("@anthropic-ai/claude-code", "claude"),
    ("@openai/codex", "codex"),
    ("@github/copilot", "copilot"),
    ("@moonshot-ai/kimi-code", "kimi"),
    ("@qwen-code/qwen-code", "qwen"),
    ("@earendil-works/pi-coding-agent", "pi"),
    ("@mariozechner/pi-coding-agent", "pi"),
    ("mastracode", "mastracode"),
    ("@charmland/crush", "crush"),
    ("command-code", "command-code"),
    ("@oh-my-pi/pi-coding-agent", "omp"),
];

/// The agent whose npm package holds `script`: the package after its last
/// `node_modules` folder, with Windows' separators (`\\` and `/`, mixed or doubled).
fn by_package(script: &str) -> Option<&'static str> {
    let parts: Vec<&str> = script.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
    let at = parts.iter().rposition(|p| p.eq_ignore_ascii_case("node_modules"))?;
    let name = match (parts.get(at + 1), parts.get(at + 2)) {
        (Some(scope), Some(name)) if scope.starts_with('@') => format!("{scope}/{name}"),
        (Some(name), _) => name.to_string(),
        _ => return None,
    };
    PACKAGES.iter().find(|(package, _)| package.eq_ignore_ascii_case(&name)).map(|(_, key)| *key)
}

/// An agent found in a terminal: its key and its process.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub key: &'static str,
    pub pid: i32,
    /// The process's start time as the OS keeps it (macOS µs since the
    /// epoch, Linux clock ticks since boot): unchanged by exec.
    pub start: u64,
}

impl Found {
    /// `<pid>@<start>`: this process, the same from any connection and
    /// across core restarts. An exec into another agent keeps it; the key
    /// tells them apart.
    pub fn instance(&self) -> String {
        format!("{}@{}", self.pid, self.start)
    }
}

/// A process as a walk needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pgid: i32,
    /// Run by the user this core runs as.
    pub mine: bool,
    pub start: u64,
}

/// What a walk reads about processes. `visiting` comes before a group
/// member's names are read and `children` after, so a platform can watch it
/// first: a change after that is an event, one before it is in what it reads.
pub trait Procs {
    fn stat(&mut self, pid: i32) -> Option<Proc>;
    /// Its name as the OS has it and its executable's path (either may be empty).
    fn names(&mut self, pid: i32) -> [String; 2];
    /// Its leading argv words (at most 8).
    fn argv(&mut self, pid: i32) -> Vec<String>;
    /// Appends its children's pids (at most 64).
    fn children(&mut self, pid: i32, out: &mut Vec<i32>);
    /// Terminal `id`'s walk visits `pid`, a member of its group.
    fn visiting(&mut self, _id: u32, _pid: i32) {}
    /// `pid` is the agent found: only its exec or exit matters from now on.
    fn found(&mut self, _id: u32, _pid: i32) {}
}

/// When a terminal's last walk may have gone stale.
pub trait Watch: Procs {
    /// Once a round, before any terminal: take what changed since the last.
    fn round(&mut self) {}
    /// What stands for the processes terminal `id`'s holder sees in it now
    /// (`holder_proto::Foreground::members`), and when it last printed, before
    /// each round. Windows' only.
    fn members(&mut self, _id: u32, _members: Option<u64>, _output: Option<Instant>) {}
    /// Whether terminal `id`'s last walk still holds, `since` rounds after it.
    fn holds(&mut self, id: u32, found: Option<&Found>, since: u64) -> bool;
    /// Terminal `id` was walked again.
    fn walked(&mut self, _id: u32, _group: i32, _found: Option<&Found>) {}
    /// Its walk is no longer kept.
    fn forget(&mut self, id: u32);
}

/// The walk: from the group's leader `group`, through children in the same
/// group and user, at most `WALK_LIMIT` processes; the first hit wins.
pub fn walk(procs: &mut impl Procs, id: u32, group: i32) -> Option<Found> {
    let mut pending = vec![group];
    let mut visited: Vec<i32> = Vec::with_capacity(8);
    while let Some(pid) = pending.pop() {
        if visited.len() >= WALK_LIMIT {
            break;
        }
        if visited.contains(&pid) {
            continue;
        }
        visited.push(pid);
        let Some(p) = procs.stat(pid) else { continue };
        if p.pgid != group || !p.mine {
            continue;
        }
        procs.visiting(id, pid);
        let key = procs.names(pid).iter().find_map(|n| by_name(n)).or_else(|| by_argv(&procs.argv(pid)));
        if let Some(key) = key {
            procs.found(id, pid);
            return Some(Found { key, pid, start: p.start });
        }
        procs.children(pid, &mut pending);
    }
    None
}

struct Walked {
    group: i32,
    found: Option<Found>,
    round: u64,
}

/// Each live terminal's agent, walked again only when its group changed or
/// the platform says the last walk may be stale. `ask` is cheap and answers
/// from a kept walk; a walk reads processes, so the caller runs the ones
/// `ask` could not answer off its event loop (`walk`).
pub struct Detector<W: Watch> {
    watch: W,
    walked: HashMap<u32, Walked>,
    /// A group first seen in front last round: walked if it still is.
    new: HashMap<u32, i32>,
    round: u64,
    /// Walks done so far.
    pub walks: u64,
}

impl<W: Watch> Detector<W> {
    pub fn new(watch: W) -> Self {
        Detector { watch, walked: HashMap::new(), new: HashMap::new(), round: 0, walks: 0 }
    }

    /// A new round over `live`, the terminals still running: the others' walks go.
    pub fn round(&mut self, live: &[u32]) {
        self.round += 1;
        let gone: Vec<u32> = self.walked.keys().filter(|id| !live.contains(id)).copied().collect();
        for id in gone {
            self.forget(id);
        }
        self.new.retain(|id, _| live.contains(id));
        self.watch.round();
    }

    /// What terminal `id`'s holder said of its processes and when it last
    /// printed, before the round that asks about it.
    pub fn members(&mut self, id: u32, members: Option<u64>, output: Option<Instant>) {
        self.watch.members(id, members, output);
    }

    /// The agent in terminal `id`, whose foreground group is `group` (≤ 0:
    /// none), when known without a walk; `None`: `walk` it. Nothing at a
    /// shell's prompt: its own shell is in front. A group new in front is
    /// walked the next round if it is still there, so a build's short jobs,
    /// each its own group, are not walked at all; an agent is named a round
    /// after it came to the front.
    pub fn ask(&mut self, id: u32, group: i32, at_shell: bool) -> Option<Option<Found>> {
        if group <= 0 || at_shell {
            self.forget(id);
            self.new.remove(&id);
            return Some(None);
        }
        if let Some(w) = self.walked.get(&id)
            && w.group == group
        {
            let since = self.round - w.round;
            return self.watch.holds(id, w.found.as_ref(), since).then(|| w.found.clone());
        }
        if self.new.insert(id, group) == Some(group) {
            return None;
        }
        self.forget(id);
        Some(None)
    }

    /// Walks terminal `id`'s group `group` again and keeps the answer.
    pub fn walk(&mut self, id: u32, group: i32) -> Option<Found> {
        self.new.remove(&id);
        self.watch.forget(id);
        self.walks += 1;
        let found = walk(&mut self.watch, id, group);
        self.watch.walked(id, group, found.as_ref());
        self.walked.insert(id, Walked { group, found: found.clone(), round: self.round });
        found
    }

    /// `ask`, else `walk`.
    pub fn detect(&mut self, id: u32, group: i32, at_shell: bool) -> Option<Found> {
        match self.ask(id, group, at_shell) {
            Some(known) => known,
            None => self.walk(id, group),
        }
    }

    /// The platform side, for tests.
    pub fn watch(&mut self) -> &mut W {
        &mut self.watch
    }

    fn forget(&mut self, id: u32) {
        if self.walked.remove(&id).is_some() {
            self.watch.forget(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_paths_and_runtime_scripts_name_agents() {
        assert_eq!(by_name("/usr/local/bin/claude"), Some("claude"));
        assert_eq!(by_name("Claude-Code"), Some("claude"));
        assert_eq!(by_name("codex.js"), Some("codex"));
        assert_eq!(by_name("qodercli"), Some("qoder"));
        assert_eq!(by_name("muse-bin-2"), Some("muse"));
        for not in ["muse-bin", "muse-bin-x", "zsh", "cursor", "kiro", "qoder", "node", ""] {
            assert_eq!(by_name(not), None, "{not}");
        }
        assert_eq!(by_argv(&words(&["claude", "--resume"])), Some("claude"));
        assert_eq!(by_argv(&words(&["node", "/opt/homebrew/bin/gemini", "-p", "x"])), Some("gemini"));
        assert_eq!(by_argv(&words(&["node", "--no-warnings", "/x/@openai/codex/bin/codex.js"])), Some("codex"));
        assert_eq!(by_argv(&words(&["/usr/bin/python3.12", "/x/bin/hermes"])), Some("hermes"));
        assert_eq!(by_argv(&words(&["bun", "/x/bin/opencode"])), Some("opencode"));
        assert_eq!(by_argv(&words(&["node", "/x/server.js", "claude"])), None);
        assert_eq!(by_argv(&words(&["vim", "claude"])), None);
        assert_eq!(by_argv(&words(&["node"])), None);
        assert_eq!(by_argv(&[]), None);
    }

    #[test]
    fn windows_paths_name_agents_by_their_last_part_and_their_package() {
        // Unix keeps `\\` in a name: only Windows splits on it.
        assert_eq!(basename(r"C:\Program Files\nodejs\node.exe", true), "node");
        assert_eq!(basename(r"C:\x\npm/node_modules/@openai/codex/bin\codex.js", true), "codex");
        assert_eq!(basename(r"C:\x\npm\\claude.cmd", true), "claude");
        assert_eq!(basename(r"a\claude", false), r"a\claude");
        assert_eq!(basename("/usr/local/bin/claude", false), "claude");
        // npm's shims on Windows: cmd's doubles a separator, PowerShell's mixes them.
        for script in [
            r"C:\Users\u\AppData\Roaming\npm\\node_modules\@anthropic-ai\claude-code\cli.js",
            r"C:\Users\u\AppData\Roaming\npm/node_modules/@anthropic-ai/claude-code/cli.js",
            r"C:/x/node_modules/@Anthropic-AI/Claude-Code/cli.mjs",
        ] {
            assert_eq!(by_package(script), Some("claude"), "{script}");
        }
        assert_eq!(by_package(r"C:\x\node_modules\@openai\codex\bin\launcher.js"), Some("codex"));
        for (script, agent) in [
            // What pi's own installer starts, through a launcher that names no agent.
            (
                r"C:\Users\u\.pi\agent\install\releases\1.12.0\node_modules\@earendil-works\pi-coding-agent\dist\bundle\cli.js",
                "pi",
            ),
            (r"C:\n\node_modules\@github\copilot\npm-loader.js", "copilot"),
            (r"C:\n\node_modules\@oh-my-pi\pi-coding-agent\dist\cli.js", "omp"),
            (r"C:\n/node_modules/mastracode/./dist/cli.js", "mastracode"),
        ] {
            assert_eq!(by_package(script), Some(agent), "{script}");
        }
        assert!(PACKAGES.iter().all(|(_, key)| CATALOG.iter().any(|(k, _)| k == key)));
        // The last node_modules counts: a package inside another's.
        assert_eq!(by_package(r"C:\x\node_modules\@openai\codex\node_modules\left-pad\i.js"), None);
        for not in [r"C:\x\node_modules\nsbagent\cli.js", r"C:\x\claude-code\cli.js", r"C:\x\node_modules", ""] {
            assert_eq!(by_package(not), None, "{not}");
        }
    }

    /// What npm's shims on Windows start, cmd's and PowerShell's.
    #[test]
    #[cfg(windows)]
    fn on_windows_a_node_shim_names_the_agent_by_its_package() {
        let npm = r"C:\Users\u\AppData\Roaming\npm";
        let cmd = format!(r"{npm}\\node_modules\@anthropic-ai\claude-code\cli.js");
        let pwsh = format!("{npm}/node_modules/@anthropic-ai/claude-code/cli.js");
        assert_eq!(by_argv(&words(&["node", &cmd])), Some("claude"));
        assert_eq!(by_argv(&words(&[r"C:\Program Files\nodejs\node.exe", &pwsh])), Some("claude"));
        let fnm = r"C:\Users\u\AppData\Local\fnm_multishells\1234_5678\node.exe";
        assert_eq!(by_argv(&words(&[fnm, "--no-warnings", &pwsh])), Some("claude"));
        let codex = format!(r"{npm}\\node_modules\@openai\codex\bin\codex.js");
        assert_eq!(by_argv(&words(&["node", &codex])), Some("codex"));
        let node = r"C:\Program Files\nodejs\node.exe";
        assert_eq!(by_argv(&words(&[node, r"C:\Users\u\.pi\agent\bin\pi-launcher.js"])), None);
        let pi = r"C:\Users\u\.pi\agent\install\releases\1.12.0\node_modules\@earendil-works\pi-coding-agent\dist\bundle\cli.js";
        assert_eq!(by_argv(&words(&[node, pi])), Some("pi"));
        assert_eq!(by_argv(&words(&["node", r"C:\x\node_modules\nsbagent\cli.js"])), None);
        assert_eq!(by_name(r"C:\Users\u\bin\claude.exe"), Some("claude"));
    }

    #[test]
    fn the_catalog_has_unique_keys_and_names() {
        let mut keys: Vec<_> = CATALOG.iter().map(|(k, _)| *k).collect();
        let mut names: Vec<_> = CATALOG.iter().flat_map(|(_, n)| n.iter().copied()).collect();
        let (k, n) = (keys.len(), names.len());
        keys.sort_unstable();
        keys.dedup();
        names.sort_unstable();
        names.dedup();
        assert_eq!((keys.len(), names.len()), (k, n));
        assert_eq!(k, 25);
        for (key, names) in CATALOG {
            assert!(names.iter().all(|n| by_name(n) == Some(*key) && normalized(n) == *n), "{key}");
        }
    }

    /// pid → (pgid, mine, name, argv, children).
    type Rows = HashMap<i32, (i32, bool, &'static str, Vec<String>, Vec<i32>)>;

    /// A process table.
    #[derive(Default)]
    struct Table {
        procs: Rows,
        reads: usize,
        visited: Vec<i32>,
        stale: bool,
        forks_only: bool,
        forgotten: Vec<u32>,
    }

    impl Table {
        fn add(&mut self, pid: i32, pgid: i32, name: &'static str, argv: &[&str], kids: &[i32]) {
            self.procs.insert(pid, (pgid, true, name, words(argv), kids.to_vec()));
        }
    }

    impl Procs for Table {
        fn stat(&mut self, pid: i32) -> Option<Proc> {
            self.reads += 1;
            self.procs.get(&pid).map(|p| Proc { pgid: p.0, mine: p.1, start: pid as u64 * 10 })
        }
        fn names(&mut self, pid: i32) -> [String; 2] {
            [self.procs[&pid].2.into(), String::new()]
        }
        fn argv(&mut self, pid: i32) -> Vec<String> {
            self.procs[&pid].3.clone()
        }
        fn children(&mut self, pid: i32, out: &mut Vec<i32>) {
            out.extend(&self.procs[&pid].4);
        }
        fn visiting(&mut self, _id: u32, pid: i32) {
            self.visited.push(pid);
        }
    }

    impl Watch for Table {
        fn holds(&mut self, _id: u32, _found: Option<&Found>, since: u64) -> bool {
            !self.stale && (!self.forks_only || since < SETTLE_ROUNDS)
        }
        fn forget(&mut self, id: u32) {
            self.forgotten.push(id);
        }
    }

    #[test]
    fn a_walk_stays_in_the_group_and_the_users_processes() {
        let mut t = Table::default();
        // npx (10) → sh (11) → node …/bin/gemini (12); a job in another group (20) runs claude.
        t.add(10, 10, "npm", &["npm", "exec", "x"], &[11, 20]);
        t.add(11, 10, "sh", &["sh", "-c", "gemini"], &[12]);
        t.add(12, 10, "node", &["node", "/x/bin/gemini"], &[]);
        t.add(20, 20, "claude", &["claude"], &[]);
        let found = walk(&mut t, 1, 10).unwrap();
        assert_eq!((found.key, found.pid, found.instance()), ("gemini", 12, "12@120".into()));
        assert!(!t.visited.contains(&20), "{:?}", t.visited);
        t.procs.get_mut(&12).unwrap().1 = false;
        assert_eq!(walk(&mut t, 1, 10), None, "another user's process");
    }

    #[test]
    fn a_walk_is_bounded() {
        let mut t = Table::default();
        let kids: Vec<i32> = (2..200).collect();
        t.add(1, 1, "make", &["make"], &kids);
        for pid in 2..200 {
            t.add(pid, 1, if pid == 199 { "codex" } else { "cc" }, &["cc"], &[]);
        }
        // Children are visited from the last: 199 is found among the first 64.
        assert_eq!(walk(&mut t, 1, 1).map(|f| f.key), Some("codex"));
        t.procs.get_mut(&199).unwrap().2 = "cc";
        t.procs.get_mut(&2).unwrap().2 = "codex";
        t.reads = 0;
        assert_eq!(walk(&mut t, 1, 1), None, "past the limit");
        assert_eq!(t.reads, WALK_LIMIT);
    }

    #[test]
    fn a_kept_walk_is_used_until_the_group_or_the_watch_says_otherwise() {
        let mut d = Detector::new(Table::default());
        d.watch.add(10, 10, "claude", &["claude"], &[]);
        d.watch.add(30, 30, "vim", &["vim"], &[]);
        d.round(&[1]);
        assert_eq!(d.detect(1, 10, false), None, "new in front: walked next round if still there");
        d.round(&[1]);
        assert_eq!(d.detect(1, 10, false).map(|f| f.key), Some("claude"));
        let reads = d.watch.reads;
        d.round(&[1]);
        assert_eq!(d.ask(1, 10, false), Some(Some(Found { key: "claude", pid: 10, start: 100 })));
        assert_eq!(d.detect(1, 10, false).map(|f| f.key), Some("claude"));
        assert_eq!((d.watch.reads, d.walks), (reads, 1), "kept");
        // The agent exec'd into another: the watch says stale.
        d.watch.procs.get_mut(&10).unwrap().2 = "codex";
        d.watch.stale = true;
        d.round(&[1]);
        assert_eq!(d.detect(1, 10, false).map(|f| f.key), Some("codex"));
        d.watch.stale = false;
        // Another job in front: none this round, walked the next if it is still there.
        assert_eq!(d.ask(1, 30, false), Some(None));
        d.round(&[1]);
        assert_eq!(d.ask(1, 30, false), None);
        assert_eq!(d.walk(1, 30), None);
        // Only forks: walked again after SETTLE_ROUNDS.
        d.watch.forks_only = true;
        let reads = d.watch.reads;
        for _ in 1..SETTLE_ROUNDS {
            d.round(&[1]);
            assert_eq!(d.detect(1, 30, false), None);
        }
        assert_eq!(d.watch.reads, reads);
        d.round(&[1]);
        d.detect(1, 30, false);
        assert!(d.watch.reads > reads);
    }

    #[test]
    fn a_short_job_is_never_walked() {
        let mut d = Detector::new(Table::default());
        // A build's jobs: each its own group, each gone by the next round.
        for group in 100..120 {
            d.watch.add(group, group, "cc", &["cc"], &[]);
            d.round(&[1]);
            assert_eq!(d.detect(1, group, false), None);
        }
        assert_eq!(d.walks, 0);
        d.round(&[1]);
        assert_eq!(d.detect(1, 119, false), None);
        assert_eq!(d.walks, 1, "one still in front is");
    }

    #[test]
    fn prompts_no_group_and_ended_terminals_drop_their_walks() {
        let mut d = Detector::new(Table::default());
        d.watch.add(10, 10, "claude", &["claude"], &[]);
        for _ in 0..2 {
            d.round(&[1, 2, 3]);
            for id in [1, 2, 3] {
                d.detect(id, 10, false);
            }
        }
        for id in [1, 2, 3] {
            assert!(d.detect(id, 10, false).is_some());
        }
        assert_eq!(d.detect(1, 10, true), None, "at its shell's prompt");
        assert_eq!(d.detect(2, -1, false), None, "no foreground group");
        d.round(&[]);
        let mut forgotten = d.watch.forgotten.clone();
        forgotten.sort_unstable();
        // Each walk is forgotten once before its first walk, and once more when dropped.
        assert_eq!(forgotten, vec![1, 1, 2, 2, 3, 3]);
        assert!(d.walked.is_empty());
    }
}
