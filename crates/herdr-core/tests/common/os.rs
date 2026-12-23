//! What tests need that each OS does its own way: scratch folders, a
//! cleared environment a program still runs in, programs under another
//! name, killing one. On Windows the Unix tools tests script with (`sh`,
//! `sleep`, `cat`, `printf`) come from Git for Windows.
#![allow(dead_code)] // Each test binary uses part of it.
use std::path::{Path, PathBuf};
use std::process::Command;

/// A new scratch folder name `<prefix>-<hex>`: /var/tmp on Unix (short
/// socket paths), the temp folder on Windows.
pub fn scratch(prefix: &str) -> PathBuf {
    let name = format!("{prefix}-{}", &herdr_core::platform::random_hex()[..12]);
    #[cfg(unix)]
    return PathBuf::from("/var/tmp").join(name);
    #[cfg(windows)]
    return std::env::temp_dir().join(name);
}

/// The socket an upstream test core of `root` listens on (Windows: a pipe
/// named for the root, set as `HC_SOCKET`: pipe names are machine-wide).
pub fn upstream_socket(root: &Path) -> PathBuf {
    #[cfg(unix)]
    return root.join("run/herdr-core/test.sock");
    #[cfg(windows)]
    return PathBuf::from(format!(r"\\.\pipe\{}.sock", root.file_name().unwrap().to_str().unwrap()));
}

/// The socket the core of `root` listens on in this build.
#[allow(dead_code)] // Only `Session` asks.
pub fn core_socket(root: &Path) -> PathBuf {
    #[cfg(not(feature = "nearshell-test"))]
    return upstream_socket(root);
    #[cfg(all(feature = "nearshell-test", not(feature = "managed")))]
    return herdr_core::paths::test_socket(root).unwrap();
    #[cfg(feature = "managed-test")]
    return root.join("run/c.sock");
}

/// The PATH of a cleared environment.
pub fn path() -> String {
    #[cfg(unix)]
    return "/usr/bin:/bin".into();
    #[cfg(windows)]
    {
        let system = system_root();
        let mut dirs = vec![system.join("System32"), system.clone(), system.join(r"System32\WindowsPowerShell\v1.0")];
        dirs.push(unix_tools());
        std::env::join_paths(dirs).unwrap().into_string().unwrap()
    }
}

/// A cleared environment, with `PATH` set and (Windows) what any program
/// there needs to start.
pub fn clear_env(cmd: &mut Command) -> &mut Command {
    cmd.env_clear().env("PATH", path());
    #[cfg(windows)]
    for key in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "TEMP", "TMP", "USERNAME", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

/// The same, as the JSON environment a guardian's cleanup runs with.
pub fn env_json(more: serde_json::Value) -> serde_json::Value {
    let mut env = serde_json::json!({"PATH": path()});
    #[cfg(windows)]
    for key in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "TEMP", "TMP", "USERNAME", "USERPROFILE"] {
        if let Ok(value) = std::env::var(key) {
            env[key] = value.into();
        }
    }
    for (k, v) in more.as_object().into_iter().flatten() {
        env[k] = v.clone();
    }
    env
}

/// A path as a `sh` script writes it (Git's sh takes `C:/x/y`).
pub fn sh_path(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) { path.replace('\\', "/") } else { path }
}

/// An executable's file name (`.exe` on Windows).
pub fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.into() }
}

/// `dir/<name>`: a process the OS names `name` that runs `to` (a Unix path
/// such as `/bin/sh`; Windows: that tool of Git's). Unix links to it;
/// Windows copies it, for Windows names a process by its file.
pub fn named(dir: &Path, name: &str, to: &str) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(exe(name));
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, &path).unwrap();
    #[cfg(windows)]
    {
        let tool = Path::new(to).file_name().unwrap().to_str().unwrap();
        std::fs::copy(unix_tools().join(exe(tool)), &path).unwrap();
    }
    sh_path(&path)
}

/// Ends a process at once (SIGKILL; Windows: TerminateProcess).
pub fn kill(pid: i64) {
    #[cfg(unix)]
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    #[cfg(windows)]
    {
        let out = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

#[cfg(windows)]
fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), PathBuf::from)
}

/// Git for Windows' `usr\bin` (`sh`, `sleep`, `cat`, …): `HC_TEST_UNIX_TOOLS`,
/// else found from the `sh` on PATH.
#[cfg(windows)]
pub fn unix_tools() -> PathBuf {
    if let Some(dir) = std::env::var_os("HC_TEST_UNIX_TOOLS") {
        return dir.into();
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        if !dir.join("sh.exe").is_file() {
            continue;
        }
        // Git\bin\sh.exe only starts Git\usr\bin\sh.exe: the tools live there.
        let usr = dir.parent().map(|git| git.join(r"usr\bin"));
        return usr.filter(|usr| usr.join("sleep.exe").is_file()).unwrap_or(dir);
    }
    let git = PathBuf::from(r"C:\Program Files\Git\usr\bin");
    assert!(git.join("sh.exe").is_file(), "these tests need Git for Windows' sh (or HC_TEST_UNIX_TOOLS)");
    git
}
