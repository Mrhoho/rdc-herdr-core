//! Windows: names are UTF-16, each drive has a root of its own, and paths go
//! to the system as `\\?\C:\…`, which takes any length and never means a
//! device (`NUL`) or drops a trailing dot.

use std::ffi::{OsStr, OsString};
use std::fs::{DirEntry, File, Metadata};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileExt, MetadataExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_TYPE_DISK, GetDriveTypeW, GetFileInformationByHandle, GetFileType,
    GetLogicalDrives,
};

/// What this OS has for a name (UTF-16LE), and a name from it.
pub fn raw_name(name: &OsStr) -> Vec<u8> {
    name.encode_wide().flat_map(u16::to_le_bytes).collect()
}

pub fn name_from_raw(raw: Vec<u8>) -> Option<OsString> {
    let (units, rest) = raw.as_chunks::<2>();
    let units: Vec<u16> = units.iter().map(|u| u16::from_le_bytes(*u)).collect();
    rest.is_empty().then(|| OsString::from_wide(&units))
}

/// `path` from `base`, absolute on a drive. None for anything else.
pub fn full_path(base: &Path, path: &Path) -> Option<PathBuf> {
    let units = |p: &Path| p.as_os_str().encode_wide().collect::<Vec<_>>();
    crate::files::windows_full(&units(base), &units(path)).map(|p| OsString::from_wide(&p).into())
}

/// `path` as this OS's calls take it.
pub fn os_path(path: &Path) -> PathBuf {
    let mut verbatim = OsString::from(r"\\?\");
    verbatim.push(path);
    verbatim.into()
}

/// The drives: there is no one root above them.
pub fn drives() -> Option<Vec<String>> {
    let there = unsafe { GetLogicalDrives() };
    Some((b'A'..=b'Z').filter(|l| there >> (l - b'A') & 1 == 1).map(|l| format!("{}:\\", char::from(l))).collect())
}

/// A path someone only typed or printed could mean something here: not a
/// share or a device, whose mere look may sign in to another machine.
pub fn is_local_text(text: &str) -> bool {
    !text.starts_with(['\\', '/']) || !text[1..].starts_with(['\\', '/'])
}

/// Not a drive letter given to another machine's share.
pub fn is_local_disk(path: &Path) -> bool {
    const REMOTE: u32 = 4; // DRIVE_REMOTE
    let drive: Vec<u16> = path.as_os_str().encode_wide().take(2).chain([b'\\'.into(), 0]).collect();
    unsafe { GetDriveTypeW(drive.as_ptr()) != REMOTE }
}

pub fn open_at_once(path: &Path) -> io::Result<File> {
    let file = File::open(path)?;
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(io::Error::other("not on a disk"));
    }
    Ok(file)
}

/// Opens what is at `path` to read. A link there is gone through: the caller
/// checks what it opened against what it looked at.
pub fn open_itself(path: &Path) -> io::Result<Option<File>> {
    open_at_once(path).map(Some)
}

pub fn read_at(file: &File, into: &mut [u8], at: u64) -> io::Result<usize> {
    file.seek_read(into, at)
}

/// Which file it is on this machine, whatever its name.
pub fn file_id(file: &File) -> io::Result<String> {
    let mut facts = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut facts) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(format!("{:x}-{:x}-{:x}", facts.dwVolumeSerialNumber, facts.nFileIndexHigh, facts.nFileIndexLow))
}

/// Its content is elsewhere: reading it makes the system fetch it.
pub fn is_offline(facts: &Metadata) -> bool {
    const AWAY: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    facts.file_attributes() & AWAY != 0
}

/// Left out of a list unless asked for: marked hidden, or a name that starts
/// with a dot.
pub fn is_hidden(entry: &DirEntry) -> bool {
    entry.file_name().encode_wide().next() == Some(b'.'.into())
        || entry.metadata().is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_travel_as_they_are_and_paths_of_any_length_open() {
        let odd = OsString::from_wide(&[0x61, 0xd800, 0x62]); // half a pair: no text
        assert_eq!(name_from_raw(raw_name(&odd)), Some(odd.clone()));
        assert_eq!(name_from_raw(vec![1]), None);
        assert!(!is_local_text(r"\\server\x") && !is_local_text("//server/x") && !is_local_text(r"\\?\C:\x"));
        assert!(is_local_disk(&std::env::temp_dir()));
        assert!(is_local_text(r"\x") && is_local_text("C:/x") && is_local_text("ä") && is_local_text("/"));
        assert!(drives().unwrap().contains(&format!("{}\\", std::env::var("SystemDrive").unwrap())));

        let top = std::env::temp_dir().join(format!("hc-files-{}", crate::platform::random_hex()));
        let deep = (0..10).fold(top.clone(), |p, _| p.join("a".repeat(60))).join(&odd);
        std::fs::create_dir_all(os_path(&deep)).unwrap();
        for name in ["plain", "dot.", "NUL", ".config"] {
            std::fs::write(os_path(&deep.join(name)), name).unwrap();
        }
        let full = full_path(&deep, Path::new("x/../dot.")).unwrap();
        let file = open_at_once(&os_path(&full)).unwrap();
        let mut bytes = [0; 9];
        assert_eq!((read_at(&file, &mut bytes, 1).unwrap(), &bytes[..3]), (3, &b"ot."[..]));
        assert_ne!(file_id(&file).unwrap(), file_id(&File::open(os_path(&deep.join("NUL"))).unwrap()).unwrap());
        let hidden = std::process::Command::new("attrib").arg("+h").arg(top.as_os_str()).status().unwrap();
        assert!(hidden.success());
        let entries = std::fs::read_dir(os_path(top.parent().unwrap())).unwrap().map(Result::unwrap);
        assert!(entries.filter(|e| e.path().ends_with(top.file_name().unwrap())).all(|e| is_hidden(&e)));
        let shown = std::fs::read_dir(os_path(&deep)).unwrap().map(Result::unwrap).filter(|e| !is_hidden(e));
        assert_eq!(shown.count(), 3);
        drop(file);
        std::fs::remove_dir_all(os_path(&top)).unwrap();
    }
}
