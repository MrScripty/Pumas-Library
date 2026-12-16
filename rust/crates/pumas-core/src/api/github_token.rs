//! The saved GitHub API token (ADR 0016).
//!
//! A token raises GitHub's anonymous API rate limit for release listings. It
//! comes from `PUMAS_GITHUB_TOKEN` or, when that is unset, from the token the
//! user saved, which lives only in the shared secret store (the OS keychain,
//! service `pumas-library.github-token`). It is sent only to the GitHub API
//! origin. Without a keychain, saving is refused with the reason and the
//! variable as the alternative.

use crate::network::github::{set_saved_api_token, GITHUB_API_TOKEN_ENV};
use crate::secret_store::{Secret, SecretKind, SecretStore, SecretStoreStatus};
use crate::{PumasApi, PumasError, Result};
use serde::{Deserialize, Serialize};

const KIND: SecretKind = SecretKind::GitHubToken;
const ACCOUNT: &str = "default";

/// Where the GitHub API token comes from, and whether one can be saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubTokenStatus {
    /// The token GitHub requests use: `"env_var"` (`PUMAS_GITHUB_TOKEN`),
    /// `"pumas_keychain"` (the saved token) or none (anonymous; also when a
    /// saved entry is not a usable token).
    /// `"env_var_unusable"`: the variable is set but is not a single word,
    /// so requests are anonymous (the variable still wins over a saved token).
    pub token_source: Option<String>,
    /// Whether a token is saved in the OS keychain. When the variable is set,
    /// a saved token is kept but not used.
    pub saved_token: bool,
    /// Whether a token can be saved on this host, with the reason when not.
    pub token_store: SecretStoreStatus,
}

/// Serializes keychain changes with the process-wide token they set, so a
/// status read cannot restore a token that was just cleared or replaced.
static TOKEN_CHANGES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn token_changes() -> std::sync::MutexGuard<'static, ()> {
    TOKEN_CHANGES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether `PUMAS_GITHUB_TOKEN` is set to anything. A set but unusable value
/// still wins: requests are then anonymous, never sent with the saved token.
fn env_token_set() -> bool {
    std::env::var_os(GITHUB_API_TOKEN_ENV).is_some_and(|value| !value.is_empty())
}

fn env_source() -> &'static str {
    if crate::network::github::GitHubApiToken::env_token_usable() {
        "env_var"
    } else {
        "env_var_unusable"
    }
}

/// How long a status waits for the keychain.
const STATUS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Why a removal is refused when the keychain could not be reached.
const UNREACHABLE_CLEAR: &str = "the OS keychain could not be reached in this Pumas session (on Linux, no Secret Service could be reached on the session bus), so a GitHub token saved there earlier was not removed and may be used again; once the keychain is running, restart Pumas and remove it again";

fn refused(reason: String) -> PumasError {
    PumasError::Validation {
        field: "github_token.keychain".into(),
        message: reason,
    }
}

/// Load the saved token for this process's GitHub clients. Blocking. A store
/// that cannot be read leaves the token in use unchanged (none at startup), so
/// requests stay anonymous.
pub(crate) fn load_saved_token(store: &SecretStore) {
    let _changes = token_changes();
    match store.load(KIND, ACCOUNT) {
        Ok(token) => set_saved_api_token(token.as_ref()),
        Err(refusal) => {
            tracing::debug!("The saved GitHub token could not be loaded: {refusal}");
        }
    }
}

impl PumasApi {
    /// Save a GitHub API token in the OS keychain and use it for GitHub API
    /// requests while `PUMAS_GITHUB_TOKEN` is unset. Refused with the reason
    /// when no keychain is available; the token is never written to a file.
    pub async fn set_github_token(&self, token: &str) -> Result<()> {
        self.try_primary()?;
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(PumasError::Validation {
                field: "token_format".into(),
                message: "a GitHub token is visible ASCII without spaces".into(),
            });
        }
        let token = Secret::new(token);
        self.secret_store()
            .blocking(move |store| {
                let _changes = token_changes();
                store.store(KIND, ACCOUNT, &token)?;
                set_saved_api_token(Some(&token));
                Ok(())
            })
            .await?
            .map_err(|refusal: crate::secret_store::SecretStoreRefusal| {
                refused(refusal.into_reason())
            })?;
        tracing::info!("GitHub API token saved in the OS keychain");
        Ok(())
    }

    /// Remove the saved GitHub API token. `PUMAS_GITHUB_TOKEN`, which Pumas
    /// does not own, stays in use if set.
    pub async fn clear_github_token(&self) -> Result<()> {
        self.try_primary()?;
        self.secret_store()
            .blocking(|store| {
                let _changes = token_changes();
                match store.delete(KIND, ACCOUNT) {
                    // Never report a removal that may have left a saved token.
                    Err(refusal) if refusal.unreachable() => {
                        return Err(UNREACHABLE_CLEAR.to_owned())
                    }
                    // Without a keychain nothing can have been saved in it.
                    Err(refusal) if !refusal.no_keychain() => return Err(refusal.into_reason()),
                    _ => {}
                }
                set_saved_api_token(None);
                Ok(())
            })
            .await?
            .map_err(refused)?;
        tracing::info!("GitHub API token cleared");
        Ok(())
    }

    /// Where the GitHub API token comes from, and whether one can be saved.
    /// Reads the keychain, so the status also refreshes the token in use.
    pub async fn get_github_token_status(&self) -> Result<GitHubTokenStatus> {
        self.try_primary()?;
        let secret_store = self.secret_store();
        let read = secret_store.blocking(|store| {
            let _changes = token_changes();
            let saved = store.load(KIND, ACCOUNT);
            if let Ok(token) = &saved {
                set_saved_api_token(token.as_ref());
            }
            (store.status(KIND), saved)
        });
        // A keychain read can wait on an unlock prompt; the status does not
        // wait for it indefinitely (the read still finishes and applies).
        let (token_store, saved) = tokio::time::timeout(STATUS_WAIT, read)
            .await
            .map_err(|_| {
                refused(
                    "the OS keychain did not answer in time (it may be waiting for an unlock prompt); try again once it is unlocked"
                        .into(),
                )
            })??;
        // When the keychain cannot be read now, the token loaded earlier is
        // still the one requests use; report it rather than "anonymous".
        let in_use = crate::network::github::saved_api_token_in_use();
        // A keychain that is there but refused the read (for example locked)
        // may hold a saved token: say so, so removing it stays on offer. One
        // that cannot be reached at all this session (on Linux, no Secret
        // Service) cannot remove it either; `token_store` gives the reason.
        let saved_token = match &saved {
            Ok(token) => token.is_some(),
            Err(refusal) => in_use || !(refusal.no_keychain() || refusal.unreachable()),
        };
        let token_source = if env_token_set() {
            Some(env_source())
        } else if in_use {
            Some("pumas_keychain")
        } else {
            None
        };
        Ok(GitHubTokenStatus {
            token_source: token_source.map(str::to_owned),
            saved_token,
            token_store: match saved {
                Err(refusal) => SecretStoreStatus::Unavailable {
                    reason: refusal.into_reason(),
                },
                Ok(_) => token_store,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::github::{saved_api_token_value, SAVED_TOKEN_TESTS};
    use crate::secret_store::MemoryOperation;
    use tempfile::TempDir;

    async fn api(root: &TempDir, store: SecretStore) -> PumasApi {
        PumasApi::builder(root.path())
            .with_registry(
                crate::registry::LibraryRegistry::open_at(&root.path().join("registry.db"))
                    .unwrap(),
            )
            .with_connectivity_probe(false)
            .with_hf_client(false)
            .with_process_manager(false)
            .with_secret_store(store)
            .build()
            .await
            .unwrap()
    }

    fn expected_source(saved: bool) -> Option<String> {
        if env_token_set() {
            Some(env_source().into())
        } else if saved {
            Some("pumas_keychain".into())
        } else {
            None
        }
    }

    #[tokio::test]
    async fn a_saved_token_lives_in_the_keychain_and_serves_github_requests() {
        let _serial = SAVED_TOKEN_TESTS.lock().await;
        let root = TempDir::new().unwrap();
        let (store, memory) = SecretStore::in_memory();
        memory.put(KIND, ACCOUNT, "ghp_saved_earlier");
        let api = api(&root, store).await;
        // Loaded at startup.
        assert_eq!(
            saved_api_token_value().as_deref(),
            Some("ghp_saved_earlier")
        );

        api.set_github_token("  ghp_example  ").await.unwrap();
        assert_eq!(memory.get(KIND, ACCOUNT).as_deref(), Some("ghp_example"));
        assert_eq!(saved_api_token_value().as_deref(), Some("ghp_example"));
        let status = api.get_github_token_status().await.unwrap();
        assert!(status.saved_token);
        assert_eq!(status.token_source, expected_source(true));
        assert_eq!(status.token_store, SecretStoreStatus::Available);
        // Nothing of the token is written under the root.
        for entry in walkdir::WalkDir::new(root.path()).into_iter().flatten() {
            if entry.file_type().is_file() {
                let bytes = std::fs::read(entry.path()).unwrap_or_default();
                assert!(
                    !bytes.windows(11).any(|window| window == b"ghp_example"),
                    "{}",
                    entry.path().display()
                );
            }
        }

        api.clear_github_token().await.unwrap();
        assert_eq!(memory.get(KIND, ACCOUNT), None);
        assert_eq!(saved_api_token_value(), None);
        let status = api.get_github_token_status().await.unwrap();
        assert!(!status.saved_token);
        assert_eq!(status.token_source, expected_source(false));
    }

    #[tokio::test]
    async fn without_a_keychain_saving_is_refused_with_the_variable_as_the_alternative() {
        let _serial = SAVED_TOKEN_TESTS.lock().await;
        set_saved_api_token(None);
        let root = TempDir::new().unwrap();
        let (store, memory) = SecretStore::in_memory();
        memory.set_available(false);
        let api = api(&root, store).await;

        let error = api.set_github_token("ghp_example").await.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("no OS keychain"), "{message}");
        assert!(message.contains("PUMAS_GITHUB_TOKEN"), "{message}");
        assert!(!message.contains("ghp_example"), "{message}");
        assert_eq!(saved_api_token_value(), None);

        let status = api.get_github_token_status().await.unwrap();
        assert!(!status.saved_token);
        assert!(matches!(
            status.token_store,
            SecretStoreStatus::Unavailable { ref reason } if reason.contains("PUMAS_GITHUB_TOKEN")
        ));
    }

    #[tokio::test]
    async fn removing_with_an_unreachable_keychain_says_a_saved_token_may_remain() {
        let _serial = SAVED_TOKEN_TESTS.lock().await;
        set_saved_api_token(None);
        let root = TempDir::new().unwrap();
        let (store, memory) = SecretStore::in_memory();
        memory.put(KIND, ACCOUNT, "ghp_saved");
        let api = api(&root, store).await;
        memory.set_unreachable(true);

        let message = api.clear_github_token().await.unwrap_err().to_string();
        assert!(message.contains("may be used again"), "{message}");
        assert!(message.contains("restart Pumas"), "{message}");
        assert_eq!(memory.get(KIND, ACCOUNT).as_deref(), Some("ghp_saved"));
        set_saved_api_token(None);
    }

    #[tokio::test]
    async fn removal_is_offered_only_where_the_keychain_could_remove_it() {
        let _serial = SAVED_TOKEN_TESTS.lock().await;
        let root = TempDir::new().unwrap();
        let (store, memory) = SecretStore::in_memory();
        let api = api(&root, store).await;
        set_saved_api_token(None);

        // A keychain that is there but refused the read may hold one.
        memory.fail_next(MemoryOperation::Load);
        assert!(api.get_github_token_status().await.unwrap().saved_token);
        // One that cannot be reached this session cannot remove it either.
        memory.set_unreachable(true);
        let status = api.get_github_token_status().await.unwrap();
        assert!(!status.saved_token);
        assert_eq!(status.token_source, expected_source(false));
        memory.set_unreachable(false);
    }

    #[tokio::test]
    async fn a_failed_save_keeps_the_token_in_use_and_bad_tokens_are_refused() {
        let _serial = SAVED_TOKEN_TESTS.lock().await;
        let root = TempDir::new().unwrap();
        let (store, memory) = SecretStore::in_memory();
        memory.put(KIND, ACCOUNT, "ghp_before");
        let api = api(&root, store).await;

        memory.fail_next(MemoryOperation::Store);
        api.set_github_token("ghp_after").await.unwrap_err();
        assert_eq!(saved_api_token_value().as_deref(), Some("ghp_before"));
        assert_eq!(memory.get(KIND, ACCOUNT).as_deref(), Some("ghp_before"));

        for bad in ["", "   ", "two words", "line\nbreak"] {
            let error = api.set_github_token(bad).await.unwrap_err();
            assert!(
                matches!(error, PumasError::Validation { ref field, .. } if field == "token_format")
            );
        }
        assert_eq!(memory.get(KIND, ACCOUNT).as_deref(), Some("ghp_before"));
        set_saved_api_token(None);
    }
}
