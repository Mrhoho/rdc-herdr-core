//! The remote build's address: one root per bundle ID under the account's home
//! (from the account database), and a short socket directory in /tmp that an
//! SSH login and the user's services agree on. HOME, XDG_*, HC_* and a
//! `socket` in the config move nothing; the config itself is optional.
use super::*;

pub(super) fn from_env() -> Result<Paths, RpcError> {
    reject_overrides()?;
    let (root, socket) = locate()?;
    if !fits(&socket) {
        return Err(address(
            format!("the socket path {} is too long for this system", socket.display()),
            "use a shorter root",
        ));
    }
    private(&root, &socket)?;
    Ok(Paths {
        holder_socket: socket.with_extension("holder.sock"),
        socket,
        state: root.join("state/herdr-core/default"),
        config: root.join("config/herdr-core/config.toml"),
    })
}

/// Test builds keep everything, socket included, inside the scratch root.
#[cfg(feature = "nearshell-test")]
fn locate() -> Result<(PathBuf, PathBuf), RpcError> {
    let root = test_root().ok_or_else(|| {
        address("NEARSHELL_HC_TEST_ROOT is missing or not absolute".into(), "set it to the test's scratch root")
    })?;
    crate::platform::private_dir(&root)
        .map_err(|e| address(format!("cannot create {}: {e}", root.display()), "check the scratch root"))?;
    let socket = test_socket(&root).map_err(|e| address(format!("no pipe name: {e}"), "check the account"))?;
    Ok((root, socket))
}

/// A test build's socket: `<root>/run/c.sock`; on Windows a pipe named after the root.
#[cfg(feature = "nearshell-test")]
pub fn test_socket(root: &Path) -> std::io::Result<PathBuf> {
    crate::platform::nearshell_test_socket(root)
}

/// The root and socket of this bundle (`platform::nearshell_place`).
#[cfg(not(feature = "nearshell-test"))]
fn locate() -> Result<(PathBuf, PathBuf), RpcError> {
    const BUNDLE: &str = env!("NEARSHELL_CORE_BUNDLE_ID");
    crate::platform::nearshell_place(BUNDLE, &socket_suffix(BUNDLE)).map_err(|(message, hint)| address(message, hint))
}

/// The socket's folder is private (Unix); on Windows the root is, and the pipe's owner is checked on every dial.
fn private(root: &Path, socket: &Path) -> Result<(), RpcError> {
    crate::platform::nearshell_private(root, socket)
}

/// `/tmp/nearshell-<uid>-<this>`: the first 8 hex digits of the bundle ID's
/// SHA-256 (the root itself is too long for a holder socket under it).
#[cfg_attr(feature = "nearshell-test", allow(dead_code))]
pub(crate) fn socket_suffix(bundle: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bundle.as_bytes())[..4].iter().map(|b| format!("{b:02x}")).collect()
}

fn address(message: String, hint: &str) -> RpcError {
    RpcError::new("nearshell_address", message, hint)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_root_is_per_bundle_and_the_socket_directory_is_short() {
        let root = crate::platform::nearshell_root_in(Path::new("/home/me"), "com.nearshell.agent");
        assert_eq!(root, Path::new("/home/me/.local/share/nearshell/com.nearshell.agent"));
        assert_eq!(socket_suffix("com.nearshell.agent"), "445dd0fd");
        // The Windows pipe's suffix: the vectors shared with a host service.
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../platform/windows_vectors.json")).unwrap();
        for v in vectors["pipes"].as_array().unwrap() {
            assert_eq!(socket_suffix(v["bundle"].as_str().unwrap()), v["suffix"].as_str().unwrap(), "{v}");
        }
        assert_ne!(socket_suffix("com.nearshell.agent.dev"), socket_suffix("com.nearshell.agent"));
        // The longest uid still leaves room for every holder socket beside it.
        let worst = format!("/tmp/nearshell-{}-{}/c.sock", u32::MAX, socket_suffix("x"));
        assert!(fits(Path::new(&worst)), "{worst}");
        assert!(!fits(&root.join("state/herdr-core/default").join("a".repeat(80))));
    }
}
