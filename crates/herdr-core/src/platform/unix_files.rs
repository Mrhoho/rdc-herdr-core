//! Linux and macOS: names are bytes, and the root holds everything.

use std::ffi::{OsStr, OsString};
use std::fs::{DirEntry, File, Metadata};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

/// What this OS has for a name, and a name from it.
pub fn raw_name(name: &OsStr) -> Vec<u8> {
    name.as_bytes().to_vec()
}

pub fn name_from_raw(raw: Vec<u8>) -> Option<OsString> {
    Some(OsString::from_vec(raw))
}

/// `path` from `base`, absolute, `..` kept (it follows links). None: no path.
pub fn full_path(base: &Path, path: &Path) -> Option<PathBuf> {
    let full = base.join(path);
    (full.is_absolute() && !full.as_os_str().as_bytes().contains(&0)).then_some(full)
}

/// `path` as this OS's calls take it.
pub fn os_path(path: &Path) -> PathBuf {
    path.into()
}

/// The drives, where they are not below one root (Windows).
pub fn drives() -> Option<Vec<String>> {
    None
}

/// A path someone only typed or printed could mean something here (Windows:
/// not a share or a device).
pub fn is_local_text(_text: &str) -> bool {
    true
}

/// Not below where a mere look mounts a drive, asks another machine or meets
/// a device.
pub fn is_local_disk(path: &Path) -> bool {
    let mut parts = path.components().filter_map(|c| match c {
        Component::Normal(name) => Some(name.as_bytes()),
        _ => None,
    });
    if cfg!(target_os = "macos") {
        // The same folders by their name on the data volume.
        let data: [&[u8]; 3] = [b"System", b"Volumes", b"Data"];
        if parts.clone().take(3).map(<[u8]>::to_ascii_lowercase).eq(data.map(<[u8]>::to_ascii_lowercase)) {
            parts.nth(2);
        }
        let Some(top) = parts.next() else { return true };
        // /home is the automounter's there.
        !["net", "network", "home", "dev", ".vol"].iter().any(|n| top.eq_ignore_ascii_case(n.as_bytes()))
    } else {
        !parts.next().is_some_and(|top| [&b"net"[..], b"dev", b"proc", b"sys"].contains(&top))
    }
}

/// Opens it to read without waiting for anyone, as opening a pipe would.
pub fn open_at_once(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY).open(path)
}

/// Opens what is at `path` itself to read, waiting for no one. None: a link
/// is there, and it is not gone through.
pub fn open_itself(path: &Path) -> io::Result<Option<File>> {
    let flags = libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW;
    match std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        opened => opened.map(Some),
    }
}

pub fn read_at(file: &File, into: &mut [u8], at: u64) -> io::Result<usize> {
    file.read_at(into, at)
}

/// Which file it is on this machine, whatever its name.
pub fn file_id(file: &File) -> io::Result<String> {
    let m = file.metadata()?;
    Ok(format!("{:x}-{:x}", m.dev(), m.ino()))
}

/// Its content is elsewhere: reading it makes the system fetch it.
pub fn is_offline(facts: &Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        facts.st_flags() & SF_DATALESS != 0
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = facts;
        false
    }
}

/// Left out of a list unless asked for: a name that starts with a dot. Not
/// macOS's hidden flag: it hides /usr and ~/Library, which people at a
/// terminal look for.
pub fn is_hidden(entry: &DirEntry) -> bool {
    entry.file_name().as_bytes().starts_with(b".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_stays_on_this_machines_disks() {
        for path in ["/", "/usr/net", "/Users/me/dev/x", "/srv/proc", "/Volumes/x"] {
            assert!(is_local_disk(Path::new(path)), "{path}");
        }
        for path in ["/net/host/x", "/dev/tty", "/net", "//net/x"] {
            assert!(!is_local_disk(Path::new(path)), "{path}");
        }
        let own: &[&str] = if cfg!(target_os = "macos") {
            &["/home/me", "/Network/x", "/NET/x", "/System/Volumes/Data/home/me", "/.vol/1/2"]
        } else {
            &["/proc/self/root/net/x", "/sys/x"]
        };
        for path in own {
            assert!(!is_local_disk(Path::new(path)), "{path}");
        }
    }
}
