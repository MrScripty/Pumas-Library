//! Link registry for tracking created symlinks/hardlinks.
//!
//! Maintains a record of all links created for model mapping,
//! enabling cascade delete when models are removed.

use crate::error::Result;
use crate::metadata::{atomic_read_json, atomic_write_json};
use crate::model_library::types::{LinkEntry, LinkType};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs;
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};

/// Tracks all symlinks/hardlinks created for model mapping.
///
/// This enables:
/// - Cascade delete when a model is removed
/// - Finding all links pointing to a specific model
/// - Cleaning up broken links
#[derive(Debug, Clone)]
pub struct LinkRegistry {
    store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    /// Path to the registry JSON file
    registry_path: PathBuf,
    /// In-memory cache of links
    links: Arc<RwLock<LinkData>>,
    /// One mutation turn covers cache observation/change and durable publication.
    /// Clones share the turn; the actual blocking worker retains it.
    mutations: Arc<Mutex<()>>,
    #[cfg(test)]
    save_barrier: Arc<std::sync::Mutex<Option<Arc<SaveBarrier>>>>,
}

#[cfg(test)]
#[derive(Debug)]
struct SaveBarrier {
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

/// Internal link storage structure.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct LinkData {
    /// Links indexed by target path
    #[serde(default)]
    by_target: HashMap<PathBuf, LinkEntry>,
    /// Index: model_id -> list of target paths
    #[serde(default)]
    by_model: HashMap<String, Vec<PathBuf>>,
}

impl LinkRegistry {
    /// Create a new link registry.
    ///
    /// # Arguments
    ///
    /// * `registry_path` - Path to store the registry JSON file
    pub fn new(registry_path: impl Into<PathBuf>) -> Self {
        Self::new_with_store_lifetime(registry_path, Default::default())
    }

    pub(crate) fn new_with_store_lifetime(
        registry_path: impl Into<PathBuf>,
        store_lifetime: crate::platform::store_lifetime::StoreLifetime,
    ) -> Self {
        Self {
            store_lifetime,
            registry_path: registry_path.into(),
            links: Arc::new(RwLock::new(LinkData::default())),
            mutations: Arc::new(Mutex::new(())),
            #[cfg(test)]
            save_barrier: Default::default(),
        }
    }

    /// Load the registry from disk.
    pub async fn load(&self) -> Result<()> {
        let turn = self.mutations.clone().lock_owned().await;
        if !fs::try_exists(&self.registry_path).await? {
            return Ok(());
        }

        let registry_path = self.registry_path.clone();
        let (data, _turn) = self
            .store_lifetime
            .spawn_blocking(move || {
                atomic_read_json::<LinkData>(&registry_path).map(|data| (data, turn))
            })
            .await
            .map_err(|err| {
                crate::PumasError::Other(format!("Failed to join link registry load task: {}", err))
            })??;
        if let Some(data) = data {
            *self.links.write().await = data;
        }

        Ok(())
    }

    /// Save the registry to disk.
    pub async fn save(&self) -> Result<()> {
        let turn = self.mutations.clone().lock_owned().await;
        self.save_with_turn(turn).await
    }

    async fn save_with_turn(&self, turn: OwnedMutexGuard<()>) -> Result<()> {
        let data = self.links.read().await.clone();
        let registry_path = self.registry_path.clone();
        #[cfg(test)]
        let barrier = self.save_barrier.lock().unwrap().take();
        self.store_lifetime
            .spawn_blocking(move || {
                let _turn = turn;
                #[cfg(test)]
                if let Some(barrier) = barrier {
                    let _ = barrier.entered.lock().unwrap().take().unwrap().send(());
                    barrier.release.lock().unwrap().recv().unwrap();
                }
                atomic_write_json(&registry_path, &data, false)
            })
            .await
            .map_err(|err| {
                crate::PumasError::Other(format!("Failed to join link registry save task: {}", err))
            })??;
        Ok(())
    }

    /// Register a new link.
    ///
    /// # Arguments
    ///
    /// * `entry` - Link entry to register
    pub async fn register(&self, entry: LinkEntry) -> Result<()> {
        let turn = self.mutations.clone().lock_owned().await;
        let mut data = self.links.write().await;

        // Add to by_model index
        data.by_model
            .entry(entry.model_id.clone())
            .or_default()
            .push(entry.target.clone());

        // Add to by_target
        data.by_target.insert(entry.target.clone(), entry);

        drop(data);
        self.save_with_turn(turn).await
    }

    /// Unregister a link by target path.
    ///
    /// # Arguments
    ///
    /// * `target` - Target path of the link to remove
    pub async fn unregister(&self, target: impl AsRef<Path>) -> Result<Option<LinkEntry>> {
        let turn = self.mutations.clone().lock_owned().await;
        let target = target.as_ref();
        let mut data = self.links.write().await;

        if let Some(entry) = data.by_target.remove(target) {
            // Remove from by_model index
            if let Some(targets) = data.by_model.get_mut(&entry.model_id) {
                targets.retain(|t| t != target);
                if targets.is_empty() {
                    data.by_model.remove(&entry.model_id);
                }
            }

            drop(data);
            self.save_with_turn(turn).await?;
            return Ok(Some(entry));
        }

        Ok(None)
    }

    /// Get all links for a specific model.
    ///
    /// # Arguments
    ///
    /// * `model_id` - Model ID to find links for
    pub async fn get_links_for_model(&self, model_id: &str) -> Vec<LinkEntry> {
        let data = self.links.read().await;

        data.by_model
            .get(model_id)
            .map(|targets| {
                targets
                    .iter()
                    .filter_map(|t| data.by_target.get(t).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Remove all links for a specific model.
    ///
    /// This is used for cascade delete when a model is removed.
    /// Returns the list of target paths that were removed.
    ///
    /// # Arguments
    ///
    /// * `model_id` - Model ID to remove all links for
    pub async fn remove_all_for_model(&self, model_id: &str) -> Result<Vec<PathBuf>> {
        let turn = self.mutations.clone().lock_owned().await;
        let mut data = self.links.write().await;

        let targets = data.by_model.remove(model_id).unwrap_or_default();

        // Remove from by_target
        for target in &targets {
            data.by_target.remove(target);
        }

        drop(data);
        self.save_with_turn(turn).await?;

        Ok(targets)
    }

    /// Get a link entry by target path.
    pub async fn get_by_target(&self, target: impl AsRef<Path>) -> Option<LinkEntry> {
        let data = self.links.read().await;
        data.by_target.get(target.as_ref()).cloned()
    }

    /// Check if a target path is registered.
    pub async fn contains_target(&self, target: impl AsRef<Path>) -> bool {
        let data = self.links.read().await;
        data.by_target.contains_key(target.as_ref())
    }

    /// Get all registered links.
    pub async fn get_all(&self) -> Vec<LinkEntry> {
        let data = self.links.read().await;
        data.by_target.values().cloned().collect()
    }

    /// Inspect registered links without changing the registry or filesystem.
    ///
    /// This report covers the entire registry, not unregistered orphan files or
    /// a particular application version. Filesystem inspection failures return
    /// an error rather than a healthy or empty report.
    pub async fn health(&self) -> Result<crate::models::LinkHealthResponse> {
        let entries = self.get_all().await;
        let mut healthy = 0;
        let mut broken = Vec::new();
        let mut warnings = Vec::new();
        for entry in &entries {
            let symlink = match fs::symlink_metadata(&entry.target).await {
                Ok(metadata) => metadata.file_type().is_symlink(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    crate::platform::capability_fs::check_missing_path(&entry.target)
                        .map_err(|error| crate::PumasError::io_with_path(error, &entry.target))?;
                    false
                }
                Err(error) => return Err(crate::PumasError::io_with_path(error, &entry.target)),
            };
            let inspected = if symlink {
                &entry.source
            } else {
                &entry.target
            };
            if fs::try_exists(inspected)
                .await
                .map_err(|error| crate::PumasError::io_with_path(error, inspected))?
            {
                healthy += 1;
            } else if symlink && archived_offline(&entry.source) {
                // The model is archived on a volume that is offline; the
                // link works again when the volume returns.
                warnings.push(format!(
                    "{} points at an archived model whose volume is offline",
                    entry.target.display()
                ));
            } else {
                crate::platform::capability_fs::check_missing_path(inspected)
                    .map_err(|error| crate::PumasError::io_with_path(error, inspected))?;
                broken.push(entry.target.to_string_lossy().into_owned());
            }
        }
        Ok(crate::models::LinkHealthResponse {
            success: true,
            error: None,
            status: if broken.is_empty() {
                "healthy"
            } else {
                "degraded"
            }
            .into(),
            total_links: entries.len(),
            healthy_links: healthy,
            broken_links: broken,
            orphaned_links: Vec::new(),
            warnings,
            errors: Vec::new(),
        })
    }

    /// Find and remove broken links (links to non-existent files).
    ///
    /// Returns the list of broken links that were removed.
    pub async fn cleanup_broken(&self) -> Result<Vec<LinkEntry>> {
        let entries = {
            let data = self.links.read().await;
            data.by_target.values().cloned().collect::<Vec<_>>()
        };
        let broken = self
            .store_lifetime
            .spawn_blocking(move || {
                Ok::<_, crate::PumasError>(
                    entries
                        .into_iter()
                        .filter(|entry| {
                            // A link into a model archived on an offline
                            // volume dangles but is not broken: it works
                            // again when the volume returns.
                            if entry.target.is_symlink() && archived_offline(&entry.source) {
                                return false;
                            }
                            if !entry.target.exists() {
                                return true;
                            }
                            entry.target.is_symlink() && !entry.source.exists()
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .await
            .map_err(|err| {
                crate::PumasError::Other(format!(
                    "Failed to join link registry broken-link scan task: {}",
                    err
                ))
            })??;

        // Remove broken links
        for entry in &broken {
            self.unregister(&entry.target).await?;
        }

        Ok(broken)
    }

    /// Get links for a specific app.
    pub async fn get_links_for_app(&self, app_id: &str) -> Vec<LinkEntry> {
        let data = self.links.read().await;
        data.by_target
            .values()
            .filter(|e| e.app_id == app_id)
            .cloned()
            .collect()
    }

    /// Get links for a specific app version.
    pub async fn get_links_for_app_version(
        &self,
        app_id: &str,
        version: Option<&str>,
    ) -> Vec<LinkEntry> {
        let data = self.links.read().await;
        data.by_target
            .values()
            .filter(|e| e.app_id == app_id && e.app_version.as_deref() == version)
            .cloned()
            .collect()
    }

    /// Get the count of registered links.
    pub async fn count(&self) -> usize {
        let data = self.links.read().await;
        data.by_target.len()
    }

    /// Clear all registry entries.
    pub async fn clear(&self) -> Result<()> {
        let turn = self.mutations.clone().lock_owned().await;
        let mut data = self.links.write().await;
        data.by_target.clear();
        data.by_model.clear();
        drop(data);
        self.save_with_turn(turn).await
    }
}

/// Create a new link entry with the current timestamp for tracking in the registry.
pub fn create_link_entry(
    model_id: &str,
    source: impl Into<PathBuf>,
    target: impl Into<PathBuf>,
    link_type: LinkType,
    app_id: &str,
    app_version: Option<&str>,
) -> LinkEntry {
    LinkEntry {
        model_id: model_id.to_string(),
        source: source.into(),
        target: target.into(),
        link_type,
        created_at: chrono::Utc::now().to_rfc3339(),
        app_id: app_id.to_string(),
        app_version: app_version.map(String::from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    async fn setup_registry() -> (TempDir, LinkRegistry) {
        let temp_dir = TempDir::new().unwrap();
        let registry_path = temp_dir.path().join("links.json");
        let registry = LinkRegistry::new(registry_path);
        (temp_dir, registry)
    }

    #[tokio::test]
    async fn overlapping_deletions_cannot_publish_stale_link_snapshots() {
        check_serialized_deletion(false).await;
    }

    #[tokio::test]
    async fn abandoned_save_waiter_retains_registry_mutation_until_actual_write_settles() {
        check_serialized_deletion(true).await;
    }

    async fn check_serialized_deletion(abandon_waiter: bool) {
        let (temp, registry) = setup_registry().await;
        for model in ["original", "outq2"] {
            registry
                .register(create_link_entry(
                    model,
                    temp.path().join(model),
                    temp.path().join(format!("app-{model}")),
                    LinkType::Symlink,
                    "fixture",
                    None,
                ))
                .await
                .unwrap();
        }
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *registry.save_barrier.lock().unwrap() = Some(Arc::new(SaveBarrier {
            entered: std::sync::Mutex::new(Some(entered)),
            release: std::sync::Mutex::new(wait),
        }));
        let first_registry = registry.clone();
        let first =
            tokio::spawn(async move { first_registry.remove_all_for_model("original").await });
        tokio::time::timeout(std::time::Duration::from_secs(5), ready)
            .await
            .unwrap()
            .unwrap();
        if abandon_waiter {
            first.abort();
        }
        let second = registry.remove_all_for_model("outq2");
        tokio::pin!(second);
        let second_pending = futures::poll!(&mut second).is_pending();
        let second_queued_before_mutation = registry.get_links_for_model("outq2").await.len() == 1;
        release.send(()).unwrap();
        let first_outcome = first.await;
        second.await.unwrap();
        if abandon_waiter {
            assert!(first_outcome.unwrap_err().is_cancelled());
        } else {
            assert_eq!(first_outcome.unwrap().unwrap().len(), 1);
        }
        assert!(second_pending);
        assert!(
            second_queued_before_mutation,
            "a later deletion mutated the registry while the earlier write was still unsettled"
        );
        let reopened = LinkRegistry::new(temp.path().join("links.json"));
        reopened.load().await.unwrap();
        assert_eq!(
            reopened.count().await,
            0,
            "old saves must not restore deleted link entries"
        );
        assert!(reopened.get_links_for_model("original").await.is_empty());
        assert!(reopened.get_links_for_model("outq2").await.is_empty());
    }

    #[tokio::test]
    async fn test_register_and_get() {
        let (_temp, registry) = setup_registry().await;

        let entry = create_link_entry(
            "model1",
            "/library/model1/file.gguf",
            "/app/models/file.gguf",
            LinkType::Symlink,
            "test-runtime",
            Some("0.6.0"),
        );

        registry.register(entry.clone()).await.unwrap();

        // Get by target
        let retrieved = registry.get_by_target(&entry.target).await;
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().model_id, "model1");

        // Get by model
        let links = registry.get_links_for_model("model1").await;
        assert_eq!(links.len(), 1);
    }

    #[tokio::test]
    async fn test_unregister() {
        let (_temp, registry) = setup_registry().await;

        let entry = create_link_entry(
            "model1",
            "/library/model1/file.gguf",
            "/app/models/file.gguf",
            LinkType::Symlink,
            "test-runtime",
            None,
        );

        registry.register(entry.clone()).await.unwrap();
        assert_eq!(registry.count().await, 1);

        registry.unregister(&entry.target).await.unwrap();
        assert_eq!(registry.count().await, 0);
    }

    #[tokio::test]
    async fn test_remove_all_for_model() {
        let (_temp, registry) = setup_registry().await;

        // Register multiple links for same model
        for i in 0..3 {
            let entry = create_link_entry(
                "model1",
                format!("/library/model1/file{}.gguf", i),
                format!("/app/models/file{}.gguf", i),
                LinkType::Symlink,
                "test-runtime",
                None,
            );
            registry.register(entry).await.unwrap();
        }

        assert_eq!(registry.count().await, 3);

        let removed = registry.remove_all_for_model("model1").await.unwrap();
        assert_eq!(removed.len(), 3);
        assert_eq!(registry.count().await, 0);
    }

    #[tokio::test]
    async fn test_persistence() {
        let temp_dir = TempDir::new().unwrap();
        let registry_path = temp_dir.path().join("links.json");

        // Create and populate registry
        {
            let registry = LinkRegistry::new(&registry_path);
            let entry = create_link_entry(
                "model1",
                "/library/model1/file.gguf",
                "/app/models/file.gguf",
                LinkType::Symlink,
                "test-runtime",
                None,
            );
            registry.register(entry).await.unwrap();
        }

        // Create new registry and load
        {
            let registry = LinkRegistry::new(&registry_path);
            registry.load().await.unwrap();
            assert_eq!(registry.count().await, 1);
        }
    }

    #[tokio::test]
    async fn test_get_links_for_app() {
        let (_temp, registry) = setup_registry().await;

        let entry1 = create_link_entry(
            "model1",
            "/lib/m1",
            "/app1/m1",
            LinkType::Symlink,
            "app1",
            None,
        );
        let entry2 = create_link_entry(
            "model2",
            "/lib/m2",
            "/app2/m2",
            LinkType::Symlink,
            "app2",
            None,
        );

        registry.register(entry1).await.unwrap();
        registry.register(entry2).await.unwrap();

        let app1_links = registry.get_links_for_app("app1").await;
        assert_eq!(app1_links.len(), 1);
        assert_eq!(app1_links[0].model_id, "model1");
    }
}

/// Whether `source` (a library path) is a placed payload whose volume is
/// unreachable now.
fn archived_offline(source: &Path) -> bool {
    !source.exists() && crate::model_library::volumes::placement::placed_payload(source).is_some()
}
