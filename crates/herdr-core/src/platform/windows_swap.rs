//! Windows updates: a release's files swapped in together, and back on failure.

use super::file_identity;
use std::io;
use std::path::{Path, PathBuf};

/// The files of a release, as they sit beside herdr-core.exe.
const RELEASE: [&str; 3] = ["herdr-core.exe", r"conpty\conpty.dll", r"conpty\x64\OpenConsole.exe"];

/// Puts the release whose herdr-core.exe is `from` where `dest`'s folder
/// is. Windows won't overwrite a running file but will rename one: every
/// file is staged and checked first, then each old one is moved aside and
/// the new one moved in; any failure moves everything back. Moved-aside
/// files go on the next update. `hc.exe`, if it is a link to herdr-core.exe,
/// is linked to the new one.
pub fn swap_in(from: &Path, dest: &Path, works: impl Fn(&Path) -> bool) -> io::Result<()> {
    let dir = dest.parent().ok_or_else(|| io::Error::other("no folder"))?;
    let src = from.parent().ok_or_else(|| io::Error::other("no folder"))?;
    let _lock = retry(|| {
        std::os::windows::fs::OpenOptionsExt::share_mode(
            std::fs::OpenOptions::new().create(true).truncate(false).write(true),
            0,
        )
        .open(dir.join(".update.lock"))
    })?;
    for leftover in [dir.to_path_buf(), dir.join("conpty"), dir.join(r"conpty\x64")]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
    {
        // Only what an update named: <release file>.<old|new|failed>-<pid>-<32 hex>.
        let name = leftover.file_name().to_string_lossy().to_ascii_lowercase();
        let tagged = |rest: &str| {
            rest.split_once('-').is_some_and(|(pid, hex)| {
                !pid.is_empty()
                    && pid.bytes().all(|b| b.is_ascii_digit())
                    && hex.len() == 32
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
            })
        };
        let ours = ["herdr-core.exe", "conpty.dll", "openconsole.exe", "hc.exe"]
            .iter()
            .flat_map(|f| ["old", "new", "failed"].map(|w| format!("{f}.{w}-")))
            .any(|prefix| name.strip_prefix(&prefix).is_some_and(tagged));
        if ours {
            let _ = std::fs::remove_file(leftover.path()); // still in use: next time
        }
    }
    let tag = format!("{}-{}", std::process::id(), crate::platform::random_hex());
    let aside = |p: &Path, what: &str| PathBuf::from(format!("{}.{what}-{tag}", p.display()));
    let exe = dir.join(RELEASE[0]);
    let hc = dir.join("hc.exe");
    let linked = |a: &Path, b: &Path| matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(a), Ok(b)) if file_identity(&a) == file_identity(&b));
    let hc_ours = linked(&hc, &exe);

    // (staged, final) pairs, all staged before anything moves.
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let stage = || -> io::Result<Vec<(PathBuf, PathBuf)>> {
        let mut done = Vec::new();
        for rel in RELEASE {
            let (from, to) = (src.join(rel), dir.join(rel));
            if !from.is_file() {
                continue; // a bare exe (an app's own build): its ConPTY stays
            }
            std::fs::create_dir_all(to.parent().unwrap())?;
            std::fs::copy(&from, aside(&to, "new"))?;
            done.push((aside(&to, "new"), to));
        }
        Ok(done)
    };
    let result = (|| {
        staged = stage()?;
        if !staged.first().is_some_and(|(s, _)| works(s)) {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        if hc_ours {
            std::fs::hard_link(&staged[0].0, aside(&hc, "new"))?;
            staged.push((aside(&hc, "new"), hc.clone()));
        }
        Ok(())
    })();
    let cleanup = |staged: &[(PathBuf, PathBuf)]| staged.iter().for_each(|(s, _)| drop(std::fs::remove_file(s)));
    if let Err(e) = result {
        cleanup(&staged);
        return Err(e);
    }

    // (final, moved-aside old) for each file swapped so far.
    let mut swapped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for (new, to) in &staged {
        let old = to.exists().then(|| aside(to, "old"));
        let step = old.as_ref().map_or(Ok(()), |old| retry(|| std::fs::rename(to, old))).and_then(|_| {
            retry(|| std::fs::rename(new, to)).inspect_err(|_| {
                if let Some(old) = &old {
                    let _ = retry(|| std::fs::rename(old, to));
                }
            })
        });
        if let Err(e) = step {
            // Back as it was, with the same patience as going forward (a
            // scanner may be reading the file we just moved in). What can't
            // go back is said, and its old copy kept out of cleanup's reach.
            let mut stuck = Vec::new();
            for (to, old) in swapped.iter().rev() {
                let moved = retry(|| std::fs::rename(to, aside(to, "failed")));
                if let Some(old) = old
                    && (moved.is_err() || retry(|| std::fs::rename(old, to)).is_err())
                {
                    let keep = aside(to, "keep");
                    let _ = std::fs::rename(old, &keep);
                    stuck.push(format!("{} (the previous one is {})", to.display(), keep.display()));
                }
            }
            cleanup(&staged);
            if !stuck.is_empty() {
                return Err(io::Error::other(format!("{e}; and could not put back {}", stuck.join(", "))));
            }
            return Err(e);
        }
        swapped.push((to.clone(), old));
    }
    Ok(())
}

/// A file someone briefly holds (a scanner, an indexer): tried for 5 s.
pub(super) fn retry<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = std::time::Instant::now();
    loop {
        match op() {
            // Access denied, sharing violation.
            Err(e)
                if matches!(e.raw_os_error(), Some(5 | 32)) && start.elapsed() < std::time::Duration::from_secs(5) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            other => return other,
        }
    }
}
