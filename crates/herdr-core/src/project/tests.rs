use super::look::{MARKER_MAX, look, look_as, named_here, read_as, stamp_of};
use super::*;
use crate::platform;

/// Folders of its own under the temporary folder, which stands for home: no
/// look goes above it.
struct Tree(PathBuf);

impl Tree {
    fn new() -> Tree {
        let named = std::env::temp_dir().join(format!("hc-project-{}", platform::random_hex()));
        std::fs::create_dir_all(&named).unwrap();
        // As the system names it: no links, no short names.
        let long = PathBuf::from(platform::long_path(&named.to_string_lossy()));
        Tree(crate::files::place::follow(&long, |_| true).unwrap().unwrap().0)
    }
    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/').filter(|part| !part.is_empty()).fold(self.0.clone(), |at, part| at.join(part))
    }
    fn at(&self, rel: &str) -> String {
        self.path(rel).to_string_lossy().into_owned()
    }
    fn dir(&self, rel: &str) -> &Tree {
        std::fs::create_dir_all(self.path(rel)).unwrap();
        self
    }
    fn file(&self, rel: &str, text: impl AsRef<[u8]>) -> &Tree {
        let path = self.path(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self
    }
    /// A repository at `rel` on `branch`.
    fn repo(&self, rel: &str, branch: &str) -> &Tree {
        self.file(&format!("{rel}/.git/HEAD"), format!("ref: refs/heads/{branch}\n"))
    }
    /// A linked worktree at `rel` of the repository whose folder is `git`.
    fn worktree(&self, rel: &str, git: &str, branch: &str) -> &Tree {
        let own = format!("{git}/worktrees/w");
        self.file(&format!("{own}/HEAD"), format!("ref: refs/heads/{branch}\n"))
            .file(&format!("{own}/commondir"), "../..\n")
            .file(&format!("{rel}/.git"), format!("gitdir: {}\n", self.at(&own)))
    }
    fn look(&self, rel: &str) -> Option<Project> {
        look(&self.at(rel), Some(&self.0)).unwrap().project
    }
    fn project(&self, root: &str, branch: Option<&str>) -> Option<Project> {
        Some(Project { root: self.at(root), branch: branch.map(Into::into), commit: None, worktree: None })
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn head_gives_a_branch_git_would_take_or_eight_digits_of_a_commit() {
    let branch = |text: &str| head(text.as_bytes()).0;
    assert_eq!(branch("ref: refs/heads/main\n").as_deref(), Some("main"));
    assert_eq!(branch("ref: refs/heads/feature/a-b_c.d\r\n").as_deref(), Some("feature/a-b_c.d"));
    assert_eq!(branch("ref: refs/heads/分支").as_deref(), Some("分支"));
    for bad in [
        "",
        "/a",
        "a/",
        "a.",
        "a..b",
        "a//b",
        "a@{b",
        "a b",
        "a\tb",
        "a~b",
        "a^b",
        "a:b",
        "a?b",
        "a*b",
        "a[b",
        "a\\b",
        ".a",
        "a/.b",
        "a.lock",
        "a.lock/b",
        "a\u{7f}b",
        "a\u{202e}b",
        "a\u{1b}[31mb",
    ] {
        assert_eq!(head(format!("ref: refs/heads/{bad}\n").as_bytes()), (None, None), "{bad:?}");
    }
    assert_eq!(branch(&format!("ref: refs/heads/{}", "a".repeat(256))), None, "too long to show");
    for other in
        ["ref: refs/tags/v1\n", "ref: refs/heads/a\nref: refs/heads/b\n", "ref: refs/heads/a\0", "main\n", "\n"]
    {
        assert_eq!(head(other.as_bytes()), (None, None), "{other:?}");
    }
    assert_eq!(head(b"ref: refs/heads/\xff\n"), (None, None), "not text");

    let commit = "0123456789abcdef".repeat(4);
    assert_eq!(head(format!("{}\n", &commit[..40]).as_bytes()), (None, Some("01234567".into())));
    assert_eq!(head(commit.as_bytes()), (None, Some("01234567".into())), "a longer hash");
    for other in [&commit[..39], &commit[..41], &commit[..40].to_uppercase(), &format!("{}g", &commit[..39])] {
        assert_eq!(head(other.as_bytes()), (None, None), "{other:?}");
    }
}

#[test]
fn a_git_file_points_at_one_folder_on_one_line() {
    assert_eq!(pointer(b"gitdir: ../.git/modules/a b\n"), Some("../.git/modules/a b"));
    for bad in [&b"gitdir: \n"[..], b"gitdir:x\n", b"x\n", b"gitdir: a\ngitdir: b\n", b"gitdir: a\0b", b"gitdir: \xff"]
    {
        assert_eq!(pointer(bad), None, "{:?}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn a_folder_is_in_the_repository_above_it_up_to_home() {
    let t = Tree::new();
    t.repo("repo", "main").dir("repo/src/deep").dir("plain/sub");
    assert_eq!(t.look("repo"), t.project("repo", Some("main")));
    assert_eq!(t.look("repo/src/deep"), t.project("repo", Some("main")));
    assert_eq!(t.look("plain/sub"), None);
    assert_eq!(t.look("gone"), None, "no such folder");
    t.file("repo/src/file", "x");
    assert_eq!(t.look("repo/src/file"), None, "not a folder");

    // Home is nobody's project, whatever is in it.
    t.repo("", "dotfiles");
    assert_eq!(t.look(""), None);
    assert_eq!(t.look("plain/sub"), None);
    assert_eq!(t.look("repo/src"), t.project("repo", Some("main")));
    // Nor is the top of a drive: without a home the look ends there.
    let top = t.0.ancestors().last().unwrap().to_string_lossy().into_owned();
    assert_eq!(look(&top, None).unwrap().project, None);
}

#[test]
fn a_linked_worktree_names_its_repositorys_main_working_tree() {
    let t = Tree::new();
    t.repo("main", "main").worktree("trees/wt", "main/.git", "topic").dir("trees/wt/src");
    let found =
        Project { root: t.at("main"), branch: Some("topic".into()), commit: None, worktree: Some(t.at("trees/wt")) };
    assert_eq!(t.look("trees/wt/src"), Some(found.clone()));
    assert_eq!(t.look("main"), t.project("main", Some("main")), "the main tree is no worktree of itself");

    // Pointed at from where the file is.
    t.file("trees/wt/.git", "gitdir: ../../main/.git/worktrees/w\n");
    assert_eq!(t.look("trees/wt"), Some(found));

    // A bare repository has no working tree of its own: the worktree's.
    t.file("bare.git/HEAD", "ref: refs/heads/main\n").worktree("trees/of-bare", "bare.git", "fix");
    let own = Project {
        root: t.at("trees/of-bare"),
        branch: Some("fix".into()),
        commit: None,
        worktree: Some(t.at("trees/of-bare")),
    };
    assert_eq!(t.look("trees/of-bare"), Some(own));
}

#[test]
fn a_worktree_of_a_repository_in_home_keeps_its_own_root() {
    let t = Tree::new();
    t.repo("", "dotfiles").worktree("wt", ".git", "topic");
    let found = t.look("wt").unwrap();
    assert_eq!((found.root, found.worktree), (t.at("wt"), Some(t.at("wt"))));
}

#[test]
fn a_submodule_is_its_own_project_at_its_commit() {
    let t = Tree::new();
    t.repo("super", "main")
        .file("super/.git/modules/sub/HEAD", "89abcdef".repeat(5) + "\n")
        .file("super/sub/.git", "gitdir: ../.git/modules/sub\n");
    let found = Project { root: t.at("super/sub"), branch: None, commit: Some("89abcdef".into()), worktree: None };
    assert_eq!(t.look("super/sub"), Some(found));
}

#[test]
fn markers_that_say_nothing_usable_are_passed_over() {
    let t = Tree::new();
    t.repo("outer", "main").dir("outer/in");
    let big = "gitdir: ".to_string() + &"a".repeat(MARKER_MAX as usize);
    for marker in ["nonsense\n", "gitdir: \n", "gitdir: ../nowhere\n", "gitdir: a\0b\n", &big, "gitdir: HEAD\n"] {
        t.file("outer/in/.git", marker);
        assert_eq!(t.look("outer/in"), t.project("outer", Some("main")), "{:?}", &marker[..marker.len().min(24)]);
    }
    // A HEAD that is too long or says nothing: a project still, on no branch.
    for said in ["ref: refs/heads/".to_string() + &"a".repeat(MARKER_MAX as usize), "what\n".into(), String::new()] {
        t.file("outer/.git/HEAD", &said);
        assert_eq!(t.look("outer/in"), t.project("outer", None), "{:?}", &said[..said.len().min(24)]);
    }
    std::fs::remove_file(t.path("outer/.git/HEAD")).unwrap();
    assert_eq!(t.look("outer"), t.project("outer", None), "no HEAD at all");
    // A marker file of exactly the limit is read, a longer one is not.
    t.repo("outer", "main").worktree("limit", "outer/.git", "topic");
    let padded = |len: usize| {
        let (start, end) = ("gitdir: ", "../outer/.git/worktrees/w\n");
        format!("{start}{}{end}", "./".repeat((len - start.len() - end.len()) / 2))
    };
    t.file("limit/.git", padded(MARKER_MAX as usize));
    assert_eq!(std::fs::metadata(t.path("limit/.git")).unwrap().len(), MARKER_MAX);
    assert_eq!(t.look("limit").unwrap().branch.as_deref(), Some("topic"));
    t.file("limit/.git", padded(MARKER_MAX as usize + 2));
    assert_eq!(t.look("limit"), None);
}

#[cfg(unix)]
#[test]
fn links_are_followed_to_the_folder_and_never_to_a_marker() {
    use std::os::unix::fs::symlink;
    let t = Tree::new();
    t.repo("real", "main").dir("real/src").dir("elsewhere");
    // The folder itself by a link: the project is named as the system names it.
    symlink(t.path("real/src"), t.path("by-link")).unwrap();
    assert_eq!(t.look("by-link"), t.project("real", Some("main")));

    // A `.git` that is a link is not followed.
    t.dir("linked");
    symlink(t.path("real/.git"), t.path("linked/.git")).unwrap();
    assert_eq!(t.look("linked"), None);

    // Nor are a HEAD and a commondir that are links: nothing is read through them.
    t.file("elsewhere/secret", "ref: refs/heads/secret\n").dir("odd/.git").dir("other/.git");
    symlink(t.path("elsewhere/secret"), t.path("odd/.git/HEAD")).unwrap();
    t.file("elsewhere/common", "../../other/.git\n");
    symlink(t.path("elsewhere/common"), t.path("odd/.git/commondir")).unwrap();
    assert_eq!(t.look("odd"), t.project("odd", None));

    // A pipe for a HEAD is not waited for.
    let fifo = std::ffi::CString::new(t.at("other/.git/HEAD")).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert_eq!(t.look("other"), t.project("other", None));
}

#[test]
fn what_is_on_a_share_or_a_device_is_not_looked_at() {
    let places: &[&str] = if cfg!(windows) {
        &[r"\\server\share\repo", r"\\?\UNC\server\share", r"\\.\pipe\x"]
    } else {
        &["/net/host/repo", "/dev/fd"]
    };
    for place in places {
        assert_eq!(look(place, None).unwrap(), Found::default(), "{place}");
    }
    assert_eq!(look("relative/folder", None).unwrap(), Found::default());
}

#[test]
fn a_look_below_a_call_that_hangs_fails_at_once() {
    let t = Tree::new();
    t.repo("repo", "main").dir("repo/src");
    // Wherever the call hangs: at the folder, at its `.git`, at a file in it.
    for stuck in ["repo", "repo/.git", "repo/.git/HEAD", "repo/.git/commondir"] {
        let (hung, free) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        std::thread::scope(|s| {
            s.spawn(|| {
                crate::files::disk::going_on(&t.path(stuck), Duration::ZERO, || {
                    hung.wait();
                    free.wait();
                })
            });
            hung.wait();
            let failed = look(&t.at("repo/src"), Some(&t.0));
            free.wait();
            assert_eq!(failed.map_err(|e| e.kind()), Err(io::ErrorKind::TimedOut), "{stuck}");
        });
        assert_eq!(t.look("repo/src"), t.project("repo", Some("main")), "{stuck}");
    }
}

#[test]
fn a_changed_head_is_seen_by_looking_at_that_file_alone() {
    let t = Tree::new();
    t.repo("repo", "main").dir("repo/src");
    let whole = Ask::Whole(t.at("repo/src"));
    let found = whole.answer(Some(&t.0)).unwrap().unwrap();
    let (at, was) = found.head.unwrap();
    assert_eq!(at, t.path("repo/.git/HEAD"));
    let again = Ask::Head(t.at("repo/src"), at, was);
    assert_eq!(again.answer(Some(&t.0)).unwrap(), None, "as it was: nothing else is read");

    t.repo("repo", "a-longer-name");
    let now = again.answer(Some(&t.0)).unwrap().unwrap();
    assert_eq!(now.project, t.project("repo", Some("a-longer-name")));

    // A HEAD that went away, and the repository with it.
    let (at, was) = now.head.unwrap();
    std::fs::remove_dir_all(t.path("repo/.git")).unwrap();
    assert_eq!(Ask::Head(t.at("repo/src"), at, was).answer(Some(&t.0)).unwrap().unwrap(), Found::default());
}

/// Stands for what the system would have to fetch: what nobody may write.
fn readonly(facts: &std::fs::Metadata) -> bool {
    facts.permissions().readonly()
}

#[test]
fn what_the_system_would_have_to_fetch_is_left_where_it_is() {
    let t = Tree::new();
    t.repo("repo", "main").dir("repo/src").worktree("wt", "repo/.git", "topic");
    let look = |rel: &str| look_as(&t.at(rel), Some(&t.0), readonly).unwrap().project;
    assert_eq!(look("repo/src"), t.project("repo", Some("main")));
    assert_eq!(look("wt").unwrap().branch.as_deref(), Some("topic"));
    // Whichever it is on the way to where the project is: the folder is in
    // none. A HEAD alone leaves the project known, on no branch, and is not
    // looked at whole again for being as it was.
    let own = "repo/.git/worktrees/w";
    let on_no_branch = |found: Option<Project>| found.map(|p| Project { branch: None, ..p });
    let (in_repo, in_tree) = (on_no_branch(look("repo/src")), on_no_branch(look("wt")));
    for (away, from, told) in [
        ("repo/src", "repo/src", None),
        ("repo/.git", "repo/src", None),
        ("repo/.git/HEAD", "repo/src", in_repo),
        ("wt/.git", "wt", None),
        (own, "wt", None),
        ("repo/.git/worktrees/w/commondir", "wt", None),
        ("repo/.git/worktrees/w/HEAD", "wt", in_tree),
        ("repo/.git", "wt", None),
    ] {
        let was = std::fs::metadata(t.path(away)).unwrap().permissions();
        let mut marked = was.clone();
        marked.set_readonly(true);
        std::fs::set_permissions(t.path(away), marked).unwrap();
        let found = look_as(&t.at(from), Some(&t.0), readonly).unwrap();
        std::fs::set_permissions(t.path(away), was).unwrap();
        assert_eq!(found.project, told, "{away}");
        if let Some((head, stamp)) = found.head {
            assert_eq!((head.as_path(), stamp), (t.path(away).as_path(), stamp_of(&head).unwrap()), "{away}");
            assert!(stamp.is_some());
        }
    }
    assert_eq!(look("wt").unwrap().branch.as_deref(), Some("topic"), "read once it is here again");
}

#[test]
fn a_marker_is_read_only_while_it_is_the_file_that_was_looked_at() {
    let t = Tree::new();
    t.file("HEAD", "ref: refs/heads/main\n").file("other", "ref: refs/heads/another-and-longer\n");
    let facts = std::fs::symlink_metadata(t.path("HEAD")).unwrap();
    assert_eq!(read_as(&t.path("HEAD"), &facts).unwrap().unwrap().0, b"ref: refs/heads/main\n");
    // Another file is there by the time it is opened.
    std::fs::rename(t.path("other"), t.path("HEAD")).unwrap();
    assert_eq!(read_as(&t.path("HEAD"), &facts).unwrap(), None);
    std::fs::remove_file(t.path("HEAD")).unwrap();
    assert_eq!(read_as(&t.path("HEAD"), &facts).unwrap(), None, "or none");
}

#[cfg(unix)]
#[test]
fn a_link_put_where_a_marker_was_is_not_read_through() {
    let t = Tree::new();
    t.file("HEAD", "ref: refs/heads/main\n").file("secret", "ref: refs/heads/evil\n");
    let facts = std::fs::symlink_metadata(t.path("HEAD")).unwrap();
    // To a file that looks the same: as long, and changed at the same time.
    let secret = std::fs::File::options().write(true).open(t.path("secret")).unwrap();
    secret.set_modified(facts.modified().unwrap()).unwrap();
    let there = secret.metadata().unwrap();
    assert_eq!((there.modified().unwrap(), there.len()), (facts.modified().unwrap(), facts.len()));
    std::fs::remove_file(t.path("HEAD")).unwrap();
    std::os::unix::fs::symlink(t.path("secret"), t.path("HEAD")).unwrap();
    assert_eq!(read_as(&t.path("HEAD"), &facts).unwrap(), None);
}

#[test]
fn a_share_is_refused_by_its_name_before_its_long_name_is_asked_for() {
    let places: &[&str] = if cfg!(windows) {
        &[r"\\server\share\LONGNA~1", r"\\?\UNC\server\share\LONGNA~1", r"\\.\pipe\LONGNA~1"]
    } else {
        &["/net/host/longna~1", "/dev/fd"]
    };
    for place in places {
        let found = named_here(place, |_| panic!("the drive was asked about {place}")).unwrap();
        assert_eq!(found, None, "{place}");
    }
    // Nor is a folder whose long name turns out to be there.
    let t = Tree::new();
    assert_eq!(named_here(&t.at(""), |_| places[0].into()).unwrap(), None);
    assert!(named_here(&t.at(""), |named| named.into()).unwrap().is_some());
}

#[test]
fn a_folder_nothing_is_known_of_keeps_the_project_of_its_own_tree_alone() {
    let at = |rest: &str| if cfg!(windows) { format!(r"C:{}", rest.replace('/', r"\")) } else { rest.to_string() };
    let project = |root: &str, worktree: Option<&str>| Project {
        root: at(root),
        branch: Some("main".into()),
        commit: None,
        worktree: worktree.map(at),
    };
    let had = project("/work/app", None);
    let unknown = |had: &Project, folder: &str| standing(Some(had), Some((&at(folder), None)));
    // In the tree it was found for: it stands until that folder is looked at.
    assert_eq!(unknown(&had, "/work/app"), Some(had.clone()));
    assert_eq!(unknown(&had, "/work/app/src/deep"), Some(had.clone()));
    // So also in a repository inside that tree, which no name tells from a
    // folder of the tree: the one around it shows until it is looked at.
    assert_eq!(unknown(&had, "/work/app/vendor/inner-repository"), Some(had.clone()));
    // Elsewhere: no project rather than the one of the folder it left.
    // (A name that goes back up is not followed to where it ends.)
    for elsewhere in ["/work/application", "/work", "/other/app", "/", "/work/app/../other", "/work/app/src/.."] {
        assert_eq!(unknown(&had, elsewhere), None, "{elsewhere}");
    }
    // A linked worktree's project is that worktree's, not its repository's.
    let linked = project("/work/app", Some("/work/app-fix"));
    assert_eq!(unknown(&linked, "/work/app-fix/src"), Some(linked.clone()));
    assert_eq!(unknown(&linked, "/work/app/src"), None);
    assert_eq!(standing(None, Some((&at("/work/app"), None))), None, "it had none");

    // A folder that was looked at says it, whatever the terminal had.
    let other = project("/other", None);
    assert_eq!(standing(Some(&had), Some((&at("/other/src"), Some(Some(&other))))), Some(other));
    assert_eq!(standing(Some(&had), Some((&at("/work/app/src"), Some(None)))), None, "in no repository");
    assert_eq!(standing(Some(&had), None), None, "in no folder");
}

fn found(root: &str, head: Option<&str>) -> Found {
    let project = Project { root: root.into(), branch: Some("main".into()), commit: None, worktree: None };
    Found { project: Some(project), head: head.map(|at| (PathBuf::from(at), None)) }
}

#[tokio::test(start_paused = true)]
async fn a_folder_is_looked_at_once_then_its_head_and_now_and_then_whole() {
    let mut projects = Projects::default();
    let start = Instant::now();
    assert_eq!(projects.known("/a"), None);
    let asks = projects.due(&["/a", "/a", "/b"], start);
    assert_eq!(asks, [Ask::Whole("/a".into()), Ask::Whole("/b".into())], "each folder once");
    assert_eq!(projects.due(&["/a", "/c"], start), [], "none while looks are out");

    let answers = vec![
        (asks[0].clone(), Answer::Found(found("/a", Some("/a/.git/HEAD")))),
        (asks[1].clone(), Answer::Found(Found::default())),
    ];
    assert_eq!(projects.took(answers, start), None);
    assert_eq!(projects.known("/a").unwrap().map(|p| p.root.as_str()), Some("/a"));
    assert_eq!(projects.known("/b"), Some(None), "looked at: in no project");

    let folders = ["/a", "/b"];
    assert_eq!(projects.due(&folders, start + HEAD_EVERY - Duration::from_millis(1)), [], "nothing is read meanwhile");
    let head = Ask::Head("/a".into(), "/a/.git/HEAD".into(), None);
    let at = start + HEAD_EVERY;
    assert_eq!(
        projects.due(&folders, at),
        std::slice::from_ref(&head),
        "its HEAD alone; a folder in no project has none"
    );
    assert_eq!(projects.took(vec![(head.clone(), Answer::Same)], at), None);
    assert!(projects.known("/a").unwrap().is_some());
    assert_eq!(projects.due(&folders, at + HEAD_EVERY), std::slice::from_ref(&head));
    projects.took(vec![(head, Answer::Same)], at + HEAD_EVERY);

    let whole = [Ask::Whole("/a".into()), Ask::Whole("/b".into())];
    assert_eq!(projects.due(&folders, start + WHOLE_EVERY), whole, "whole again, however its HEAD is");
}

#[tokio::test(start_paused = true)]
async fn a_look_that_fails_keeps_what_was_known_and_is_said_by_count_alone() {
    let mut projects = Projects::default();
    let start = Instant::now();
    let whole = || Ask::Whole("/secret/folder".into());
    assert_eq!(projects.due(&["/secret/folder"], start), [whole()]);
    let line = projects.took(vec![(whole(), Answer::Failed)], start);
    assert_eq!(line.as_deref(), Some("core: project_looks_failed count=1"));
    assert_eq!(projects.known("/secret/folder"), None, "nothing is known of it: not that it is in no project");
    assert_eq!(projects.due(&["/secret/folder"], start + AGAIN - Duration::from_millis(1)), []);
    assert_eq!(projects.due(&["/secret/folder"], start + AGAIN), [whole()], "tried again later");
    projects.took(vec![(whole(), Answer::Found(found("/secret", Some("/secret/.git/HEAD"))))], start + AGAIN);

    let head = Ask::Head("/secret/folder".into(), "/secret/.git/HEAD".into(), None);
    let at = start + AGAIN + HEAD_EVERY;
    assert_eq!(projects.due(&["/secret/folder"], at), std::slice::from_ref(&head));
    assert_eq!(projects.took(vec![(head, Answer::Failed)], at), None, "at most once a minute");
    assert!(projects.known("/secret/folder").unwrap().is_some(), "what was known stands");
    assert_eq!(projects.due(&["/secret/folder"], at + HEAD_EVERY), [], "not every other second");
    let later = start + Duration::from_secs(60);
    projects.due(&["/secret/folder"], later);
    let line = projects.took(vec![(whole(), Answer::Failed), (whole(), Answer::Failed)], later).unwrap();
    assert_eq!(line, "core: project_looks_failed count=3", "what was not said is counted");
}

#[tokio::test(start_paused = true)]
async fn a_folder_no_look_finishes_at_counts_as_in_no_project_after_a_while() {
    let mut projects = Projects::default();
    let start = Instant::now();
    let whole = || Ask::Whole("/a".into());
    let mut at = start;
    // Failed, or not reached: nothing is known for as long as whole looks are apart.
    for answer in [Answer::Failed, Answer::Unreached, Answer::Failed] {
        assert_eq!(projects.due(&["/a"], at), [whole()]);
        projects.took(vec![(whole(), answer)], at);
        assert_eq!(projects.known("/a"), None, "{:?}", at - start);
        at += AGAIN;
    }
    assert_eq!(at, start + WHOLE_EVERY);
    assert_eq!(projects.due(&["/a"], at), [whole()]);
    projects.took(vec![(whole(), Answer::Failed)], at);
    assert_eq!(projects.known("/a"), Some(None), "what a terminal had is shown for it no longer");
    // It is still tried, and known for what it is once a look is finished.
    assert_eq!(projects.due(&["/a"], at + AGAIN), [whole()]);
    projects.took(vec![(whole(), Answer::Found(found("/a", None)))], at + AGAIN);
    assert_eq!(projects.known("/a").unwrap().map(|p| p.root.as_str()), Some("/a"));
}

#[tokio::test(start_paused = true)]
async fn a_folder_not_reached_is_asked_for_again_and_one_out_of_use_forgotten() {
    let mut projects = Projects::default();
    let start = Instant::now();
    let asks = projects.due(&["/a", "/b"], start);
    let answers = vec![(asks[0].clone(), Answer::Failed), (asks[1].clone(), Answer::Unreached)];
    assert_eq!(projects.took(answers, start).as_deref(), Some("core: project_looks_failed count=1"));
    assert_eq!((projects.known("/a"), projects.known("/b")), (None, None), "nothing is known of either");
    assert_eq!(projects.due(&["/a", "/b"], start), [Ask::Whole("/b".into())], "at once");
    projects.took(vec![(Ask::Whole("/b".into()), Answer::Found(found("/b", None)))], start);
    // Not reached again, after a look of it that was finished: that stands.
    let both = [Ask::Whole("/a".into()), Ask::Whole("/b".into())];
    let start = start + WHOLE_EVERY;
    assert_eq!(projects.due(&["/a", "/b"], start), both);
    let [a, b] = both;
    projects.took(vec![(a, Answer::Found(found("/a", None))), (b, Answer::Unreached)], start);
    assert_eq!(projects.known("/b").unwrap().map(|p| p.root.as_str()), Some("/b"));

    assert!(projects.due(&["/b"], start + KEEP - Duration::from_millis(1)).iter().all(|ask| ask.folder() == "/b"));
    projects.took(Vec::new(), start);
    assert!(projects.known("/a").is_some(), "kept a while after its last terminal left");
    projects.due(&["/b"], start + KEEP);
    assert_eq!(projects.known("/a"), None);
    assert!(projects.known("/b").is_some(), "in use");
}
