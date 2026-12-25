//! The client's one Hugging Face store.
//!
//! The application attaches `shared-resources/cache/search.sqlite`; a client
//! used on its own keeps the same store in its cache directory. Before first
//! use, the cache files earlier builds wrote there are imported.

use super::HuggingFaceClient;
use crate::model_library::HfSearchCache;
use std::sync::Arc;

/// The store, once it is ready; `None` when it could not be opened.
pub(super) type ReadyStore = Arc<tokio::sync::OnceCell<Option<Arc<HfSearchCache>>>>;

const STORE_FILE: &str = "search.sqlite";

impl HuggingFaceClient {
    /// The store, or `None` when it is unavailable: Hugging Face is then
    /// asked every time and nothing is kept.
    pub(super) async fn store(&self) -> Option<Arc<HfSearchCache>> {
        self.ready_store
            .get_or_init(|| async {
                let attached = self.search_cache.clone();
                let cache_dir = self.cache_dir.clone();
                let lifetime = self.store_lifetime.clone();
                let ready = self.store_lifetime.spawn_blocking(move || {
                    let store = match attached {
                        Some(store) => store,
                        None => Arc::new(HfSearchCache::with_config_and_store_lifetime(
                            cache_dir.join(STORE_FILE),
                            Default::default(),
                            lifetime,
                        )?),
                    };
                    // Files that could not be imported stay for the next start.
                    match super::legacy_cache::import(&cache_dir, &store) {
                        Ok(imported) if imported.records == 0 => {}
                        Ok(_) => {
                            if let Err(error) = super::cache_bound::enforce(&store) {
                                tracing::warn!(%error, "Hugging Face cache size bound not enforced");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "Earlier Hugging Face cache files not imported");
                        }
                    }
                    crate::Result::Ok(store)
                });
                match ready.await {
                    Ok(Ok(store)) => Some(store),
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "Hugging Face cache unavailable");
                        None
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Hugging Face cache could not be prepared");
                        None
                    }
                }
            })
            .await
            .clone()
    }

    /// Run `work` on the store off the async threads. `None` without a store,
    /// or when the work was lost.
    pub(super) async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&HfSearchCache) -> T + Send + 'static,
    ) -> Option<T> {
        let store = self.store().await?;
        self.store_lifetime
            .spawn_blocking(move || work(&store))
            .await
            .map_err(|error| tracing::warn!(%error, "Hugging Face cache work was lost"))
            .ok()
    }

    /// The store, from another handle when the client has its own.
    #[cfg(test)]
    pub(crate) fn test_store(&self) -> Arc<HfSearchCache> {
        self.search_cache.clone().unwrap_or_else(|| {
            Arc::new(HfSearchCache::new(self.cache_dir.join(STORE_FILE)).unwrap())
        })
    }

    /// Whether the store, once in use, holds `repo_id`'s tree.
    pub(super) fn has_stored_tree(&self, repo_id: &str) -> bool {
        self.ready_store
            .get()
            .and_then(Option::as_ref)
            .or(self.search_cache.as_ref())
            .is_some_and(|store| matches!(store.read_tree(repo_id, "main"), Ok(Some(_))))
    }

    /// Keep nothing: the application's store could not be opened, and a
    /// second one must not take its place.
    pub(crate) fn disable_store(&mut self) {
        self.search_cache = None;
        self.ready_store = Arc::new(tokio::sync::OnceCell::new_with(Some(None)));
    }
}
