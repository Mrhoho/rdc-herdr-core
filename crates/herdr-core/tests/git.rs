//! git.status and git.diff: what changed in the working tree a folder is in.
#![cfg(feature = "nearshell-test")]

mod common;

use common::framed::Framed;
use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Git as a person's shell runs it, told nothing of this machine's settings.
fn git(at: &Path, args: &[&str]) -> String {
    let nowhere = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "core.autocrlf=false"];
    let out = std::process::Command::new("git")
        .current_dir(at)
        .env("GIT_CONFIG_GLOBAL", nowhere)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(who)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().into()
}

fn repository(s: &Session, name: &str) -> PathBuf {
    let at = s.root.join(name);
    std::fs::create_dir_all(at.join("src/deep")).unwrap();
    git(&at, &["init", "-q", "-b", "main"]);
    at
}

fn commit(at: &Path) {
    git(at, &["add", "-A"]);
    git(at, &["commit", "-q", "-m", "x"]);
}

fn kind_of(reply: &Value) -> &str {
    reply["error"]["data"]["kind"].as_str().unwrap_or_else(|| panic!("not an error: {reply}"))
}

fn told(status: &Value) -> Vec<String> {
    let line = |c: &Value| {
        format!("{} {} +{} -{}", c["change"].as_str().unwrap(), c["path"].as_str().unwrap(), c["added"], c["removed"])
    };
    status["changes"].as_array().unwrap_or_else(|| panic!("{status}")).iter().map(line).collect()
}

#[test]
fn a_working_tree_tells_what_differs_from_its_last_commit() {
    let s = Session::new();
    let at = repository(&s, "r");
    let mut c = Framed::open(&s);
    let hello = c.call("hello", json!({}));
    assert!(hello["result"]["features"].as_array().unwrap().contains(&json!("git")), "{hello}");

    // Nothing committed yet: all there is, is new.
    std::fs::write(at.join("first"), "1\n").unwrap();
    git(&at, &["add", "first"]);
    let r = c.call("git.status", json!({"path": at}))["result"].clone();
    assert_eq!(told(&r), ["added first +1 -0"], "{r}");
    assert_eq!(r["branch"], "main");

    let long: String = (0..40).map(|i| format!("line {i}\n")).collect();
    for name in ["src/staged.rs", "src/both.rs", "src/deep/work.rs", "src/gone.rs", "src/old name.rs", "名字.txt"] {
        std::fs::write(at.join(name), format!("{name}\n{long}")).unwrap();
    }
    std::fs::write(at.join("picture"), [0u8, 1, 2, 3]).unwrap();
    std::fs::write(at.join(".gitignore"), "ignored\n").unwrap();
    commit(&at);
    let r = c.call("git.status", json!({"path": at}))["result"].clone();
    assert_eq!((told(&r).len(), &r["total"], &r["truncated"]), (0, &json!(0), &json!(false)), "{r}");

    let change = |name: &str, from: &str, to: &str| {
        let text = std::fs::read_to_string(at.join(name)).unwrap();
        std::fs::write(at.join(name), text.replace(from, to)).unwrap();
    };
    change("src/staged.rs", "line 3\n", "line three\n");
    change("src/both.rs", "line 3\n", "");
    git(&at, &["add", "-A"]);
    change("src/both.rs", "line 30\n", "line 30\nmore\n");
    change("src/deep/work.rs", "line 1\n", "one\n");
    change("名字.txt", "line 2\n", "二\n");
    std::fs::remove_file(at.join("src/gone.rs")).unwrap();
    std::fs::write(at.join("picture"), [0u8, 9, 9]).unwrap();
    std::fs::write(at.join("ignored"), "x").unwrap();
    std::fs::create_dir(at.join("fresh")).unwrap();
    std::fs::write(at.join("fresh/a b"), "x\n").unwrap();
    git(&at, &["mv", "src/old name.rs", "src/new name.rs"]);
    let index = std::fs::read(at.join(".git/index")).unwrap();
    // From any folder in it, staged or not.
    let r = c.call("git.status", json!({"path": "deep", "cwd": at.join("src")}))["result"].clone();
    assert_eq!(
        told(&r),
        [
            "untracked fresh/a b +null -null",
            "modified picture +null -null",
            "modified src/both.rs +1 -1",
            "modified src/deep/work.rs +1 -1",
            "deleted src/gone.rs +0 -41",
            "renamed src/new name.rs +0 -0",
            "modified src/staged.rs +1 -1",
            "modified 名字.txt +1 -1",
        ],
        "{r}"
    );
    assert_eq!(r["changes"][5]["from"], "src/old name.rs");
    assert_eq!(r["folder"], "src/deep");
    assert!(Path::new(r["root"].as_str().unwrap()).ends_with("r"), "{r}");

    let mut diff = |file: &str, from: Value| {
        c.call("git.diff", json!({"path": r["root"], "file": file, "from": from}))["result"].clone()
    };
    let both = diff("src/both.rs", Value::Null);
    let text = both["patch"].as_str().unwrap_or_else(|| panic!("{both}"));
    assert!(text.contains("\n-line 3\n") && text.contains("\n+more\n"), "{text}");
    assert_eq!((&both["binary"], &both["truncated"]), (&json!(false), &json!(false)));
    assert_eq!(diff("picture", Value::Null)["binary"], true);
    assert_eq!(diff("fresh/a b", Value::Null)["patch"], "");
    let moved = diff("src/new name.rs", json!("src/old name.rs"));
    assert!(moved["patch"].as_str().unwrap().contains("rename from src/old name.rs\n"), "{moved}");
    assert_eq!(std::fs::read(at.join(".git/index")).unwrap(), index, "nothing was written");
}

#[test]
fn a_branch_tells_what_it_did_since_it_left_the_main_one() {
    let s = Session::new();
    let at = repository(&s, "r");
    std::fs::write(at.join("a"), "1\n").unwrap();
    commit(&at);
    git(&at, &["switch", "-q", "-c", "work"]);
    std::fs::write(at.join("mine"), "1\n").unwrap();
    commit(&at);
    git(&at, &["switch", "-q", "main"]);
    std::fs::write(at.join("theirs"), "1\n").unwrap();
    commit(&at);
    // In a linked worktree, as agents work.
    let linked = s.root.join("linked");
    git(&at, &["worktree", "add", "-q", linked.to_str().unwrap(), "work"]);
    std::fs::write(linked.join("a"), "2\n").unwrap();
    let mut c = Framed::open(&s);
    let since = c.call("git.status", json!({"path": linked, "against": "branch"}))["result"].clone();
    assert_eq!(told(&since), ["modified a +1 -1", "added mine +1 -0"], "{since}");
    assert_eq!((&since["base"], &since["branch"]), (&json!("main"), &json!("work")));
    assert!(Path::new(since["root"].as_str().unwrap()).ends_with("linked"), "{since}");
    let last = c.call("git.status", json!({"path": linked}))["result"].clone();
    assert_eq!(told(&last), ["modified a +1 -1"]);
    assert!(last["base"].is_null());
    let mine = c.call("git.diff", json!({"path": linked, "file": "mine", "against": "branch"}));
    assert!(mine["result"]["patch"].as_str().unwrap().contains("\n+1\n"), "{mine}");

    // A merge that does not come out by itself.
    git(&linked, &["checkout", "-q", "a"]);
    std::fs::write(linked.join("theirs"), "2\n").unwrap();
    commit(&linked);
    let merge = std::process::Command::new("git")
        .current_dir(&linked)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "merge", "-q", "main"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    let r = c.call("git.status", json!({"path": linked}))["result"].clone();
    assert!(told(&r).iter().any(|line| line.starts_with("conflicted theirs ")), "{r}");

    git(&at, &["branch", "-m", "main", "other"]);
    assert_eq!(kind_of(&c.call("git.status", json!({"path": at, "against": "branch"}))), "no_base");
}

#[test]
fn a_folder_in_no_repository_and_one_git_cannot_read_say_so() {
    let s = Session::new();
    let plain = s.root.join("plain");
    std::fs::create_dir(&plain).unwrap();
    let mut c = Framed::open(&s);
    let r = c.call("git.status", json!({"path": plain}))["result"].clone();
    assert_eq!((&r["root"], &r["changes"]), (&Value::Null, &json!([])), "{r}");
    assert_eq!(kind_of(&c.call("git.diff", json!({"path": plain, "file": "x"}))), "not_found");
    assert_eq!(kind_of(&c.call("git.status", json!({"path": plain, "on": "box"}))), "invalid_params");
    // It looks like one and is none.
    std::fs::create_dir(plain.join(".git")).unwrap();
    std::fs::write(plain.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let r = c.call("git.status", json!({"path": plain}));
    assert_eq!(kind_of(&r), "git_failed");
    assert!(!r.to_string().contains("plain"), "an error names no path: {r}");
}

/// Files that were only touched: Git would put their times into its index,
/// for which it takes the lock and starts a hook.
#[test]
fn a_touched_file_is_no_change_and_the_index_is_left_alone() {
    let s = Session::new();
    let at = repository(&s, "r");
    for (name, bytes) in [("text", &b"1\n"[..]), ("picture", &[0, 1, 2]), ("changed", &[0, 1]), ("let go", b"1\n")] {
        std::fs::write(at.join(name), bytes).unwrap();
    }
    commit(&at);
    git(&at, &["rm", "-q", "--cached", "let go"]);
    let hook = at.join(".git/hooks/post-index-change");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\ntouch ran\n").unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(at.join("changed"), [0, 2]).unwrap();
    for name in ["text", "picture"] {
        let file = std::fs::File::options().write(true).open(at.join(name)).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(9000)).unwrap();
    }
    let index = std::fs::read(at.join(".git/index")).unwrap();
    let mut c = Framed::open(&s);
    let r = c.call("git.status", json!({"path": at}))["result"].clone();
    // Taken out of Git and still there: Git does not follow it any more.
    assert_eq!(told(&r), ["modified changed +null -null", "untracked let go +null -null"], "{r}");
    let d = c.call("git.diff", json!({"path": at, "file": "text"}))["result"].clone();
    assert_eq!(d["patch"], "", "{d}");
    assert_eq!(std::fs::read(at.join(".git/index")).unwrap(), index);
    assert!(!at.join("ran").exists());
}

/// Git takes the repository around a `.git` that is none, or the tree its
/// settings name: neither is the one that is told.
#[test]
fn only_the_working_tree_that_is_told_is_looked_at() {
    let s = Session::new();
    let at = repository(&s, "r");
    std::fs::write(at.join("a"), "1\n").unwrap();
    commit(&at);
    std::fs::write(at.join("a"), "2\n").unwrap();
    std::fs::create_dir_all(at.join("inner/.git")).unwrap();
    let mut c = Framed::open(&s);
    assert_eq!(kind_of(&c.call("git.status", json!({"path": at.join("inner")}))), "git_failed");
    git(&at, &["config", "core.worktree", s.root.to_str().unwrap()]);
    assert_eq!(kind_of(&c.call("git.status", json!({"path": at}))), "git_failed");
}

/// What a repository's settings name is not started.
#[test]
#[cfg(unix)]
fn nothing_a_repository_names_is_run() {
    let s = Session::new();
    let at = repository(&s, "r");
    std::fs::write(at.join(".gitattributes"), "* diff=x\n").unwrap();
    std::fs::write(at.join("a"), "1\n").unwrap();
    commit(&at);
    std::fs::write(at.join("a"), "2\n").unwrap();
    let mark = s.root.join("ran");
    let run = format!("touch {}; false", mark.display());
    for name in ["core.fsmonitor", "diff.external", "diff.x.command", "diff.x.textconv", "core.pager"] {
        git(&at, &["config", name, &run]);
    }
    let mut c = Framed::open(&s);
    let r = c.call("git.status", json!({"path": at}))["result"].clone();
    assert_eq!(told(&r), ["modified a +1 -1"], "{r}");
    let d = c.call("git.diff", json!({"path": at, "file": "a"}))["result"].clone();
    assert!(d["patch"].as_str().unwrap().contains("\n+2\n"), "{d}");
    assert!(!mark.exists());
}
