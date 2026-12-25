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

/// A marker file's bytes and how it was. None for anything but a small
/// regular file: a link is not followed, a pipe not waited for.
fn small(path: &Path) -> io::Result<Option<(Vec<u8>, Stamp)>> {
    let Some(facts) = absent(stat(path).map(Some))? else { return Ok(None) };
    if !facts.is_file() || facts.len() > MARKER_MAX {
        return Ok(None);
    }
    let Some(file) = absent(touch(path, || platform::open_at_once(&platform::os_path(path))).map(Some))? else {
        return Ok(None);
    };
    // What was opened is what was looked at, or it is not read.
    let opened = file.metadata()?;
    if !opened.is_file() || stamp(&opened) != stamp(&facts) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    disk::going_on(path, disk::STUCK, || file.take(MARKER_MAX + 1).read_to_end(&mut bytes))?;
    Ok((bytes.len() as u64 <= MARKER_MAX).then_some((bytes, stamp(&facts))))
}

/// The folder `text` names from `base`, its links followed as the system
/// follows them. None when it is no folder, or where a look does not go (a
/// share, a device).
fn folder(base: &Path, text: &str) -> io::Result<Option<PathBuf>> {
    let Some(path) = platform::full_path(base, Path::new(text)) else { return Ok(None) };
    Ok(absent(follow(&path, platform::is_local_disk))?.filter(|(_, facts)| facts.is_dir()).map(|(at, _)| at))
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
    // What is on a share or a device is not looked at.
    let Some(named) = platform::full_path(Path::new(""), Path::new(&platform::long_path(named))) else {
        return Ok(Found::default());
    };
    let Some((start, _)) = absent(follow(&named, platform::is_local_disk))?.filter(|(_, facts)| facts.is_dir()) else {
        return Ok(Found::default());
    };
    let outside =
        |at: &Path| at.parent().is_none() || home.is_some_and(|h| platform::same_folder(&shown(at), &shown(h)));
    for at in start.ancestors() {
        if outside(at) {
            break;
        }
        let marker = at.join(".git");
        let Some(facts) = absent(stat(&marker).map(Some))? else { continue };
        let git = if facts.is_dir() {
            Some(marker)
        } else if facts.is_file() {
            // A worktree's or a submodule's: the repository's folder is elsewhere.
            match small(&marker)?.as_ref().and_then(|(bytes, _)| pointer(bytes)) {
                Some(to) => folder(at, to)?,
                None => None,
            }
        } else {
            None // a link is not followed
        };
        if let Some(git) = git {
            return repository(at, &git, &outside);
        }
    }
    Ok(Found::default())
}

/// The project whose working tree is `at` and whose repository folder is `git`.
fn repository(at: &Path, git: &Path, outside: &dyn Fn(&Path) -> bool) -> io::Result<Found> {
    // A linked worktree's folder names the repository's own in `commondir`.
    let common = match small(&git.join("commondir"))? {
        Some((bytes, _)) => line(&bytes).map(|to| folder(git, to)).transpose()?.flatten(),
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
    let read = small(&at_head)?;
    let (branch, commit) = read.as_ref().map_or((None, None), |(bytes, _)| head(bytes));
    let project = Project { root, branch, commit, worktree };
    Ok(Found { project: Some(project), head: Some((at_head, read.map(|(_, stamp)| stamp))) })
}
