pub mod addr;
#[cfg(feature = "nearshell")]
pub mod agents;
pub mod api;
pub mod attach;
pub mod branding;
#[cfg(test)]
mod build_identity;
pub mod cli;
pub mod client;
pub mod config;
pub mod events;
pub mod exec;
pub mod files;
pub mod foreground;
#[cfg(feature = "nearshell")]
pub mod git;
pub mod holder;
pub mod holder_proto;
pub mod input;
mod kept;
pub mod keys;
mod kitty;
#[cfg(all(feature = "nearshell", not(feature = "managed")))]
mod landing;
#[cfg(feature = "nearshell")]
pub mod layout;
pub mod locale;
#[cfg(all(unix, feature = "nearshell"))]
pub mod machine_link;
pub mod machines;
pub mod notes;
#[cfg(feature = "nearshell")]
pub mod notify;
pub mod paint;
pub mod paths;
pub mod picker;
pub mod platform;
#[cfg(feature = "nearshell")]
pub mod project;
pub mod put;
pub mod relay;
pub mod releases;
pub mod remote;
#[cfg(all(feature = "nearshell", not(feature = "managed")))]
pub mod remote_build;
mod restart;
pub mod rpc;
pub mod runtime;
pub mod server;
pub mod status;
pub mod stitch;
pub mod sweep;
pub mod templates;
pub mod terminals;
pub mod tuning;
pub mod viewers;
pub mod wait;
pub mod wire;

/// The folder tests put their scratch data in: `HC_TEST_TMPDIR` if set, else
/// /var/tmp, whose short path keeps socket paths under the macOS limit.
#[cfg(test)]
pub(crate) fn test_tmp() -> std::path::PathBuf {
    std::env::var_os("HC_TEST_TMPDIR").map_or_else(|| "/var/tmp".into(), Into::into)
}

#[cfg(feature = "managed")]
pub mod program_env;

#[cfg(feature = "managed")]
pub mod owner;
