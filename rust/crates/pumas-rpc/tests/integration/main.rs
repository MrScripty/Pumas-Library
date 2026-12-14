//! pumas-rpc integration tests, built as one test executable.
//!
//! Each file was its own executable that linked the whole backend; one
//! executable links it once.

mod hf_cached_search_tests;
mod integration_tests;
mod intent_integration_tests;
mod local_enumeration_cli;
mod s3_conditional_bundle_process;
mod s3_conditional_process;
mod stdin_eof_process;

use std::path::{Path, PathBuf};

/// The backend built for this test run (with the test-only secret store),
/// never whatever binary happens to be at `target/debug`.
pub(crate) fn rpc_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pumas-rpc"))
}

/// Defence in depth for the spawns that exercise credentials, beyond the
/// test-build secret store of [`rpc_binary`]: a scratch home and config, no
/// session bus (so no Secret Service), and no token variables.
pub(crate) fn isolate_secrets(command: &mut tokio::process::Command, scratch: &Path) {
    let home = scratch.join("isolated-home");
    command
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/pumas-integration-test-bus",
        )
        .env_remove("HF_TOKEN")
        .env_remove("PUMAS_GITHUB_TOKEN");
}
