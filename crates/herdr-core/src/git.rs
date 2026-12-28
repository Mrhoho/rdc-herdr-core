//! `git.status` and `git.diff`: what differs from the last commit in the Git
//! working tree a folder is in, for a person looking around its files. Git
//! says it; this only asks. Nothing in the repository or its index is
//! written, and nothing its configuration names (a file system monitor, an
//! external diff, a text converter, a hook) is started, but a content filter
//! that Git needs to compare a file (`filter.*.clean`, `filter.*.process`),
//! as any `git status` would.

use crate::api::{ExecParams, GitAgainst, GitChange, GitDiffParams, GitDiffResult, GitStatusParams, GitStatusResult};
use crate::files::disk::{CALL, DISK, PLACE, timed_out};
use crate::files::place::{given, io, reach};
use crate::platform;
use crate::project::{self, Project};
use crate::rpc::RpcError;
use crate::runtime::Core;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Changes one answer names at most.
const MOST: usize = 2000;
/// Bytes of a patch one answer has at most.
const PATCH: usize = 512 << 10;
/// Seconds one run of Git gets.
const LIMIT: f64 = 10.0;
/// Calls that run Git at once.
static CALLS: Semaphore = Semaphore::const_new(2);

async fn place() -> Result<SemaphorePermit<'static>, RpcError> {
    match tokio::time::timeout(PLACE, CALLS.acquire()).await {
        Ok(Ok(place)) => Ok(place),
        _ => Err(RpcError::new("busy", "too many calls are asking git", "try again in a moment")),
    }
}

pub async fn status(core: &Arc<Core>, p: GitStatusParams, from_afar: bool) -> Result<GitStatusResult, RpcError> {
    let _place = place().await?;
    let Some(tree) = Tree::around(core, p.path, p.path_raw, p.cwd, from_afar).await? else {
        return Ok(GitStatusResult::default());
    };
    let base = tree.base(p.against).await?;
    let mut diff = vec!["diff", &base.commit, "--raw", "--no-abbrev", "--numstat", "-z"];
    diff.extend(COMPARE);
    let others = ["ls-files", "--others", "--exclude-standard", "-z"];
    let both = ["ls-files", "--unmerged", "-z"];
    let (tracked, untracked, unmerged) = tokio::join!(tree.git(&diff), tree.git(&others), tree.git(&both));
    let (tracked, untracked, unmerged) = (tracked?.done()?, untracked?.done()?, unmerged?.done()?);
    let cut = tracked.cut || untracked.cut || unmerged.cut;
    let mut told = told(&records(&tracked));
    if !tracked.cut {
        tree.drop_touched(&mut told).await;
    }
    let (changes, total) = changes(told, &records(&unmerged), &records(&untracked), MOST);
    Ok(GitStatusResult {
        truncated: cut || changes.len() < total,
        root: Some(tree.root),
        folder: tree.folder,
        branch: tree.project.branch,
        commit: tree.project.commit,
        base: base.name,
        changes,
        total,
    })
}

pub async fn diff(core: &Arc<Core>, p: GitDiffParams, from_afar: bool) -> Result<GitDiffResult, RpcError> {
    let _place = place().await?;
    let Some(tree) = Tree::around(core, p.path, p.path_raw, p.cwd, from_afar).await? else {
        return Err(RpcError::new("not_found", "the folder is in no git working tree", ""));
    };
    let base = tree.base(p.against).await?;
    let mut args = vec!["diff", &base.commit, "--patch", "--unified=3", "--inter-hunk-context=0"];
    args.extend(COMPARE);
    args.extend(["--", &p.file]);
    args.extend(p.from.as_deref());
    let out = tree.git(&args).await?.done()?;
    Ok(patch(&out.stdout, out.cut, PATCH))
}

/// How two versions are compared, whatever the user's configuration says.
const COMPARE: [&str; 7] = [
    "--find-renames",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
    "--ignore-submodules=dirty",
    "--submodule=short",
];

/// A Git working tree.
struct Tree<'a> {
    core: &'a Arc<Core>,
    root: String,
    /// The folder asked about, in it.
    folder: String,
    project: Project,
}

/// What changes are told against.
struct Base {
    commit: String,
    /// The branch it was found by.
    name: Option<String>,
}

/// What a run of Git gave.
struct Ran {
    code: Option<i32>,
    stdout: Vec<u8>,
    /// It wrote more than is kept.
    cut: bool,
}

impl Ran {
    fn done(self) -> Result<Ran, RpcError> {
        if self.code == Some(0) { Ok(self) } else { Err(failed()) }
    }

    fn line(self) -> Result<String, RpcError> {
        Ok(String::from_utf8_lossy(&self.done()?.stdout).trim_end().into())
    }
}

/// Without what Git said, which may name paths.
fn failed() -> RpcError {
    RpcError::new("git_failed", "git could not say", "run `git status` in that folder to see why")
}

impl<'a> Tree<'a> {
    /// The one the folder is in. None for a folder in none, and for one that
    /// is no terminal's project either (this user's home; a share).
    async fn around(
        core: &'a Arc<Core>,
        path: String,
        path_raw: Option<String>,
        cwd: Option<String>,
        from_afar: bool,
    ) -> Result<Option<Tree<'a>>, RpcError> {
        let path = given(&path, path_raw.as_deref())?;
        let project = DISK
            .run(PLACE, CALL, move || {
                let folder = reach(&PathBuf::from(crate::exec::folder(cwd.as_deref(), from_afar)), &path)?;
                // Git is asked in text: a path that is not Unicode has none.
                folder.to_str().map_or(Ok(None), project::around).map_err(|e| io(&e))
            })
            .await?;
        let Some((project, root, folder)) = project else { return Ok(None) };
        let tree = Tree { core, root, folder, project };
        // Its settings may name another working tree than the one that is told.
        let up = tree.git(&["rev-parse", "--show-cdup"]).await?.line()?;
        if up.is_empty() { Ok(Some(tree)) } else { Err(failed()) }
    }

    /// Takes out the files that are as they were, but for their times. Git
    /// itself does not list them, and then writes their times into its index:
    /// for that it takes the lock another git may want, and starts a hook. So
    /// it is told not to look (`diff.autoRefreshIndex`), and this does.
    async fn drop_touched(&self, told: &mut Vec<Told>) {
        // Of a text it says so: there are no lines to count.
        told.retain(|t| !(t.same_kind && t.lines == Lines::Untold));
        let unsure = |t: &Told| {
            let named = !t.change.path.contains('\n') && !t.change.path.starts_with('"');
            t.same_kind && t.lines == Lines::Binary && t.unread && named
        };
        let paths: Vec<&str> = told.iter().filter(|t| unsure(t)).map(|t| t.change.path.as_str()).collect();
        if paths.is_empty() {
            return;
        }
        let input = paths.join("\n") + "\n";
        // One that went meanwhile ends the run: they are all told as changed.
        let Ok(Ok(ran)) = self.run(&["hash-object", "--stdin-paths"], Some(&input)).await.map(Ran::done) else {
            return;
        };
        let hashes = String::from_utf8_lossy(&ran.stdout);
        let mut hashes = hashes.lines();
        told.retain(|t| !unsure(t) || hashes.next() != Some(&t.was));
    }

    async fn git(&self, args: &[&str]) -> Result<Ran, RpcError> {
        self.run(args, None).await
    }

    async fn run(&self, args: &[&str], input: Option<&str>) -> Result<Ran, RpcError> {
        let always = ["--no-pager", "--no-optional-locks", "--literal-pathspecs", "-c", "core.fsmonitor=false"];
        let quote = ["-c", "core.quotePath=false", "-c", "diff.autoRefreshIndex=false"];
        let p = ExecParams {
            argv: ["git"].iter().chain(&always).chain(&quote).chain(args).map(ToString::to_string).collect(),
            line: None,
            on: None,
            cwd: Some(self.root.clone()),
            env: Vec::new(),
            timeout: Some(LIMIT),
            input: input.map(|text| crate::put::encode(text.as_bytes())),
            stdin: false,
        };
        let ran = crate::exec::run_as(self.core, p, false, |argv, env| {
            let path = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PATH")).map(|(_, v)| v.as_str());
            let git = platform::find_git(path.unwrap_or_default())
                .ok_or_else(|| RpcError::new("git_missing", "git is not installed there", ""))?;
            argv[0] = git.to_string_lossy().into_owned();
            // Whatever repository the core was started in is not this one.
            env.retain(|k, _| !k.to_ascii_uppercase().starts_with("GIT_"));
            // Nor is one further up, where the `.git` here is none.
            let above = std::path::Path::new(&self.root).parent().map(|up| up.to_string_lossy().into_owned());
            for (name, value) in [
                ("GIT_CEILING_DIRECTORIES", above.unwrap_or_default().as_str()),
                // The first is not known to a git from before 2.45.
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_ALLOW_PROTOCOL", ""),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("LC_ALL", "C"),
            ] {
                env.insert(name.into(), value.into());
            }
            Ok(())
        })
        .await
        // What could not be started is named by its path.
        .map_err(|e| if e.kind == "spawn_failed" { failed() } else { e })?;
        if ran.timed_out {
            return Err(timed_out());
        }
        Ok(Ran { code: ran.code, stdout: crate::put::decode(&ran.stdout).unwrap_or_default(), cut: ran.truncated })
    }

    async fn base(&self, against: GitAgainst) -> Result<Base, RpcError> {
        if let GitAgainst::Branch = against {
            let mut args = vec!["for-each-ref", "--format=%(refname)%00%(symref)"];
            args.extend(MAIN);
            let refs = self.git(&args).await?.line()?;
            let none = || RpcError::new("no_base", "no main branch to compare with", "");
            let name = main_branch(&refs).ok_or_else(none)?;
            let common = self.git(&["merge-base", "HEAD", name]).await?;
            let short = name.strip_prefix("refs/heads/").or(name.strip_prefix("refs/remotes/")).unwrap_or(name);
            return match common.code {
                Some(0) => Ok(Base { commit: common.line()?, name: Some(short.into()) }),
                _ => Err(none()),
            };
        }
        let head = self.git(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).await?;
        let commit = match head.code {
            Some(0) => head.line()?,
            // Nothing was committed yet: all there is, is new.
            Some(1) => self.git(&["hash-object", "-t", "tree", "--stdin"]).await?.line()?,
            _ => return Err(failed()),
        };
        Ok(Base { commit, name: None })
    }
}

/// Where a repository's main branch is looked for, the first that is there.
const MAIN: [&str; 5] = [
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
    "refs/heads/main",
    "refs/heads/master",
];

/// The main branch among `refs`: lines of a name and what it stands for.
fn main_branch(refs: &str) -> Option<&str> {
    let refs: Vec<(&str, &str)> = refs.lines().filter_map(|line| line.split_once('\0')).collect();
    let (name, stands_for) = MAIN.iter().find_map(|main| refs.iter().find(|(name, _)| name == main))?;
    Some(if stands_for.is_empty() { name } else { stands_for })
}

/// What Git ended with a NUL each; a last one that was cut off is none.
fn records(ran: &Ran) -> Vec<String> {
    let mut records: Vec<&[u8]> = ran.stdout.split(|b| *b == 0).collect();
    records.pop();
    records.into_iter().map(|r| String::from_utf8_lossy(r).into_owned()).collect()
}

/// How many lines of a file Git says differ.
#[derive(PartialEq)]
enum Lines {
    Untold,
    Binary,
    Counted,
}

/// What `git diff --raw --numstat` told of one file.
struct Told {
    change: GitChange,
    /// Modified, and a file of the same mode as before.
    same_kind: bool,
    /// Git did not look into it: its index has other times.
    unread: bool,
    /// The object it was.
    was: String,
    lines: Lines,
}

fn told(records: &[String]) -> Vec<Told> {
    let mut all: Vec<Told> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut records = records.iter();
    while let Some(record) = records.next() {
        if let Some(facts) = record.strip_prefix(':') {
            let facts: Vec<&str> = facts.split(' ').collect();
            let [mode, now, was, is, word] = facts[..] else { break };
            let Some(mut path) = records.next() else { break };
            let mut from = None;
            let change = match word.as_bytes().first() {
                Some(b'A') => "added",
                Some(b'D') => "deleted",
                Some(b'R' | b'C') => {
                    let Some(to) = records.next() else { break };
                    from = Some(std::mem::replace(&mut path, to).clone());
                    "renamed"
                }
                _ => "modified",
            };
            at.insert(path.clone(), all.len());
            all.push(Told {
                change: GitChange { path: path.clone(), change: change.into(), from, ..Default::default() },
                same_kind: word == "M" && mode == now,
                unread: is.bytes().all(|b| b == b'0'),
                was: was.into(),
                lines: Lines::Untold,
            });
            continue;
        }
        let mut facts = record.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (facts.next(), facts.next(), facts.next()) else { continue };
        // A renamed one's two names follow by themselves.
        let path = if path.is_empty() { records.nth(1).map(String::as_str) } else { Some(path) };
        if let Some(told) = path.and_then(|path| at.get(path)).map(|i| &mut all[*i]) {
            (told.change.added, told.change.removed) = (added.parse().ok(), removed.parse().ok());
            told.lines = if told.change.added.is_some() { Lines::Counted } else { Lines::Binary };
        }
    }
    all
}

/// All changes by path: those of tracked files, what `git ls-files -z` told
/// of unmerged ones (once a side) and of untracked ones. `most` of them,
/// tracked ones first, and how many there are.
fn changes(told: Vec<Told>, unmerged: &[String], untracked: &[String], most: usize) -> (Vec<GitChange>, usize) {
    let mut changes: Vec<GitChange> = told.into_iter().map(|t| t.change).collect();
    let mut at: HashMap<String, usize> = changes.iter().enumerate().map(|(i, c)| (c.path.clone(), i)).collect();
    for (_, path) in unmerged.iter().filter_map(|record| record.split_once('\t')) {
        let known = *at.entry(path.into()).or_insert_with(|| {
            changes.push(GitChange { path: path.into(), ..Default::default() });
            changes.len() - 1
        });
        changes[known].change = "conflicted".into();
    }
    let mut total = changes.len();
    changes.truncate(most);
    for path in untracked {
        // A repository of its own in here is told as a folder.
        let (path, folder) = path.strip_suffix('/').map_or((path.as_str(), false), |path| (path, true));
        let change = GitChange { path: path.into(), change: "untracked".into(), folder, ..Default::default() };
        // Taken out of Git and still there.
        if let Some(known) = at.get(path) {
            if let Some(known) = changes.get_mut(*known).filter(|c| c.change == "deleted") {
                *known = change;
            }
            continue;
        }
        total += 1;
        if changes.len() < most {
            changes.push(change);
        }
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    (changes, total)
}

/// A patch of at most `most` bytes, whole lines of it.
fn patch(bytes: &[u8], cut: bool, most: usize) -> GitDiffResult {
    let long = bytes.len() > most;
    let kept = if long { &bytes[..most] } else { bytes };
    let truncated = cut || long;
    let end = if truncated { kept.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1) } else { kept.len() };
    let patch = String::from_utf8_lossy(&kept[..end]).into_owned();
    // Told where the hunks would be: a line of a text starts with a sign.
    let binary = patch.lines().any(|line| line.starts_with("Binary files "));
    GitDiffResult { patch, binary, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(records: &[&str]) -> Vec<String> {
        records.iter().map(ToString::to_string).collect()
    }

    fn lines(changes: &[GitChange]) -> Vec<(&str, &str, Option<u64>, Option<u64>)> {
        changes.iter().map(|c| (c.path.as_str(), c.change.as_str(), c.added, c.removed)).collect()
    }

    #[test]
    fn every_kind_of_change_is_told_once_with_its_lines() {
        let tracked = strings(&[
            ":100644 100644 1 0 M",
            "src/a\tb.rs",
            ":000000 100644 0 0 A",
            "new",
            ":100644 000000 1 0 D",
            "gone",
            ":100644 100644 1 0 R090",
            "old name",
            "new name",
            ":100644 100644 1 0 M",
            "both",
            ":100644 000000 1 0 D",
            "let go",
            "3\t1\tsrc/a\tb.rs",
            "-\t-\tnew",
            "0\t7\tgone",
            "0\t5\tlet go",
            "1\t2\t",
            "old name",
            "new name",
        ]);
        let unmerged = strings(&["100644 1 1\tboth", "100644 1 2\tboth", "100644 1 3\ttheirs"]);
        let (all, total) = changes(told(&tracked), &unmerged, &strings(&["let go", "inner/", "zz"]), 10);
        assert_eq!(
            lines(&all),
            [
                ("both", "conflicted", None, None),
                ("gone", "deleted", Some(0), Some(7)),
                ("inner", "untracked", None, None),
                ("let go", "untracked", None, None),
                ("new", "added", None, None),
                ("new name", "renamed", Some(1), Some(2)),
                ("src/a\tb.rs", "modified", Some(3), Some(1)),
                ("theirs", "conflicted", None, None),
                ("zz", "untracked", None, None),
            ]
        );
        assert_eq!(total, 9);
        assert_eq!(all[5].from.as_deref(), Some("old name"));
        assert!(all[2].folder && !all[8].folder);
    }

    #[test]
    fn too_many_changes_keep_the_tracked_ones_and_say_how_many() {
        let tracked = strings(&[":1 1 1 0 M", "x", ":1 1 1 0 M", "y"]);
        let (all, total) = changes(told(&tracked), &[], &strings(&["a", "b"]), 3);
        assert_eq!(all.iter().map(|c| c.path.as_str()).collect::<Vec<_>>(), ["a", "x", "y"]);
        assert_eq!(total, 4);
        assert_eq!(changes(told(&tracked), &[], &strings(&["x"]), 1).0.len(), 1);
    }

    #[test]
    fn what_was_cut_off_is_no_record() {
        let ran = |stdout: &[u8]| Ran { code: Some(0), stdout: stdout.into(), cut: true };
        assert_eq!(records(&ran(b"a\0b\0c")), ["a", "b"]);
        assert!(records(&ran(b"")).is_empty());
        let cut = patch(b"@@ -1 +1 @@\n-a\n+b\n", false, 16);
        assert_eq!((cut.patch.as_str(), cut.truncated), ("@@ -1 +1 @@\n-a\n", true));
        assert!(!patch(b"+Binary files a and b differ\n", false, 99).binary);
        assert!(patch(b"diff --git a/x b/x\nBinary files a/x and b/x differ\n", false, 99).binary);
    }

    #[test]
    fn the_main_branch_is_what_the_remote_says_it_is() {
        let head = "refs/remotes/origin/HEAD\0refs/remotes/origin/trunk";
        assert_eq!(main_branch(&format!("refs/heads/main\0\n{head}")), Some("refs/remotes/origin/trunk"));
        assert_eq!(main_branch("refs/heads/main\0\nrefs/heads/master\0"), Some("refs/heads/main"));
        assert_eq!(main_branch(""), None);
    }
}
