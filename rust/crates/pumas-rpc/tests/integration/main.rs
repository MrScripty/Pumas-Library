//! pumas-rpc integration tests, built as one test executable.
//!
//! Each file was its own executable that linked the whole backend; one
//! executable links it once.

// Without the plugins, the fixtures of the tests that need them are unused.
#![cfg_attr(not(feature = "inference-plugins"), allow(dead_code))]

mod hf_cached_search_tests;
mod integration_tests;
mod intent_integration_tests;
mod local_enumeration_cli;
mod s3_conditional_bundle_process;
mod s3_conditional_process;
mod stdin_eof_process;

use std::path::{Path, PathBuf};

/// Makes a product build of the backend refuse to start (see `main`).
pub(crate) const REQUIRE_TEST_BUILD: &str = "PUMAS_TEST_REQUIRE_ISOLATED_SECRETS";

/// The backend `cargo test` built for this run, with the test-only secret
/// store. The path is the shared `target/<profile>/pumas-rpc`, which a
/// product build into the same target directory can replace meanwhile, so
/// every spawn also sets [`REQUIRE_TEST_BUILD`] through [`isolate_secrets`].
pub(crate) fn rpc_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pumas-rpc"))
}

/// For every spawn of the backend: a product build refuses to start, and in
/// any case it gets a scratch home and config, no session bus (so no Secret
/// Service), and no token variables.
pub(crate) fn isolate_secrets(command: &mut tokio::process::Command, scratch: &Path) {
    isolate_secrets_std(command.as_std_mut(), scratch);
}

/// [`isolate_secrets`] for a `std` command.
pub(crate) fn isolate_secrets_std(command: &mut std::process::Command, scratch: &Path) {
    let home = scratch.join("isolated-home");
    command
        .env(REQUIRE_TEST_BUILD, "1")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/pumas-integration-test-bus",
        )
        // No drives: a test looks at none of this computer's, nor marks one.
        .env("PUMAS_VOLUME_ROOTS", "")
        .env_remove("HF_TOKEN")
        .env_remove("PUMAS_GITHUB_TOKEN");
}

#[test]
fn the_backend_under_test_is_a_test_build() {
    let scratch = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(rpc_binary());
    isolate_secrets_std(&mut command, scratch.path());
    let output = command.arg("--help").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
