//! `file.resolve`: which of the texts a terminal shows are files here.
//!
//! Anyone can make a line appear on a screen, so a candidate is only looked
//! at, never opened, and one whose mere look could reach another machine or a
//! device, by its own words or by a link on its way, is not even that: it is
//! `missing`.

use super::disk::{CALL, LOOKUPS, PLACE};
use super::list::kind;
use super::place::{follow, full, raw, settle};
use crate::api::{FileFound, FileResolveParams, FileResolveResult};
use crate::platform;
use crate::rpc::RpcError;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Candidates one call takes, and how long one may be.
const MOST: usize = 64;
const LONGEST: usize = 4096;

/// Where a terminal's relative paths may start.
pub struct Terminal {
    /// Its foreground program's folder, now or as last known.
    pub cwd: String,
    /// That program, if it is there now.
    pub front: Option<i32>,
    /// The program it was started with (its shell, as a rule), if it still runs.
    pub pid: Option<u32>,
}

pub async fn resolve(
    p: FileResolveParams,
    terminal: Option<Terminal>,
    from_afar: bool,
) -> Result<FileResolveResult, RpcError> {
    if p.candidates.len() > MOST {
        return Err(RpcError::invalid_params(format!("at most {MOST} candidates")));
    }
    // Reading a process or this one's folder can wait on a drive too.
    let cwd = p.cwd;
    let bases = LOOKUPS
        .run(PLACE, CALL, move || {
            let Some(t) = terminal else { return Ok(vec![crate::exec::folder(cwd.as_deref(), from_afar).into()]) };
            // Kept as text: read again when that lost some of its name.
            let front = t.front.filter(|_| t.cwd.contains('\u{fffd}')).and_then(crate::foreground::folder);
            let mut bases = vec![front.unwrap_or_else(|| t.cwd.into())];
            let shell = t.pid.and_then(|pid| crate::foreground::folder(pid as i32));
            bases.extend(shell.filter(|s| !s.as_os_str().is_empty() && *s != bases[0]));
            Ok(bases)
        })
        .await?;
    let folders = bases.iter().map(|b: &PathBuf| b.to_string_lossy().into_owned()).collect();
    let look = move |text: &String| find(&bases, text);
    let found = LOOKUPS.each(PLACE, CALL, p.candidates, look).await?;
    let found = found.into_iter().map(|f| f.unwrap_or_else(|| not("timed_out"))).collect();
    Ok(FileResolveResult { folders, found })
}

fn not(status: &str) -> FileFound {
    FileFound { status: status.into(), ..FileFound::default() }
}

/// `text` from the first of `bases` where it is something.
fn find(bases: &[PathBuf], text: &str) -> FileFound {
    let mut answer = "missing";
    if text.is_empty() || text.len() > LONGEST || !platform::is_local_text(text) {
        return not("missing");
    }
    for base in bases {
        match look(base, text) {
            Ok(Some(found)) => return found,
            Ok(None) => {}
            Err(e) => match e.kind() {
                ErrorKind::PermissionDenied => answer = "denied",
                ErrorKind::TimedOut => answer = "timed_out",
                _ => {}
            },
        }
    }
    not(answer)
}

fn look(base: &Path, text: &str) -> std::io::Result<Option<FileFound>> {
    let Some(path) = full(base, text.as_ref()) else { return Ok(None) };
    let Some(path) = settle(path, platform::is_local_disk)? else { return Ok(None) };
    let Some((_, facts)) = follow(&path, platform::is_local_disk)? else { return Ok(None) };
    Ok(Some(FileFound {
        status: "found".into(),
        path_raw: raw(path.as_os_str()),
        path: Some(path.to_string_lossy().into_owned()),
        kind: Some(kind(facts.file_type()).into()),
        size: facts.is_file().then_some(facts.len()),
        offline: platform::is_offline(&facts),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_looked_for_in_each_folder_in_turn() {
        let root = std::env::temp_dir().join(format!("hc-resolve-{}", platform::random_hex()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(a.join("only a")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("both"), "a").unwrap();
        std::fs::write(b.join("both"), "bb").unwrap();
        std::fs::write(b.join("only"), "bbb").unwrap();
        let bases = [a.clone(), b.clone()];
        let at = |text: &str| {
            let f = find(&bases, text);
            (f.status, f.path.map(PathBuf::from), f.size)
        };
        assert_eq!(at("both"), ("found".into(), Some(a.join("both")), Some(1)));
        assert_eq!(at("./only"), ("found".into(), Some(b.join("only")), Some(3)));
        assert_eq!(at("only a"), ("found".into(), Some(a.join("only a")), None));
        let abs = b.join("only").display().to_string();
        assert_eq!(at(&abs), ("found".into(), Some(b.join("only")), Some(3)));
        for text in ["", "none", "both/x", "a\0b", &"x".repeat(LONGEST + 1), &"x/".repeat(1000)] {
            assert_eq!(at(text), ("missing".into(), None, None), "{text:?}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_where_a_look_may_not_go_is_not_followed_there() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("hc-resolve-{}", platform::random_hex()));
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("dir/file"), "x").unwrap();
        for (to, link) in [("/dev", "docs"), ("/dev/null", "readme"), ("/", "top"), ("dir", "in"), ("in", "in in")] {
            symlink(to, root.join(link)).unwrap();
        }
        symlink("round", root.join("round")).unwrap();
        // A link on the way, before a `..` and through another link.
        symlink("docs", root.join("twice")).unwrap();
        let at = |text: &str| find(std::slice::from_ref(&root), text).status;
        for text in [
            "docs",
            "docs/null",
            "readme",
            "top/dev/null",
            "twice/null",
            "in/../readme",
            "docs/../dev/null",
            "docs/../usr",
            "round",
        ] {
            assert_eq!(at(text), "missing", "{text}");
        }
        for text in ["in/file", "in in/file", "top", "in/../dir"] {
            assert_eq!(at(text), "found", "{text}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
