//! Where a path given to `file.list`, `file.resolve` or `file.stream` leads,
//! and how a path or name that is not Unicode travels.

use super::disk::touch;
use crate::platform;
use crate::rpc::RpcError;
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};

/// A path as a caller gave it: `raw` (base64 of what the OS has) or `text`.
pub fn given(text: &str, raw: Option<&str>) -> Result<OsString, RpcError> {
    match raw {
        None => Ok(text.into()),
        Some(raw) => crate::put::decode(raw)
            .and_then(platform::name_from_raw)
            .ok_or_else(|| RpcError::invalid_params("path_raw is not a path from this machine")),
    }
}

/// `path_raw` for a path whose text would not lead back to it.
pub fn raw(path: &OsStr) -> Option<String> {
    path.to_str().is_none().then(|| crate::put::encode(&platform::raw_name(path)))
}

pub fn unsupported() -> RpcError {
    RpcError::invalid_params("not a path on this machine's own drives")
}

/// `path` from `base`, absolute; `~` is this user's home. None for what no
/// file here can be called (Windows: also shares and devices). Touches nothing.
pub fn full(base: &Path, path: &OsStr) -> Option<PathBuf> {
    match Path::new(path).strip_prefix("~") {
        Ok(rest) => platform::full_path(base, &Path::new(&platform::home()).join(rest)),
        Err(_) => platform::full_path(base, Path::new(path)),
    }
}

/// Links followed on one path: more are a loop.
const LINKS: usize = 40;

enum Step {
    Root(OsString),
    Up,
    Name(OsString),
}

/// The steps of `path`, last first.
fn steps(path: &Path) -> Vec<Step> {
    let step = |part: Component| match part {
        Component::ParentDir => Some(Step::Up),
        Component::CurDir => None,
        Component::Normal(name) => Some(Step::Name(name.into())),
        root => Some(Step::Root(root.as_os_str().into())),
    };
    path.components().rev().filter_map(step).collect()
}

/// Where an absolute `path` is once every link on it is followed, and what is
/// there. `Ok(None)` as soon as `allowed` refuses a place on the way, before
/// anything there is touched. May block.
pub fn follow(path: &Path, allowed: impl Fn(&Path) -> bool) -> std::io::Result<Option<(PathBuf, Metadata)>> {
    let look = |at: &Path| touch(at, || std::fs::symlink_metadata(platform::os_path(at)));
    let (mut left, mut at, mut facts, mut links) = (steps(path), PathBuf::new(), None, 0);
    while let Some(step) = left.pop() {
        let before = facts.take();
        match step {
            Step::Root(root) => at.push(root),
            Step::Up => {
                if before.is_some_and(|b: Metadata| !b.is_dir()) {
                    return Err(std::io::ErrorKind::NotADirectory.into());
                }
                at.pop();
            }
            Step::Name(name) => {
                at.push(name);
                if !allowed(&at) {
                    return Ok(None);
                }
                let here = look(&at)?;
                if !here.is_symlink() {
                    facts = Some(here);
                    continue;
                }
                links += 1;
                if links > LINKS {
                    return Err(std::io::Error::other("a loop of links"));
                }
                let target = touch(&at, || std::fs::read_link(platform::os_path(&at)))?;
                at.pop();
                let Some(target) = platform::full_path(&at, &target) else { return Ok(None) };
                left.extend(steps(&target));
                at = PathBuf::new();
            }
        }
    }
    if !allowed(&at) {
        return Ok(None);
    }
    let facts = match facts {
        Some(facts) => facts,
        None => look(&at)?,
    };
    Ok(Some((at, facts)))
}

/// `path` without `..`, following links as the OS does for them, and nothing
/// where `follow` gives nothing. May block.
pub fn settle(path: PathBuf, allowed: impl Fn(&Path) -> bool) -> std::io::Result<Option<PathBuf>> {
    let parts: Vec<Component> = path.components().collect();
    let Some(last) = parts.iter().rposition(|p| *p == Component::ParentDir) else {
        return Ok(Some(parts.iter().collect())); // one spelling of it
    };
    let up: PathBuf = parts[..=last].iter().collect();
    let Some((mut at, _)) = follow(&up, allowed)? else { return Ok(None) };
    at.extend(&parts[last + 1..]);
    Ok(Some(at))
}

/// A path someone asked for by itself, ready to open: `timed_out` at once if a
/// call on the way there is stuck already. May block.
pub fn reach(base: &Path, path: &OsStr) -> Result<PathBuf, RpcError> {
    let path = full(base, path).ok_or_else(unsupported)?;
    let path = settle(path, |_| true).map_err(|e| io(&e))?.ok_or_else(unsupported)?;
    let on_the_way: Vec<&Path> = path.ancestors().skip(1).collect();
    for at in on_the_way.into_iter().rev() {
        match touch(at, || std::fs::symlink_metadata(platform::os_path(at))) {
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Err(io(&e)),
            // What else is wrong there, opening it tells.
            _ => {}
        }
    }
    Ok(path)
}

/// An error without the path it was about.
pub fn io(e: &std::io::Error) -> RpcError {
    use std::io::ErrorKind::*;
    let (kind, message) = match e.kind() {
        NotFound | InvalidFilename => ("not_found", "nothing is there".into()),
        PermissionDenied => ("permission_denied", "this user may not read it".into()),
        NotADirectory => ("not_directory", "it is not a folder".into()),
        TimedOut => return super::disk::timed_out(),
        _ => ("io", format!("it could not be read (os error {})", e.raw_os_error().unwrap_or(0))),
    };
    RpcError::new(kind, message, "")
}

/// `path` from `base` as Windows reads it, in UTF-16: `.` and `..` folded,
/// `\` between the parts, no `\\?\` in front. None for shares, devices, a
/// stream beside a file (`x:y`) and `C:x`, whose start only a process has.
pub fn windows_full(base: &[u16], path: &[u16]) -> Option<Vec<u16>> {
    let slash = |c: &u16| *c == u16::from(b'\\') || *c == u16::from(b'/');
    // The drive's letter and what follows its colon.
    let drive = |p: &[u16]| -> Option<(u16, usize)> {
        let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
        let skip = if p.starts_with(&verbatim) { verbatim.len() } else { 0 };
        match p[skip..] {
            [letter, colon, ..]
                if colon == u16::from(b':') && u8::try_from(letter).is_ok_and(|l| l.is_ascii_alphabetic()) =>
            {
                Some((letter, skip + 2))
            }
            _ => None,
        }
    };
    let (letter, parts) = match drive(path) {
        Some((letter, at)) if path.get(at).is_none_or(slash) => (letter, path[at..].to_vec()),
        Some(_) => return None,
        None if path.iter().take_while(|c| slash(c)).count() >= 2 => return None,
        None => {
            let (letter, at) = drive(base).filter(|(_, at)| base.get(*at).is_none_or(slash))?;
            let mut parts = if path.first().is_some_and(slash) { Vec::new() } else { base[at..].to_vec() };
            parts.push(b'\\'.into());
            parts.extend(path);
            (letter, parts)
        }
    };
    if parts.contains(&0) || parts.contains(&b':'.into()) {
        return None;
    }
    let (dot, dots) = ([u16::from(b'.')], [u16::from(b'.'); 2]);
    let mut kept: Vec<&[u16]> = Vec::new();
    for part in parts.split(slash).filter(|p| !p.is_empty() && **p != dot) {
        if *part == dots {
            kept.pop();
        } else {
            kept.push(part);
        }
    }
    let mut out = vec![letter, b':'.into(), b'\\'.into()];
    out.extend(kept.join(&u16::from(b'\\')));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_lead_to_drives_only() {
        let full = |base: &str, path: &str| {
            let units = |s: &str| s.encode_utf16().collect::<Vec<_>>();
            windows_full(&units(base), &units(path)).map(|p| String::from_utf16(&p).unwrap())
        };
        let from = |path: &str| full(r"C:\Users\me", path);
        for (path, leads) in [
            ("src/main.rs", r"C:\Users\me\src\main.rs"),
            (r"..\you\.\a b", r"C:\Users\you\a b"),
            (r"..\..\..\..\x", r"C:\x"),
            (r"\x\", r"C:\x"),
            ("d:/a//b", r"d:\a\b"),
            ("D:", r"D:\"),
            (r"\\?\D:\deep\file.", r"D:\deep\file."),
            (".", r"C:\Users\me"),
            (r"D:\dir\NUL", r"D:\dir\NUL"),
        ] {
            assert_eq!(from(path).as_deref(), Some(leads), "{path}");
        }
        for path in [
            r"\\server\share\x",
            "//server/share/x",
            r"\/server\share",
            r"\\.\pipe\x",
            r"\\.\C:\x",
            r"\\?\UNC\server\share",
            r"\\?\GLOBALROOT\Device\x",
            r"\\?\C:x",
            "D:x",
            r"dir\f:12",
            "a\0b",
        ] {
            assert_eq!(from(path), None, "{path}");
        }
        assert_eq!(full(r"\\server\share", "x"), None, "a share stays out as the start too");
        assert_eq!(full(r"\\?\C:\w", "x").as_deref(), Some(r"C:\w\x"));
        assert_eq!(full("/home/me", "x"), None);
    }
}
