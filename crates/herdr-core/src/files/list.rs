//! `file.list`: a folder, a page at a time.

use super::disk::{CALL, DISK, FACTS, PLACE, STUCK, going_on, timed_out, touch};
use super::place::{follow, given, io, raw, reach};
use crate::api::{FileEntry, FileListParams, FileListResult};
use crate::platform;
use crate::rpc::RpcError;
use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs::{DirEntry, FileType, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Entries of one folder it looks at: past them, the list says `truncated`.
const MOST: usize = 50_000;
/// Entries a page has at most.
pub const PAGE: usize = 200;
/// Links it follows to list those to folders among the folders.
const LINKS: usize = 1000;
/// For the facts beside the names, and for a place to look them up: the list
/// does without after it, so one dead mount does not hide the folder it is in.
const LOOK: Duration = Duration::from_secs(2);
const LOOK_PLACE: Duration = Duration::from_millis(200);

/// An entry's place in the list: folders first, then by name.
struct Entry {
    folder: bool,
    link: bool,
    name: OsString,
    kind: &'static str,
    /// What `look` found, for a link looked up before the page was chosen.
    facts: Option<Box<FileEntry>>,
}

impl Entry {
    fn order(&self, other: &Entry) -> Ordering {
        other
            .folder
            .cmp(&self.folder)
            .then_with(|| natural(&self.name.to_string_lossy(), &other.name.to_string_lossy()))
            .then_with(|| self.name.cmp(&other.name))
    }

    /// `next` of a page that ends with it.
    fn key(&self) -> String {
        let mut key = vec![u8::from(self.folder)];
        key.extend(platform::raw_name(&self.name));
        crate::put::encode(&key)
    }

    fn from_key(key: &str) -> Option<Entry> {
        let key = crate::put::decode(key)?;
        let (folder, name) = key.split_first().filter(|(folder, _)| **folder <= 1)?;
        let name = platform::name_from_raw(name.to_vec())?;
        Some(Entry { folder: *folder == 1, link: false, name, kind: "", facts: None })
    }
}

/// Names as people order them: case aside, digits by their value.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let digits = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (n, m) = (digits(a), digits(b));
        if n > 0 && m > 0 {
            let (x, y) = (a[..n].trim_start_matches('0'), b[..m].trim_start_matches('0'));
            let by = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
            if by != Ordering::Equal {
                return by;
            }
            (a, b) = (&a[n..], &b[m..]);
            continue;
        }
        let (mut x, mut y) = (a.chars(), b.chars());
        match (x.next(), y.next()) {
            (Some(p), Some(q)) => {
                let by = match p.is_ascii() && q.is_ascii() {
                    true => p.to_ascii_lowercase().cmp(&q.to_ascii_lowercase()),
                    false => p.to_lowercase().cmp(q.to_lowercase()),
                };
                if by != Ordering::Equal {
                    return by;
                }
            }
            (p, q) => return p.is_some().cmp(&q.is_some()),
        }
        (a, b) = (x.as_str(), y.as_str());
    }
}

pub fn kind(t: FileType) -> &'static str {
    match t {
        t if t.is_dir() => "dir",
        t if t.is_file() => "file",
        t if t.is_symlink() => "link",
        _ => "other",
    }
}

pub fn modified_ms(m: &Metadata) -> Option<u64> {
    Some(m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

pub async fn list(p: FileListParams, from_afar: bool) -> Result<FileListResult, RpcError> {
    let after = match &p.after {
        Some(key) => Some(
            Entry::from_key(key).ok_or_else(|| RpcError::invalid_params("after is the `next` of the page before"))?,
        ),
        None => None,
    };
    let path = given(&p.path, p.path_raw.as_deref())?;
    let limit = p.limit.unwrap_or(PAGE).clamp(1, PAGE);
    if path.is_empty()
        && let Some(drives) = platform::drives()
    {
        let drive = |name: String| FileEntry { name, kind: "dir".into(), ..FileEntry::default() };
        return Ok(FileListResult { entries: drives.into_iter().map(drive).collect(), ..Default::default() });
    }
    let (hidden, cwd) = (p.hidden, p.cwd);
    // Reading, choosing and dropping up to `MOST` entries all stay off the
    // event loop. Each page reads the folder again: nothing is kept between
    // pages that could go stale or that an open list would hold on to.
    let (dir, mut entries, links, paths, truncated) = DISK
        .run(PLACE, CALL, move || {
            let base = PathBuf::from(crate::exec::folder(cwd.as_deref(), from_afar));
            let dir = reach(&base, if path.is_empty() { "/".as_ref() } else { &path })?;
            let (entries, truncated) = scan(&dir, hidden, MOST)?;
            let links: Vec<usize> = (0..entries.len()).filter(|i| entries[*i].link).take(LINKS).collect();
            let paths: Vec<(PathBuf, bool)> = links.iter().map(|i| (dir.join(&entries[*i].name), true)).collect();
            Ok((dir, entries, links, paths, truncated))
        })
        .await?;
    let targets = look_up(paths).await;
    let (dir, mut page, next, lookups, paths) = DISK
        .run(PLACE, CALL, move || {
            for (i, facts) in links.into_iter().zip(targets) {
                entries[i].folder = facts.as_ref().is_some_and(|f| f.target.as_deref() == Some("dir"));
                entries[i].facts = facts.map(Box::new);
            }
            let (page, more) = page(entries, after.as_ref(), limit);
            let next = page.last().filter(|_| more).map(Entry::key);
            let lookups: Vec<usize> = (0..page.len()).filter(|i| page[*i].facts.is_none()).collect();
            let paths: Vec<_> = lookups.iter().map(|i| (dir.join(&page[*i].name), page[*i].link)).collect();
            Ok((dir, page, next, lookups, paths))
        })
        .await?;
    for (i, facts) in lookups.into_iter().zip(look_up(paths).await) {
        page[i].facts = facts.map(Box::new);
    }
    let entries = page
        .into_iter()
        .map(|e| FileEntry {
            path_raw: raw(dir.join(&e.name).as_os_str()),
            name: e.name.to_string_lossy().into_owned(),
            kind: e.kind.into(),
            ..e.facts.map(|facts| *facts).unwrap_or_default()
        })
        .collect();
    // A drive's folder is the list of drives.
    let parent = dir.parent().or(platform::drives().is_some().then_some(Path::new("")));
    Ok(FileListResult {
        path: dir.to_string_lossy().into_owned(),
        path_raw: raw(dir.as_os_str()),
        parent: parent.map(|p| p.to_string_lossy().into_owned()),
        parent_raw: parent.and_then(|p| raw(p.as_os_str())),
        separator: std::path::MAIN_SEPARATOR.into(),
        entries,
        next,
        truncated,
    })
}

/// What `look` finds at each path, as far as there is time and a place.
async fn look_up(paths: Vec<(PathBuf, bool)>) -> Vec<Option<FileEntry>> {
    if paths.is_empty() {
        return Vec::new();
    }
    FACTS.each(LOOK_PLACE, LOOK, paths, |(path, link)| look(path, *link)).await.unwrap_or_default()
}

/// Names and kinds only, at most `most` of them; whether there were more.
fn scan(dir: &Path, hidden: bool, most: usize) -> Result<(Vec<Entry>, bool), RpcError> {
    let folder = touch(dir, || std::fs::read_dir(platform::os_path(dir))).map_err(|e| io(&e))?;
    gather(dir, folder, hidden, most)
}

/// `scan` once `dir` is open: any step of `folder` may hang as well.
fn gather(
    dir: &Path,
    mut folder: impl Iterator<Item = std::io::Result<DirEntry>>,
    hidden: bool,
    most: usize,
) -> Result<(Vec<Entry>, bool), RpcError> {
    let started = Instant::now();
    let mut entries = Vec::new();
    // Kind and hidden flag are a look at the entry on some disks.
    let mut step = || {
        going_on(dir, STUCK, || {
            let entry = folder.next()?;
            Some(entry.map(|e| {
                let kind = e.file_type().map_or("other", kind);
                (kind, hidden || !platform::is_hidden(&e), e.file_name())
            }))
        })
    };
    let mut i = 0;
    while let Some(entry) = step() {
        if i == most {
            return Ok((entries, true));
        }
        if started.elapsed() > CALL {
            return Err(timed_out()); // nobody waits for it any more
        }
        i += 1;
        let (kind, shown, name) = match entry {
            Ok(entry) => entry,
            Err(e) if entries.is_empty() => return Err(io(&e)),
            Err(_) => return Ok((entries, true)),
        };
        if shown {
            entries.push(Entry { folder: kind == "dir", link: kind == "link", name, kind, facts: None });
        }
    }
    Ok((entries, false))
}

/// The `limit` entries that follow `after`, in order; whether more follow.
fn page(mut entries: Vec<Entry>, after: Option<&Entry>, limit: usize) -> (Vec<Entry>, bool) {
    if let Some(after) = after {
        entries.retain(|e| e.order(after) == Ordering::Greater);
    }
    let more = entries.len() > limit;
    if more {
        entries.select_nth_unstable_by(limit, Entry::order);
        entries.truncate(limit);
    }
    entries.sort_unstable_by(Entry::order);
    (entries, more)
}

/// What it is beside its name, of what it leads to for a link. A link that
/// leads off this machine's own disks is not followed.
fn look(path: &Path, link: bool) -> FileEntry {
    let (target, facts) = if link {
        match follow(path, platform::is_local_disk) {
            Ok(Some((_, facts))) => (Some(kind(facts.file_type())), Some(facts)),
            Ok(None) => (None, None),
            Err(e) if matches!(e.kind(), ErrorKind::PermissionDenied | ErrorKind::TimedOut) => (None, None),
            Err(_) => (Some("broken"), None),
        }
    } else {
        (None, touch(path, || std::fs::symlink_metadata(platform::os_path(path))).ok())
    };
    FileEntry {
        target: target.map(String::from),
        size: facts.as_ref().filter(|m| m.is_file()).map(Metadata::len),
        modified_ms: facts.as_ref().and_then(modified_ms),
        offline: facts.as_ref().is_some_and(platform::is_offline),
        ..FileEntry::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, folder: bool) -> Entry {
        Entry { folder, link: false, name: name.into(), kind: if folder { "dir" } else { "file" }, facts: None }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.name.to_str().unwrap()).collect()
    }

    #[test]
    fn names_are_in_the_order_people_expect() {
        let mut all: Vec<Entry> =
            ["b", "a10", "a2", "A3", "a02", "Ä", "a", "a2b", "10", "9"].map(|n| entry(n, false)).into();
        all.push(entry("z", true));
        let (sorted, more) = page(all, None, 100);
        assert_eq!(names(&sorted), ["z", "9", "10", "a", "a02", "a2", "a2b", "A3", "a10", "b", "Ä"]);
        assert!(!more);
    }

    #[test]
    fn pages_neither_repeat_nor_skip_what_stays_while_others_come_and_go() {
        let mut there: Vec<String> = (0..500).map(|i| format!("f{i}")).collect();
        let stays: Vec<String> = there.iter().filter(|n| !n.ends_with('7')).cloned().collect();
        let mut seen = Vec::new();
        let mut after: Option<Entry> = None;
        loop {
            // In no order, as folders are read.
            let entries = there.iter().rev().map(|n| entry(n, false)).collect();
            let (got, more) = page(entries, after.as_ref(), 37);
            seen.extend(names(&got).iter().map(|n| n.to_string()));
            if !more {
                break;
            }
            let last = got.last().unwrap();
            // Its last entry goes, and names come on both sides.
            there.retain(|n| !(n.ends_with('7') || *n == last.name.to_str().unwrap()) || seen.len() % 2 == 0);
            there.extend([format!("e{}", seen.len()), format!("g{}", seen.len())]);
            after = Entry::from_key(&last.key());
        }
        let kept: Vec<&String> = seen.iter().filter(|n| stays.contains(n)).collect();
        assert_eq!(kept.len(), stays.len());
        let mut once = seen.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), seen.len(), "none twice");
        assert!(Entry::from_key("").is_none() && Entry::from_key("!").is_none() && Entry::from_key("Bw").is_none());
    }

    #[test]
    fn a_huge_folder_is_read_up_to_a_limit() {
        let dir = std::env::temp_dir().join(format!("hc-list-{}", platform::random_hex()));
        std::fs::create_dir(&dir).unwrap();
        for i in 0..20 {
            std::fs::write(dir.join(i.to_string()), "").unwrap();
        }
        let (some, truncated) = scan(&dir, true, 10).unwrap();
        assert!(some.len() == 10 && truncated);
        let (all, truncated) = scan(&dir, true, 20).unwrap();
        assert!(all.len() == 20 && !truncated);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_that_hangs_part_way_is_not_read_again_until_it_goes_on() {
        let dir = std::env::temp_dir().join(format!("hc-list-{}", platform::random_hex()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("f"), "").unwrap();
        let (free, held) = std::sync::mpsc::channel::<()>();
        let at = dir.clone();
        let hung = std::thread::spawn(move || {
            let rest = std::iter::from_fn(move || {
                let _ = held.recv();
                None
            });
            gather(&at, std::fs::read_dir(&at).unwrap().chain(rest), true, 10).unwrap().0.len()
        });
        std::thread::sleep(STUCK + Duration::from_millis(200));
        assert_eq!(scan(&dir, true, 10).err().unwrap().kind, "timed_out");
        drop(free);
        assert_eq!(hung.join().unwrap(), 1);
        assert_eq!(scan(&dir, true, 10).unwrap().0.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every place for facts taken by calls that hang: names still come.
    #[tokio::test]
    async fn a_drive_that_hangs_costs_other_folders_only_their_facts() {
        let dir = std::env::temp_dir().join(format!("hc-list-{}", platform::random_hex()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("f"), "four").unwrap();
        let mut free = Vec::new();
        while let Ok(_hung) = {
            let (hold, held) = std::sync::mpsc::channel::<()>();
            free.push(hold);
            let held = std::sync::Mutex::new(held);
            FACTS.each(LOOK_PLACE, LOOK_PLACE, vec![()], move |()| held.lock().unwrap().recv().is_ok()).await
        } {}
        let ask = |path: &Path| FileListParams {
            path: path.to_str().unwrap().into(),
            path_raw: None,
            cwd: None,
            hidden: false,
            after: None,
            limit: None,
        };
        let r = list(ask(&dir), false).await.unwrap();
        assert_eq!((r.entries[0].name.as_str(), r.entries[0].kind.as_str(), r.entries[0].size), ("f", "file", None));
        drop(free);
        let found = async || list(ask(&dir), false).await.unwrap().entries[0].size;
        for _ in 0..50 {
            if found().await.is_some() {
                break;
            }
        }
        assert_eq!(found().await, Some(4));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
