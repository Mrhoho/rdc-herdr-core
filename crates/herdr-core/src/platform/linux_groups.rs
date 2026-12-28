//! Linux: a control group of its own for each terminal, below the holder's
//! service. When memory runs out, systemd-oomd ends one whole group that has
//! none below it: with every terminal in the service's own, it ended them all
//! and their holder. Only where systemd gave the holder's service its part of
//! the tree (`Delegate`), with the unified hierarchy; elsewhere nothing changes.

use crate::branding::SERVICE_PREFIX as UNIT;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The service's group; None: terminals stay in the holder's.
static SERVICE: OnceLock<Option<PathBuf>> = OnceLock::new();
const TERMINAL: &str = "terminal-";

/// Moves this holder into a group of its own: one that has others below it
/// may hold no process. Before it starts any program.
pub(super) fn split() {
    SERVICE.get_or_init(|| {
        let own = fs::read_to_string("/proc/self/cgroup").ok()?;
        let service = Path::new("/sys/fs/cgroup").join(service_of(&own)?);
        split_in(&service).inspect_err(|e| eprintln!("holder: terminals share one memory group: {e}")).ok()?;
        Some(service)
    });
}

/// The holder's service in `/proc/self/cgroup`, below the mount.
fn service_of(own: &str) -> Option<&str> {
    let path = own.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let name = path.rsplit('/').next()?;
    let ours = name.strip_prefix(UNIT).is_some_and(|rest| rest.starts_with("-hold-") && rest.ends_with(".service"));
    ours.then_some(path)
}

fn split_in(service: &Path) -> io::Result<()> {
    // Without it a group below says nothing of its memory.
    let controllers = fs::read_to_string(service.join("cgroup.controllers"))?;
    if !controllers.split_whitespace().any(|c| c == "memory") {
        return Err(io::Error::other("no memory controller"));
    }
    let holder = service.join("holder");
    fs::create_dir(&holder)?;
    let split = fs::write(holder.join("cgroup.procs"), "0")
        .and_then(|()| fs::write(service.join("cgroup.subtree_control"), "+memory"));
    if split.is_err() {
        let _ = fs::write(service.join("cgroup.procs"), "0");
        let _ = fs::remove_dir(&holder);
    }
    split
}

/// Where a new process of terminal `id` writes "0" to join its group. None:
/// it stays with the holder; a terminal opens all the same.
pub(super) fn of_terminal(id: u32) -> Option<File> {
    of_terminal_in(SERVICE.get()?.as_ref()?, id)
}

fn of_terminal_in(service: &Path, id: u32) -> Option<File> {
    let group = service.join(format!("{TERMINAL}{id}"));
    // One is there when the terminal was started before and left something.
    let _ = fs::create_dir(&group);
    OpenOptions::new().write(true).open(group.join("cgroup.procs")).ok()
}

/// Removes the groups with no process left. What a terminal leaves running
/// keeps its own until a later call. Not while a terminal starts.
pub(super) fn tidy_groups() {
    let Some(service) = SERVICE.get().and_then(Option::as_ref) else { return };
    for group in fs::read_dir(service).into_iter().flatten().flatten() {
        if group.file_name().to_string_lossy().starts_with(TERMINAL) {
            let _ = fs::remove_dir(group.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn only_a_holders_own_service_is_split() {
        let hold = format!("user.slice/user-1.slice/user@1.service/app.slice/{UNIT}-hold-1a2b.service");
        assert_eq!(service_of(&format!("0::/{hold}\n")), Some(hold.as_str()));
        // Started from a terminal without a user manager, from a core's
        // service, or where the older hierarchies hold the memory.
        for other in [format!("{hold}/terminal-3"), format!("a/{UNIT}-serve-1.service"), "a/ssh.service".into()] {
            assert_eq!(service_of(&format!("0::/{other}\n")), None, "{other}");
        }
        assert_eq!(service_of(&format!("4:memory:/{hold}\n0::/\n")), None);
    }

    #[test]
    fn the_holder_and_each_terminal_get_a_group() {
        let service = crate::test_tmp().join(format!("hc-groups-{}", crate::platform::random_hex()));
        fs::create_dir_all(&service).unwrap();
        fs::write(service.join("cgroup.controllers"), "cpu pids\n").unwrap();
        assert!(split_in(&service).is_err());
        assert!(!service.join("holder").exists());
        fs::write(service.join("cgroup.controllers"), "cpu memory pids\n").unwrap();
        split_in(&service).unwrap();
        assert_eq!(fs::read_to_string(service.join("holder/cgroup.procs")).unwrap(), "0");
        assert_eq!(fs::read_to_string(service.join("cgroup.subtree_control")).unwrap(), "+memory");
        // The kernel makes the file with the folder; here it is made first.
        assert!(of_terminal_in(&service, 3).is_none());
        fs::write(service.join("terminal-3/cgroup.procs"), "").unwrap();
        of_terminal_in(&service, 3).unwrap().write_all(b"0").unwrap();
        assert_eq!(fs::read_to_string(service.join("terminal-3/cgroup.procs")).unwrap(), "0");
        fs::remove_dir_all(service).unwrap();
    }
}
