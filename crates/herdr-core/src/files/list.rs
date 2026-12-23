//! `file.list`: a folder, a page at a time.

use super::disk::{CALL, DISK, PLACE, timed_out};
use super::place::{full, given, io, raw, settle, unsupported};
use crate::api::{FileEntry, FileListParams, FileListResult};
use crate::platform;
use crate::rpc::RpcError;
use std::cmp::Ordering;
use std::ffi::OsString;
use std::fs::{FileType, Metadata};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// Entries of one folder it looks at: past them, the list says `truncated`.
const MOST: usize = 50_000;
/// Entries a page has at most.
pub const PAGE: usize = 200;
/// Links it follows to list those to folders among the folders.
const LINKS: usize = 1000;
/// For the facts beside the names, which the list does without after it:
/// one dead mount must not hide the folder it is in.
const FACTS: Duration = Duration::from_secs(2);

/// An entry's place in the list: folders first, then by name.
struct Entry {
    folder: bool,
    link: bool,
    name: OsString,
    kind: &'static str,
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
        Some(Entry { folder: *folder == 1, link: false, name: platform::name_from_raw(name.to_vec())?, kind: "" })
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
                let by = p.to_lowercase().cmp(q.to_lowercase());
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
    let (dir, mut entries, truncated) = DISK
        .run(PLACE, CALL, move || {
            let base = PathBuf::from(crate::exec::folder(cwd.as_deref(), from_afar));
            let path = if path.is_empty() { "/".into() } else { path };
            let dir = full(&base, &path).ok_or_else(unsupported)?;
            let dir = settle(dir, |_| true).map_err(|e| io(&e))?.ok_or_else(unsupported)?;
            let (entries, truncated) = scan(&dir, hidden, MOST)?;
            Ok((dir, entries, truncated))
        })
        .await?;

    let links: Vec<usize> = (0..entries.len()).filter(|i| entries[*i].link).take(LINKS).collect();
    if !links.is_empty() {
        let paths = links.iter().map(|i| dir.join(&entries[*i].name)).collect();
        let is_folder = |path: &PathBuf| std::fs::metadata(platform::os_path(path)).is_ok_and(|m| m.is_dir());
        for (i, folder) in links.iter().zip(DISK.each(FACTS, paths, is_folder).await.unwrap_or_default()) {
            entries[*i].folder = folder.unwrap_or(false);
        }
    }
    let (page, more) = page(entries, after.as_ref(), limit);
    let next = page.last().filter(|_| more).map(Entry::key);
    let paths = page.iter().map(|e| (dir.join(&e.name), e.link)).collect();
    let facts = DISK.each(FACTS, paths, |(path, link)| look(path, *link)).await.unwrap_or_default();
    let mut entries: Vec<FileEntry> = facts.into_iter().map(Option::unwrap_or_default).collect();
    entries.resize_with(page.len(), FileEntry::default);
    for (entry, e) in entries.iter_mut().zip(&page) {
        entry.path_raw = raw(dir.join(&e.name).as_os_str());
        entry.name = e.name.to_string_lossy().into_owned();
        entry.kind = e.kind.into();
    }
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

/// Names and kinds only, at most `most` of them; whether there were more.
fn scan(dir: &Path, hidden: bool, most: usize) -> Result<(Vec<Entry>, bool), RpcError> {
    let started = Instant::now();
    let mut entries = Vec::new();
    for (i, entry) in std::fs::read_dir(platform::os_path(dir)).map_err(|e| io(&e))?.enumerate() {
        if i == most {
            return Ok((entries, true));
        }
        if started.elapsed() > CALL {
            return Err(timed_out()); // nobody waits for it any more
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if entries.is_empty() => return Err(io(&e)),
            Err(_) => return Ok((entries, true)),
        };
        if !hidden && platform::is_hidden(&entry) {
            continue;
        }
        let kind = entry.file_type().map_or("other", kind);
        entries.push(Entry { folder: kind == "dir", link: kind == "link", name: entry.file_name(), kind });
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

/// What it is beside its name, of what it leads to for a link.
fn look(path: &Path, link: bool) -> FileEntry {
    let path = platform::os_path(path);
    let facts = if link { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
    let target = match &facts {
        _ if !link => None,
        Ok(m) => Some(kind(m.file_type())),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => None,
        Err(_) => Some("broken"),
    };
    let facts = facts.ok();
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
        Entry { folder, link: false, name: name.into(), kind: if folder { "dir" } else { "file" } }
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
}
