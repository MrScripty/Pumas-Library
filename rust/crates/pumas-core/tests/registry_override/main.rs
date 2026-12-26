//! pumas-library tests that point the process-wide registry location at a
//! per-test database.
//!
//! `PUMAS_REGISTRY_DB_PATH` is read whenever the registry opens, so these
//! tests run in their own executable: a test elsewhere must never open a
//! registry another test chose. Within this executable every override is
//! serialized by `support::RegistryOverride`.

mod support;

mod api_tests;

/// These tests build primary instances with the Hugging Face client: they
/// must never reach the developer's keychain or token files (ADR 0016).
#[test]
fn registry_override_tests_never_default_to_the_os_keychain() {
    use pumas_library::secret_store::{SecretKind, SecretStore, SecretStoreStatus};
    assert!(matches!(
        SecretStore::platform_default().status(SecretKind::HuggingFaceToken),
        SecretStoreStatus::Unavailable { .. }
    ));
}
mod intent_api_tests;
mod intent_desired_state_tests;
mod local_ollama_upgrade_tests;
