//! `file.resolve`: which of the texts a terminal shows are files here.
//!
//! Anyone can make a line appear on a screen, so a candidate is only looked
//! at, never opened, and one whose mere look could reach another machine or a
//! device is not even that: it is `missing`.

use super::disk::{CALL, DISK};
use super::list::kind;
use super::place::{full, settle};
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
    let folders = DISK
        .run(super::disk::PLACE, CALL, move || {
            let Some(t) = terminal else { return Ok(vec![crate::exec::folder(cwd.as_deref(), from_afar)]) };
            let shell = t.pid.and_then(|pid| crate::foreground::about(pid as i32)).map(|f| f.cwd);
            let mut folders = vec![t.cwd];
            folders.extend(shell.filter(|s| !s.is_empty() && *s != folders[0]));
            Ok(folders)
        })
        .await?;
    let bases: Vec<PathBuf> = folders.iter().map(PathBuf::from).collect();
    let look = move |text: &String| find(&bases, text);
    let found = DISK.each(CALL, p.candidates, look).await?;
    let found = found.into_iter().map(|f| f.unwrap_or_else(|| not("timed_out"))).collect();
    Ok(FileResolveResult { folders, found })
}

fn not(status: &str) -> FileFound {
    FileFound { status: status.into(), ..FileFound::default() }
}

/// `text` from the first of `bases` where it is something.
fn find(bases: &[PathBuf], text: &str) -> FileFound {
    let mut denied = false;
    if text.is_empty() || text.len() > LONGEST || !platform::is_local_text(text) {
        return not("missing");
    }
    for base in bases {
        match look(base, text) {
            Ok(Some(found)) => return found,
            Ok(None) => {}
            Err(e) => denied |= e.kind() == ErrorKind::PermissionDenied,
        }
    }
    not(if denied { "denied" } else { "missing" })
}

fn look(base: &Path, text: &str) -> std::io::Result<Option<FileFound>> {
    let Some(path) = full(base, text.as_ref()) else { return Ok(None) };
    let Some(path) = settle(path, platform::is_local_disk)? else { return Ok(None) };
    let facts = std::fs::metadata(platform::os_path(&path))?;
    Ok(Some(FileFound {
        status: "found".into(),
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
}
