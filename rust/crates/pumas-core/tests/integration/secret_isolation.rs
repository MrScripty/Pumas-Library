//! The integration tests link the library without `cfg(test)`; the
//! `isolated-secrets` dev-dependency feature must still keep every test off
//! the developer's keychain and token files (ADR 0016).

use pumas_library::secret_store::{SecretKind, SecretStore, SecretStoreStatus};

#[test]
fn integration_tests_never_default_to_the_os_keychain() {
    let store = SecretStore::platform_default();
    for kind in [
        SecretKind::S3Source,
        SecretKind::HuggingFaceToken,
        SecretKind::GitHubToken,
    ] {
        assert!(matches!(
            store.status(kind),
            SecretStoreStatus::Unavailable { .. }
        ));
        assert!(store.load(kind, "default").is_err());
    }
}
