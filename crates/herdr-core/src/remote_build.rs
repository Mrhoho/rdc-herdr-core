//! The remote build (nearshell without managed): which HC_* fields its core and
//! programs may carry, and how a program finds this core's own nhc. The user's
//! hc may export HC_SESSION in a login profile, and a caller's env may come
//! along unchecked; neither may steer this core or leak into its terminals.
//! Decisions only: callers apply them.

use crate::rpc::RpcError;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// A field this core did not set for itself (HC_RUNTIME marks its own processes).
pub fn foreign(key: &OsStr) -> bool {
    key.as_encoded_bytes().starts_with(b"HC_") && key != crate::sweep::RUNTIME
}

/// What a starting core or holder must not inherit: every foreign HC_* field it
/// would get, and the address fields always, so that one in the user manager's
/// environment is unset for a service too.
pub fn launch_removals(keys: impl IntoIterator<Item = OsString>) -> BTreeSet<OsString> {
    let mut removed: BTreeSet<OsString> = keys.into_iter().filter(|k| foreign(k)).collect();
    removed.extend(["HC_SESSION", "HC_SOCKET"].map(OsString::from));
    removed
}

/// A program's base or per-call environment, before terminal identity is added.
pub fn without_hc(env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.into_iter().filter(|(k, _)| !k.starts_with("HC_")).collect()
}

/// After every merge: `NEARSHELL_HC` names this core's nhc and its folder comes
/// first on PATH, once. Only programs get this; the core's own environment
/// (saved across restarts) never does.
pub fn add_entry(env: &mut BTreeMap<String, String>, root: &Path) {
    add_entry_on(env, root, cfg!(windows));
}

/// Windows names it `Path` (any case is the same variable), separates with
/// `;`, compares folders without case and has no default folders to add.
fn add_entry_on(env: &mut BTreeMap<String, String>, root: &Path, windows: bool) {
    let bin = root.join("bin");
    let nhc = bin.join(if windows { "nhc.exe" } else { "nhc" });
    env.insert("NEARSHELL_HC".into(), nhc.display().to_string());
    let bin = bin.display().to_string();
    if !windows {
        let rest = env.get("PATH").map(|path| path.split(':').filter(|dir| *dir != bin).collect::<Vec<_>>().join(":"));
        let path = match rest.filter(|rest| !rest.is_empty()) {
            Some(rest) => format!("{bin}:{rest}"),
            None => format!("{bin}:/usr/local/bin:/usr/bin:/bin"),
        };
        env.insert("PATH".into(), path);
        return;
    }
    let keys: Vec<String> = env.keys().filter(|k| k.eq_ignore_ascii_case("PATH")).cloned().collect();
    let mut dirs = vec![bin];
    for key in keys {
        let value = env.remove(&key).unwrap_or_default();
        for dir in value.split(';').filter(|d| !d.is_empty()) {
            if !dirs.iter().any(|seen| seen.eq_ignore_ascii_case(dir)) {
                dirs.push(dir.to_string());
            }
        }
    }
    env.insert("Path".into(), dirs.join(";"));
}

/// The ConPTY a Windows build ships beside nhc.exe, by SHA-256: the files
/// `scripts/fetch-conpty.ps1` and `scripts/fetch-conpty.py` pin.
pub const CONPTY: [(&str, &str); 2] = [
    (r"conpty\conpty.dll", "39fba2713e2495117b1591ae8c32a3b904bea7aa66069cf7815e2844c76d75d8"),
    (r"conpty\x64\OpenConsole.exe", "b7fd936c2668b87b9ecf7b3366dc6568afc1c6f981874cba3e955a1c35cf8160"),
];

/// A live core holds core.lock, but nothing listens where it should: a /tmp
/// cleaner removed the socket, or this login has a /tmp of its own.
pub fn socket_lost(socket: &Path) -> RpcError {
    RpcError::new(
        "nearshell_socket_lost",
        format!("a core is running, but its socket {} is gone", socket.display()),
        "something removed it (a /tmp cleaner, or a login with its own /tmp); stop that core's `nhc serve` process, then retry",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect()
    }

    #[test]
    fn a_launch_drops_every_inherited_hc_field_but_the_cores_own_mark() {
        let keys = ["HC_SESSION", "HC_TERMINAL_ID", "HC_LOGIN_CAPTURE", "HC_RUNTIME", "PATH", "XHC_KEEP"];
        let removed = launch_removals(keys.map(OsString::from));
        let removed: Vec<_> = removed.iter().map(|k| k.to_str().unwrap()).collect();
        assert_eq!(removed, ["HC_LOGIN_CAPTURE", "HC_SESSION", "HC_SOCKET", "HC_TERMINAL_ID"]);
    }

    #[test]
    #[cfg(unix)] // Unix paths; Windows: on_windows_programs_find_nhc_exe_first_in_one_path_whatever_its_case
    fn programs_find_this_cores_nhc_first_and_only_once() {
        let root = Path::new("/home/me/.local/share/nearshell/com.example");
        let mut program = without_hc(env(&[("HC_SESSION", "user"), ("HC_RUNTIME", "1"), ("PATH", "/usr/bin:/bin")]));
        add_entry_on(&mut program, root, false);
        add_entry_on(&mut program, root, false);
        assert_eq!(
            program,
            env(&[
                ("NEARSHELL_HC", "/home/me/.local/share/nearshell/com.example/bin/nhc"),
                ("PATH", "/home/me/.local/share/nearshell/com.example/bin:/usr/bin:/bin"),
            ])
        );
        let mut bare = BTreeMap::new();
        add_entry_on(&mut bare, root, false);
        assert_eq!(bare["PATH"], "/home/me/.local/share/nearshell/com.example/bin:/usr/local/bin:/usr/bin:/bin");
    }

    #[test]
    fn on_windows_programs_find_nhc_exe_first_in_one_path_whatever_its_case() {
        let root = Path::new(r"C:\Users\me\AppData\Local\nearshell\com.example");
        let bin = root.join("bin").display().to_string();
        let mut program = env(&[("Path", &format!(r"C:\Windows;{};c:\windows;C:\Tools", bin.to_uppercase()))]);
        add_entry_on(&mut program, root, true);
        add_entry_on(&mut program, root, true);
        assert_eq!(program["NEARSHELL_HC"], root.join("bin").join("nhc.exe").display().to_string());
        assert_eq!(program.keys().filter(|k| k.eq_ignore_ascii_case("path")).count(), 1, "{program:?}");
        assert_eq!(program["Path"], format!(r"{bin};C:\Windows;C:\Tools"));
        // Two spellings at once (a merge of two environments): one remains.
        let mut both = env(&[("PATH", r"C:\a"), ("Path", r"C:\b")]);
        add_entry_on(&mut both, root, true);
        assert_eq!(both.keys().filter(|k| k.eq_ignore_ascii_case("path")).collect::<Vec<_>>(), ["Path"]);
        assert_eq!(both["Path"], format!(r"{bin};C:\a;C:\b"));
        // No Path: only nhc's folder, no Unix defaults.
        let mut bare = BTreeMap::new();
        add_entry_on(&mut bare, root, true);
        assert_eq!(bare["Path"], bin);
    }

    #[test]
    fn the_conpty_pins_are_the_fetch_scripts_pins() {
        // Compiled in: the test may run on another machine than it was built on.
        let scripts = [
            ("fetch-conpty.ps1", include_str!("../../../scripts/fetch-conpty.ps1")),
            ("fetch-conpty.py", include_str!("../../../scripts/fetch-conpty.py")),
        ];
        for (script, text) in scripts {
            for (_, sha) in CONPTY {
                assert!(text.contains(sha), "{script} does not pin {sha}");
            }
        }
    }
}
