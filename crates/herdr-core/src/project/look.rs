//! The look at the disk: where a folder's repository is and what its HEAD
//! says. Every call may wait on a drive, so this runs on threads of its own
//! and goes through `disk::touch`: a path that hangs one call fails the next
//! at once.

use super::{Found, Project, head, line, pointer};
use crate::files::disk::{self, touch};
use crate::files::place::follow;
use crate::platform;
use std::fs::Metadata;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// More than this is no marker file.
pub(super) const MARKER_MAX: u64 = 4096;

/// A file as it was when read: changed when either differs.
pub(crate) type Stamp = (Option<SystemTime>, u64);

fn stat(path: &Path) -> io::Result<Metadata> {
    touch(path, || std::fs::symlink_metadata(platform::os_path(path)))
}

fn stamp(facts: &Metadata) -> Stamp {
    (facts.modified().ok(), facts.len())
}

/// Nothing there for this user, which is an answer; any other error is a
/// look that could not be finished.
fn absent<T>(found: io::Result<Option<T>>) -> io::Result<Option<T>> {
    use ErrorKind::{InvalidFilename, NotADirectory, NotFound, PermissionDenied};
    match found {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory | PermissionDenied | InvalidFilename) => Ok(None),
        found => found,
    }
}

/// How the file at `path` is now, if one is there.
pub(super) fn stamp_of(path: &Path) -> io::Result<Option<Stamp>> {
    Ok(absent(stat(path).map(Some))?.filter(Metadata::is_file).map(|facts| stamp(&facts)))
}

/// Whether the system would have to fetch what has these facts.
pub(super) type Away = fn(&Metadata) -> bool;

/// What a look came to that it leaves where it is.
#[derive(Debug)]
struct Left;

impl std::fmt::Display for Left {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("left where it is")
    }
}

impl std::error::Error for Left {}

/// `facts`, unless the system would have to fetch what has them.
fn kept(facts: Metadata, away: Away) -> io::Result<Metadata> {
    if away(&facts) { Err(io::Error::other(Left)) } else { Ok(facts) }
}

/// A marker file's bytes and how it was. None for anything but a small
/// regular file: a link is not followed and a pipe not waited for.
fn small(path: &Path, away: Away) -> io::Result<Option<(Vec<u8>, Stamp)>> {
    let Some(facts) = absent(stat(path).map(Some))? else { return Ok(None) };
    if !facts.is_file() || facts.len() > MARKER_MAX {
        return Ok(None);
    }
    read_as(path, &kept(facts, away)?)
}

/// The bytes at `path` if what is there is still the file that had `facts`
/// when it was looked at.
pub(super) fn read_as(path: &Path, facts: &Metadata) -> io::Result<Option<(Vec<u8>, Stamp)>> {
    // The file itself: a link put there since is not gone through (Unix).
    let Some(file) = absent(touch(path, || platform::open_itself(&platform::os_path(path))))? else {
        return Ok(None);
    };
    // Where a link is opened through, this refuses it: what was opened is
    // what was looked at, or it is not read.
    let opened = file.metadata()?;
    if !opened.is_file() || stamp(&opened) != stamp(facts) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    disk::going_on(path, disk::STUCK, || file.take(MARKER_MAX + 1).read_to_end(&mut bytes))?;
    Ok((bytes.len() as u64 <= MARKER_MAX).then_some((bytes, stamp(facts))))
}

/// The folder `text` names from `base`, its links followed as the system
/// follows them. None when it is no folder, or where a look does not go (a
/// share, a device).
fn folder(base: &Path, text: &str, away: Away) -> io::Result<Option<PathBuf>> {
    let Some(path) = platform::full_path(base, Path::new(text)) else { return Ok(None) };
    let Some((at, facts)) = absent(follow(&path, platform::is_local_disk))?.filter(|(_, facts)| facts.is_dir()) else {
        return Ok(None);
    };
    kept(facts, away).map(|_| Some(at))
}

/// The folder a terminal is in by its full name, if a look may go there.
/// Its long name is asked for (`long`, which touches the drive) only then:
/// a share or a device is refused by its name alone.
pub(super) fn named_here(named: &str, long: impl FnOnce(&str) -> String) -> io::Result<Option<PathBuf>> {
    let here =
        |named: &str| platform::full_path(Path::new(""), Path::new(named)).filter(|at| platform::is_local_disk(at));
    let Some(short) = here(named) else { return Ok(None) };
    let long = touch(&short, || Ok(long(&shown(&short))))?;
    Ok(here(&long))
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// This user's home as the system names it, links followed.
pub(crate) fn home() -> Option<PathBuf> {
    let named = platform::full_path(Path::new(""), Path::new(&platform::home()))?;
    Some(follow(&named, |_| true).ok().flatten().map_or(named, |(at, _)| at))
}

/// The project `named` is in. Looks up from it for a `.git`, and no further
/// than this user's home or the top: neither is anybody's project. An error
/// is a look that could not be finished (a drive that does not answer):
/// nothing is known then.
pub(crate) fn look(named: &str, home: Option<&Path>) -> io::Result<Found> {
    look_as(named, home, platform::is_offline)
}

/// As `look`. What `away` says the system would have to fetch is not read,
/// as a share is not: nobody asked for it, and the folder is in no project.
pub(super) fn look_as(named: &str, home: Option<&Path>, away: Away) -> io::Result<Found> {
    match look_in(named, home, away) {
        Err(e) if left(&e) => Ok(Found::default()),
        found => found,
    }
}

fn left(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Left>())
}

fn look_in(named: &str, home: Option<&Path>, away: Away) -> io::Result<Found> {
    // What is on a share or a device is not looked at.
    let Some(named) = named_here(named, platform::long_path)? else { return Ok(Found::default()) };
    let Some((start, facts)) = absent(follow(&named, platform::is_local_disk))?.filter(|(_, facts)| facts.is_dir())
    else {
        return Ok(Found::default());
    };
    // Looking into a folder that is elsewhere makes the system fetch it.
    kept(facts, away)?;
    let outside =
        |at: &Path| at.parent().is_none() || home.is_some_and(|h| platform::same_folder(&shown(at), &shown(h)));
    for at in start.ancestors() {
        if outside(at) {
            break;
        }
        let marker = at.join(".git");
        let Some(facts) = absent(stat(&marker).map(Some))? else { continue };
        let git = if kept(facts, away)?.is_dir() {
            marker
        } else {
            // A worktree's or a submodule's: the repository's folder is elsewhere.
            let read = small(&marker, away)?;
            let Some(to) = read.as_ref().and_then(|(bytes, _)| pointer(bytes)) else { continue };
            let Some(git) = folder(at, to, away)? else { continue };
            git
        };
        return repository(at, &git, &outside, away);
    }
    Ok(Found::default())
}

/// `named` from the top of the working tree at `root`, as a look goes to it,
/// with `/` between its parts. None: it is not in there.
pub(crate) fn within(named: &str, root: &str) -> io::Result<Option<String>> {
    let Some(named) = named_here(named, platform::long_path)? else { return Ok(None) };
    let Some((at, _)) = absent(follow(&named, platform::is_local_disk))? else { return Ok(None) };
    let Ok(rest) = at.strip_prefix(root) else { return Ok(None) };
    Ok(Some(rest.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/")))
}

/// The project whose working tree is `at` and whose repository folder is `git`.
fn repository(at: &Path, git: &Path, outside: &dyn Fn(&Path) -> bool, away: Away) -> io::Result<Found> {
    // A linked worktree's folder names the repository's own in `commondir`.
    let common = match small(&git.join("commondir"), away)? {
        Some((bytes, _)) => line(&bytes).map(|to| folder(git, to, away)).transpose()?.flatten(),
        None => None,
    };
    let own = shown(at);
    let (root, worktree) = match common.filter(|common| common != git) {
        Some(common) => {
            // `<main working tree>/.git`; a bare repository has no such tree.
            let inside = common.file_name().is_some_and(|name| name == ".git");
            let main = common.parent().filter(|main| inside && !outside(main));
            (main.map_or_else(|| own.clone(), shown), Some(own))
        }
        None => (own, None),
    };
    let at_head = git.join("HEAD");
    // A HEAD that is elsewhere is as one that cannot be read: the project is
    // known without it, and is told on no branch.
    let (said, was) = match small(&at_head, away) {
        Err(e) if left(&e) => (None, stamp_of(&at_head)?),
        read => read?.map_or((None, None), |(bytes, stamp)| (Some(bytes), Some(stamp))),
    };
    let (branch, commit) = said.as_deref().map_or((None, None), head);
    let project = Project { root, branch, commit, worktree };
    Ok(Found { project: Some(project), head: Some((at_head, was)) })
}
