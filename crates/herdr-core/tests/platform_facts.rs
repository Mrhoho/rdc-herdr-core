//! What a core says about the system it runs on, in hello and server.status:
//! the same on every system.

mod common;

use common::*;
use serde_json::json;

/// Windows: the session this test (and so its core) runs in.
#[cfg(windows)]
fn session() -> u32 {
    let mut session = 0;
    let read =
        unsafe { windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut session) };
    assert_ne!(read, 0);
    session
}

#[test]
fn hello_and_status_name_the_system_and_whether_programs_end_at_sign_out() {
    let s = Session::new();
    s.json(&["server", "start"]);
    let hello = s.connect().call(1, "hello", json!({}))["result"].clone();
    let status = s.json(&["server", "status"]);
    for facts in [&hello, &status] {
        assert_eq!(facts["platform"], std::env::consts::OS, "{facts}");
        let keeps = facts["keeps_running_after_logout"].as_bool();
        #[cfg(windows)]
        {
            // Older clients read the systemd fields: null here, as before.
            assert!(facts["keeps_running_after_logout"].is_null() && facts["logout_linger_user"].is_null());
            assert_eq!(facts["ends_at_logout"], json!(session() != 0), "{facts}");
        }
        #[cfg(target_os = "linux")]
        assert_eq!(facts["ends_at_logout"].as_bool(), keeps.map(|keeps| !keeps), "{facts}");
        #[cfg(target_os = "macos")]
        assert!(facts["ends_at_logout"].is_null() && keeps.is_none(), "{facts}");
        let _ = keeps;
    }
}
