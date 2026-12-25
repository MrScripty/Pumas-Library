//! HuggingFace metadata fetching and model verification.
//!
//! Handles direct model info lookups, repository file tree retrieval,
//! metadata lookup by filename/hash, and candidate verification.

use super::types::{infer_pipeline_tag_from_config, HfFileEntry, HfSearchResult, HF_HUB_BASE};
use super::HuggingFaceClient;
use crate::error::{PumasError, Result};
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::companion_files::is_git_blob_oid;
use crate::model_library::hashing::compute_fast_hash;
use crate::model_library::hf_cache::{LearnedFrom, RepoWrite, TreeWrite};
use crate::model_library::naming::extract_base_name;
use crate::model_library::types::{
    DownloadRequest, HfMetadataResult, HfSearchParams, HfSeenWith, HuggingFaceEvidence,
    HuggingFaceModel, LfsFileInfo, RegularFileInfo, RepoFileTree, REPO_FILE_TREE_VERSION,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod model_info_cache;
#[cfg(test)]
pub(super) use model_info_cache::seed_test_detail_record;
pub(super) use model_info_cache::{
    admitted_detail, detail_record_evictable, is_detail_file_name, remaining_seconds,
    requested_pause, response_etag, Visibility, RECORD_LIMIT as DETAIL_RECORD_LIMIT,
};

#[derive(serde::Deserialize)]
struct HfModelInfoResponse {
    #[serde(flatten)]
    model: HfSearchResult,
    #[serde(default)]
    sha: Option<String>,
}

impl HuggingFaceClient {
    async fn compute_fast_hash_async(path: PathBuf) -> Option<String> {
        tokio::task::spawn_blocking(move || compute_fast_hash(&path).ok())
            .await
            .ok()
            .flatten()
    }

    pub(crate) async fn get_model_snapshot(
        &self,
        repo_id: &str,
    ) -> Result<(HuggingFaceModel, HuggingFaceEvidence)> {
        self.get_model_snapshot_at_revision(repo_id, &DownloadRevision::legacy_main())
            .await
    }

    pub(crate) async fn get_model_snapshot_at_revision(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<(HuggingFaceModel, HuggingFaceEvidence)> {
        let result = self.fetch_model_info_response(repo_id, revision).await?;
        let evidence = Self::build_huggingface_evidence(repo_id, &result);
        let model = Self::convert_search_result(result);
        Ok((model, evidence))
    }

    pub(crate) async fn resolve_download_revision(
        &self,
        repo_id: &str,
        selector: Option<&str>,
    ) -> Result<DownloadRevision> {
        validate_hf_repo_id(repo_id)?;
        let selector = match selector {
            Some(value) => validate_revision_selector(value)?,
            None => "main",
        };
        let encoded_selector = urlencoding::encode(selector);
        let url = format!(
            "{}/api/models/{repo_id}/revision/{encoded_selector}",
            self.hub_base_url()
        );
        let response = self.fetch_model_info_url(repo_id, url).await?;
        if response.model.model_id.trim() != repo_id {
            return Err(PumasError::Validation {
                field: "repo_id".to_string(),
                message: "HuggingFace revision response identified a different repository"
                    .to_string(),
            });
        }
        let commit = response
            .sha
            .as_deref()
            .ok_or_else(|| PumasError::Validation {
                field: "revision".to_string(),
                message: "HuggingFace revision response did not identify an immutable commit"
                    .to_string(),
            })?;
        let resolved =
            DownloadRevision::from_commit(commit.trim()).map_err(|_| PumasError::Validation {
                field: "revision".to_string(),
                message: "HuggingFace revision response did not contain a valid immutable commit"
                    .to_string(),
            })?;
        if DownloadRevision::from_commit(selector).is_ok_and(|requested| requested != resolved) {
            return Err(PumasError::Validation {
                field: "revision".to_string(),
                message:
                    "HuggingFace revision response contradicted the requested immutable commit"
                        .to_string(),
            });
        }
        Ok(resolved)
    }

    async fn fetch_model_info_response(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<HfSearchResult> {
        validate_hf_repo_id(repo_id)?;
        let url = match revision.as_persisted() {
            Some(commit) => format!(
                "{}/api/models/{}/revision/{}",
                self.hub_base_url(),
                repo_id,
                commit
            ),
            None => format!("{}/models/{}", self.api_base_url(), repo_id),
        };

        let response = self.fetch_model_info_url(repo_id, url).await?;
        if let Some(expected) = revision.as_persisted() {
            if response.model.model_id.trim() != repo_id {
                return Err(PumasError::Validation {
                    field: "repo_id".to_string(),
                    message: "HuggingFace revision response identified a different repository"
                        .to_string(),
                });
            }
            let actual = response.sha.as_deref().map(str::trim);
            if actual != Some(expected) {
                return Err(PumasError::Validation {
                    field: "revision".to_string(),
                    message: "HuggingFace revision response did not confirm the requested commit"
                        .to_string(),
                });
            }
        }
        Ok(response.model)
    }

    async fn fetch_model_info_url(
        &self,
        repo_id: &str,
        url: String,
    ) -> Result<HfModelInfoResponse> {
        let (response, _) = self.send_model_info_request(&url).await?;
        if !response.status().is_success() {
            return Err(model_info_status_error(response.status(), repo_id));
        }
        let bytes = response.bytes().await.map_err(model_info_transport_error)?;
        parse_model_info(&bytes)
    }

    /// Send one model-info request, with the token when one is set. The
    /// credential is read here, once, so the returned flag matches the request.
    async fn send_model_info_request(&self, url: &str) -> Result<(reqwest::Response, bool)> {
        let mut request = self.client.get(url);
        let auth = self.auth_header_value().await;
        let authenticated = auth.is_some();
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        let response = request.send().await.map_err(model_info_transport_error)?;
        Ok((response, authenticated))
    }

    pub(crate) fn build_huggingface_evidence(
        repo_id: &str,
        result: &HfSearchResult,
    ) -> HuggingFaceEvidence {
        let remote_kind = result
            .pipeline_tag
            .clone()
            .or_else(|| Self::infer_pipeline_tag_from_tags(&result.tags))
            .or_else(|| infer_pipeline_tag_from_config(result.config.as_ref()));
        let tags = (!result.tags.is_empty()).then(|| result.tags.clone());
        let architectures = result
            .config
            .as_ref()
            .map(|config| {
                config
                    .architectures
                    .iter()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty());
        let config_model_type = result
            .config
            .as_ref()
            .and_then(|config| config.model_type.as_ref())
            .map(|value| value.trim().to_lowercase())
            .filter(|value| !value.is_empty());

        HuggingFaceEvidence {
            repo_id: Some(repo_id.to_string()),
            captured_at: Some(chrono::Utc::now().to_rfc3339()),
            remote_kind: remote_kind.clone(),
            pipeline_tag: remote_kind,
            tags,
            architectures,
            config_model_type,
            sibling_filenames: None,
            selected_filenames: None,
            requested_model_type: None,
            requested_pipeline_tag: None,
            requested_quant: None,
        }
    }

    pub(crate) fn enrich_huggingface_evidence_for_download(
        evidence: &mut HuggingFaceEvidence,
        tree: &RepoFileTree,
        request: &DownloadRequest,
        selected_filenames: &[String],
    ) {
        evidence.sibling_filenames = Some(
            tree.lfs_files
                .iter()
                .map(|file| file.filename.clone())
                .chain(tree.regular_files.iter().cloned())
                .collect(),
        );
        evidence.selected_filenames = Some(selected_filenames.to_vec());
        evidence.requested_model_type = request.model_type.clone();
        evidence.requested_pipeline_tag = request.pipeline_tag.clone();
        evidence.requested_quant = request.quant.clone();
        evidence.captured_at = Some(chrono::Utc::now().to_rfc3339());
    }

    /// Obtain model details with upstream revalidation, preserving explicit refetch.
    /// Anonymous calls send the stored validator; calls with a token do not.
    pub async fn get_model_info(&self, repo_id: &str) -> Result<HuggingFaceModel> {
        self.get_model_info_observation(repo_id, true).await
    }

    /// Obtain advisory model details without a request when they are known:
    /// from an earlier lookup, or a search that listed the model, until a
    /// search sees the repository change. This does not resolve a download
    /// revision or authorize model execution. Use `get_model_info` to refetch.
    pub async fn get_model_info_cached(&self, repo_id: &str) -> Result<HuggingFaceModel> {
        self.get_model_info_observation(repo_id, false).await
    }

    /// Get repository file tree with LFS information.
    ///
    /// Results are reused until the HF cache size bound evicts them, or a
    /// search reports the repository changed.
    pub async fn get_repo_files(&self, repo_id: &str) -> Result<RepoFileTree> {
        self.get_repo_files_at_revision(repo_id, &DownloadRevision::legacy_main())
            .await
    }

    pub(crate) async fn get_repo_files_at_revision(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<RepoFileTree> {
        self.repo_files_at_revision(repo_id, revision, true).await
    }

    /// Fetch the tree from the Hub, bypassing a cached entry, and cache it.
    /// Used when a cached entry lacks the regular-file hashes a caller needs.
    pub(crate) async fn refresh_repo_files_at_revision(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Result<RepoFileTree> {
        self.repo_files_at_revision(repo_id, revision, false).await
    }

    async fn repo_files_at_revision(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
        use_cache: bool,
    ) -> Result<RepoFileTree> {
        self.repo_files_at_revision_observed(repo_id, revision, use_cache, None, false)
            .await
            .map(|(tree, _)| tree)
    }

    /// The tree and how it was seen: the stored tag on a cache hit (`None`
    /// for a tree cached before tags existed), else how this request was sent.
    /// `changed_at` is when the caller saw the repository last change; a
    /// cached tree from before then is fetched again. An `optional` tree is
    /// not asked for while Hugging Face wants a pause.
    pub(super) async fn repo_files_at_revision_observed(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
        use_cache: bool,
        changed_at: Option<chrono::DateTime<chrono::Utc>>,
        optional: bool,
    ) -> Result<(RepoFileTree, Option<HfSeenWith>)> {
        // The ID names both the cache record and the authenticated API path.
        validate_hf_repo_id(repo_id)?;
        let cached = if use_cache {
            self.stored_repo_tree(repo_id, revision).await
        } else {
            None
        };
        if let Some(cached) = &cached {
            // Reused until evicted, whatever its age. A branch tree is
            // fetched again once a search saw the repository change after
            // it was cached; a tree at a commit cannot change.
            if revision.as_persisted().is_some()
                || !self
                    .tree_changed_upstream(repo_id, &cached.tree, changed_at)
                    .await
            {
                return Ok((cached.tree.clone(), cached.seen_with));
            }
        }

        // Fetch from API
        let url = format!(
            "{}/api/models/{}/tree/{}?recursive=true",
            self.hub_base_url(),
            repo_id,
            revision.as_str()
        );

        let mut request = self.client.get(&url);
        let auth = self.auth_header_value().await;
        let seen_with = HfSeenWith::from_auth(auth.as_ref());
        let source = self.pause_source(seen_with);
        if optional {
            if let Some(seconds) = self.paused_for(source.clone()).await {
                return Err(PumasError::RateLimited {
                    service: "huggingface".into(),
                    retry_after_secs: Some(seconds),
                });
            }
        }
        // Ask only whether it changed when both the stored tree and this
        // request are anonymous: a validator learned with a token is not sent.
        let known = cached
            .filter(|cached| auth.is_none() && cached.seen_with == Some(HfSeenWith::Anonymous));
        let known = known.and_then(|cached| Some((cached.etag?, cached.tree)));
        if let Some((etag, _)) = &known {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }

        let response = request.send().await.map_err(|e| PumasError::Network {
            message: format!("Failed to fetch repo tree: {}", e),
            cause: None,
        })?;
        self.record_pause(source, &response).await;

        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            if let Some((etag, mut tree)) = known {
                tree.cached_at = chrono::Utc::now().to_rfc3339();
                self.store_repo_tree(&tree, revision, seen_with, Some(etag))
                    .await;
                return Ok((tree, Some(seen_with)));
            }
        }

        // The Hub answers an unknown repository or revision with 404, and a
        // repository the request cannot see (private, or removed) with 401
        // and the same error code; both mean it does not find it.
        let hub_error_code = response
            .headers()
            .get("x-error-code")
            .and_then(|value| value.to_str().ok());
        if response.status() == reqwest::StatusCode::NOT_FOUND
            || matches!(hub_error_code, Some("RepoNotFound" | "RevisionNotFound"))
        {
            return Err(PumasError::NotFound {
                resource: format!(
                    "Hugging Face repository {repo_id} at revision {}",
                    revision.as_str()
                ),
            });
        }
        if !response.status().is_success() {
            return Err(PumasError::Network {
                message: format!("HuggingFace API returned {}", response.status()),
                cause: None,
            });
        }

        let etag = model_info_cache::response_etag(response.headers());
        let files: Vec<HfFileEntry> = response.json().await.map_err(|e| PumasError::Json {
            message: format!("Failed to parse file tree: {}", e),
            source: None,
        })?;

        // Separate LFS and regular files
        let mut lfs_files = Vec::new();
        let mut regular_files = Vec::new();
        let mut regular_file_details = Vec::new();

        for file in files {
            // Skip directory entries returned by recursive tree listing
            if file.entry_type.as_deref() == Some("directory") {
                continue;
            }
            if let Some(lfs) = file.lfs {
                lfs_files.push(LfsFileInfo {
                    filename: file.path,
                    size: lfs.size,
                    sha256: lfs.oid,
                });
            } else {
                if let (Some(size), Some(oid)) = (file.size, file.oid.as_deref()) {
                    if is_git_blob_oid(oid) {
                        regular_file_details.push(RegularFileInfo {
                            filename: file.path.clone(),
                            size,
                            git_oid: oid.to_ascii_lowercase(),
                        });
                    }
                }
                regular_files.push(file.path);
            }
        }

        let tree = RepoFileTree {
            repo_id: repo_id.to_string(),
            lfs_files,
            regular_files,
            regular_file_details: Some(regular_file_details),
            cached_at: chrono::Utc::now().to_rfc3339(),
            last_modified: None, // Would need separate API call to get this
            cache_version: REPO_FILE_TREE_VERSION,
        };

        self.store_repo_tree(&tree, revision, seen_with, etag).await;

        Ok((tree, Some(seen_with)))
    }

    /// What a pause Hugging Face asks for applies to: this API address and
    /// access.
    pub(super) fn pause_source(&self, seen_with: HfSeenWith) -> String {
        format!("{} {}", self.api_base_url(), seen_with.as_str())
    }

    /// How many more seconds Hugging Face wants no requests from `source`.
    pub(super) async fn paused_for(&self, source: String) -> Option<u64> {
        let now = chrono::Utc::now();
        self.with_store(move |store| store.cooldown(&source, now).ok().flatten())
            .await
            .flatten()
            .map(|until| remaining_seconds(until, now))
    }

    /// Record the pause `response` asks for, or that there is none any more.
    /// Returns its seconds.
    pub(super) async fn record_pause(
        &self,
        source: String,
        response: &reqwest::Response,
    ) -> Option<u64> {
        let limited = response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS;
        let now = chrono::Utc::now();
        let pause = requested_pause(response.headers(), limited, now);
        let recorded = self
            .with_store(move |store| {
                let until = pause.map(|(until, _)| until);
                if until.is_some() || store.cooldown(&source, now)?.is_some() {
                    store.set_cooldown(&source, until)?;
                }
                Result::Ok(())
            })
            .await;
        if let Some(Err(error)) = recorded {
            tracing::warn!(%error, "Failed to record Hugging Face's rate limit");
        }
        pause.map(|(_, seconds)| seconds)
    }

    /// The stored tree, if this build can read it and its format is current.
    /// The store is advisory: anything else is a miss, so the caller fetches
    /// it again instead of failing the download.
    async fn stored_repo_tree(
        &self,
        repo_id: &str,
        revision: &DownloadRevision,
    ) -> Option<CachedRepoTree> {
        let (repo_id, revision) = (repo_id.to_string(), revision.as_str().to_string());
        self.with_store(move |store| {
            let stored = store
                .read_tree(&repo_id, &revision)
                .map_err(|error| tracing::warn!(%error, "Repository tree cache unavailable"))
                .ok()??;
            let tree: RepoFileTree = serde_json::from_str(&stored.json)
                .map_err(|error| {
                    tracing::warn!(repo_id, %error, "Ignoring unreadable repository tree");
                })
                .ok()?;
            (tree.cache_version >= REPO_FILE_TREE_VERSION).then_some(CachedRepoTree {
                tree,
                seen_with: stored.seen_with,
                etag: stored.etag,
            })
        })
        .await
        .flatten()
    }

    /// Keep a tree for later. A failure costs only a later request.
    async fn store_repo_tree(
        &self,
        tree: &RepoFileTree,
        revision: &DownloadRevision,
        seen_with: HfSeenWith,
        etag: Option<String>,
    ) {
        let (tree, revision) = (tree.clone(), revision.as_str().to_string());
        let stored = self
            .with_store(move |store| {
                put_repo_tree(store, &tree, &revision, seen_with, etag.as_deref())
            })
            .await;
        match stored {
            Some(Ok(())) => self.enforce_cache_bound().await,
            Some(Err(error)) => {
                tracing::warn!(%error, "Repository tree not cached; it stays usable now");
            }
            None => {}
        }
    }

    /// Store a tree as if Hugging Face had answered with it. `revision` is a
    /// commit, or `main` for the branch.
    #[cfg(test)]
    pub(crate) fn seed_test_tree(&self, revision: &str, tree: &RepoFileTree) {
        put_repo_tree(
            &self.test_store(),
            tree,
            revision,
            HfSeenWith::Anonymous,
            None,
        )
        .unwrap();
    }

    /// Whether `repo_id` changed after `tree` was cached, as the caller saw
    /// (`changed_at`) or a search recorded. A tree with no readable cache
    /// time counts as changed.
    async fn tree_changed_upstream(
        &self,
        repo_id: &str,
        tree: &RepoFileTree,
        changed_at: Option<chrono::DateTime<chrono::Utc>>,
    ) -> bool {
        match chrono::DateTime::parse_from_rfc3339(&tree.cached_at) {
            Ok(at) => {
                let at = at.with_timezone(&chrono::Utc);
                changed_at.is_some_and(|changed| changed > at)
                    || self.changed_upstream_since(repo_id, at).await
            }
            Err(_) => true,
        }
    }

    /// Look up model metadata by filename and optional file path.
    ///
    /// Uses a hybrid approach:
    /// 1. Search by base filename
    /// 2. Compute fast hash for top candidates
    /// 3. Verify with LFS SHA256 if available
    ///
    /// # Arguments
    ///
    /// * `filename` - Model filename
    /// * `file_path` - Optional local file path for hash verification
    /// * `timeout` - Request timeout
    pub async fn lookup_metadata(
        &self,
        filename: &str,
        file_path: Option<&Path>,
        _timeout: Option<Duration>,
    ) -> Result<Option<HfMetadataResult>> {
        let base_name = extract_base_name(filename);

        // Search for candidates
        let params = HfSearchParams {
            query: base_name.clone(),
            limit: Some(5),
            ..Default::default()
        };

        let candidates = self.search(&params).await?;

        if candidates.is_empty() {
            return Ok(None);
        }

        // If we have a local file, try to verify by hash
        if let Some(path) = file_path {
            // Compute fast hash for filtering
            let fast_hash = Self::compute_fast_hash_async(path.to_path_buf()).await;

            // Try to match against top candidates
            for candidate in candidates.iter().take(2) {
                if let Ok(Some(result)) = self
                    .verify_candidate(&candidate.repo_id, filename, path, fast_hash.as_deref())
                    .await
                {
                    return Ok(Some(self.hydrate_lookup_metadata(result).await?));
                }
            }
        }

        // Fall back to best filename match
        let best_match = &candidates[0];
        let confidence = Self::compute_filename_confidence(&base_name, &best_match.name);

        let result = HfMetadataResult {
            repo_id: best_match.repo_id.clone(),
            official_name: Some(best_match.name.clone()),
            family: None, // Would need more analysis
            model_type: Some(best_match.kind.clone()),
            subtype: None,
            variant: None,
            precision: None,
            tags: vec![],
            base_model: None,
            download_url: Some(format!(
                "{}/{}/resolve/main/{}",
                HF_HUB_BASE, best_match.repo_id, filename
            )),
            release_date: best_match.release_date.clone(),
            model_card_json: best_match
                .model_card
                .as_ref()
                .and_then(|card| serde_json::to_string(card).ok()),
            license_status: best_match
                .license
                .clone()
                .or_else(|| Some("license_unknown".to_string())),
            description: None,
            match_confidence: confidence,
            match_method: if confidence > 0.9 {
                "filename_exact"
            } else {
                "filename_fuzzy"
            }
            .to_string(),
            // A name never identifies bytes: every filename match is a
            // candidate the caller must confirm.
            requires_confirmation: true,
            hash_mismatch: false,
            matched_filename: Some(filename.to_string()),
            pending_full_verification: true,
            fast_hash: None,
            expected_sha256: None,
        };
        Ok(Some(self.hydrate_lookup_metadata(result).await?))
    }

    /// Only the selected advisory match is hydrated. The cached observation
    /// supplies descriptive fields, never artifact hashes or revision admission.
    async fn hydrate_lookup_metadata(
        &self,
        mut result: HfMetadataResult,
    ) -> Result<HfMetadataResult> {
        let model = self.get_model_info_cached(&result.repo_id).await?;
        result.official_name = Some(model.name);
        result.model_type = Some(model.kind);
        result.release_date = model.release_date;
        result.model_card_json = model
            .model_card
            .as_ref()
            .and_then(|card| serde_json::to_string(card).ok());
        result.license_status = model
            .license
            .or_else(|| Some("license_unknown".to_string()));
        Ok(result)
    }

    /// Verify a candidate repository against a local file.
    async fn verify_candidate(
        &self,
        repo_id: &str,
        filename: &str,
        _file_path: &Path,
        fast_hash: Option<&str>,
    ) -> Result<Option<HfMetadataResult>> {
        // Get repo files to find LFS hash
        let tree = self.get_repo_files(repo_id).await?;

        // Find matching file
        let matching_file = tree.lfs_files.iter().find(|f| {
            f.filename == filename
                || f.filename.ends_with(filename)
                || filename.ends_with(&f.filename)
        });

        if let Some(lfs_file) = matching_file {
            // We have an LFS file with SHA256
            // For now, just return it as a potential match
            // Full verification would require reading the entire file

            return Ok(Some(HfMetadataResult {
                repo_id: repo_id.to_string(),
                official_name: None,
                family: None,
                model_type: None,
                subtype: None,
                variant: None,
                precision: None,
                tags: vec![],
                base_model: None,
                download_url: Some(format!(
                    "{}/{}/resolve/main/{}",
                    HF_HUB_BASE, repo_id, lfs_file.filename
                )),
                release_date: None,
                model_card_json: None,
                license_status: Some("license_unknown".to_string()),
                description: None,
                match_confidence: 0.8,
                match_method: "lfs_match".to_string(),
                // Only the name was compared, not the bytes.
                requires_confirmation: true,
                hash_mismatch: false,
                matched_filename: Some(lfs_file.filename.clone()),
                pending_full_verification: true,
                fast_hash: fast_hash.map(String::from),
                expected_sha256: Some(lfs_file.sha256.clone()),
            }));
        }

        Ok(None)
    }

    /// Compute filename match confidence.
    pub(super) fn compute_filename_confidence(query: &str, candidate: &str) -> f64 {
        let query_lower = query.to_lowercase();
        let candidate_lower = candidate.to_lowercase();

        if query_lower == candidate_lower {
            return 1.0;
        }

        if candidate_lower.contains(&query_lower) || query_lower.contains(&candidate_lower) {
            return 0.8;
        }

        // Simple word overlap score
        let query_words: std::collections::HashSet<_> =
            query_lower.split(|c: char| !c.is_alphanumeric()).collect();
        let candidate_words: std::collections::HashSet<_> = candidate_lower
            .split(|c: char| !c.is_alphanumeric())
            .collect();

        let intersection = query_words.intersection(&candidate_words).count();
        let union = query_words.union(&candidate_words).count();

        if union > 0 {
            intersection as f64 / union as f64
        } else {
            0.0
        }
    }
}

/// Store `tree`, and its repository in the catalog if nothing is known of it.
fn put_repo_tree(
    store: &crate::model_library::HfSearchCache,
    tree: &RepoFileTree,
    revision: &str,
    seen_with: HfSeenWith,
    etag: Option<&str>,
) -> Result<()> {
    let now = chrono::Utc::now();
    let model = HuggingFaceClient::model_from_tree(tree);
    store.store_tree(
        &TreeWrite {
            repo_id: &tree.repo_id,
            revision,
            json: &serde_json::to_string(tree)?,
            etag,
            seen_with: Some(seen_with),
            cached_at: now,
        },
        &RepoWrite {
            model: &model,
            download_options: None,
            seen_with: Some(seen_with),
            facts: None,
            learned_from: LearnedFrom::Tree,
            observed_at: Some(now),
        },
    )
}

fn model_info_transport_error(e: reqwest::Error) -> PumasError {
    PumasError::Network {
        message: format!("HuggingFace API request failed: {}", e),
        cause: Some(e.to_string()),
    }
}

fn model_info_status_error(status: reqwest::StatusCode, repo_id: &str) -> PumasError {
    PumasError::Network {
        message: format!("HuggingFace API returned {} for repo {}", status, repo_id),
        cause: None,
    }
}

fn parse_model_info(bytes: &[u8]) -> Result<HfModelInfoResponse> {
    serde_json::from_slice(bytes).map_err(|e| PumasError::Json {
        message: format!("Failed to parse HuggingFace response: {}", e),
        source: None,
    })
}

pub(super) fn validate_hf_repo_id(repo_id: &str) -> Result<()> {
    let mut segments = repo_id.split('/');
    let owner = segments.next().unwrap_or_default();
    let name = segments.next().unwrap_or_default();
    let valid_segment = |segment: &str| {
        !segment.is_empty()
            && segment.len() <= 96
            && segment.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
            })
            && !segment.starts_with('-')
            && !segment.starts_with('.')
            && !segment.ends_with('-')
            && !segment.ends_with('.')
            && !segment.contains("..")
            && !segment.contains("--")
    };
    if segments.next().is_none()
        && valid_segment(owner)
        && valid_segment(name)
        && !name.to_ascii_lowercase().ends_with(".git")
    {
        Ok(())
    } else {
        Err(PumasError::Validation {
            field: "repo_id".to_string(),
            message: "HuggingFace repository ID must be a valid owner/name identifier".to_string(),
        })
    }
}

fn validate_revision_selector(selector: &str) -> Result<&str> {
    if selector.is_empty()
        || selector.trim() != selector
        || selector.len() > 1024
        || selector.chars().any(char::is_control)
        || matches!(selector, "." | "..")
    {
        Err(PumasError::Validation {
            field: "revision".to_string(),
            message: "HuggingFace revision selector is invalid".to_string(),
        })
    } else {
        Ok(selector)
    }
}

/// A stored repository tree and what is recorded about it.
struct CachedRepoTree {
    tree: RepoFileTree,
    /// `None` for a tree cached before tags existed.
    seen_with: Option<HfSeenWith>,
    etag: Option<String>,
}

/// A tree file from an earlier build; `seen_with` is absent on older ones.
#[derive(serde::Deserialize)]
pub(super) struct ReadRepoFileTree {
    #[serde(flatten)]
    pub(super) tree: RepoFileTree,
    // Lenient: a tag value from a later build reads as not recorded instead
    // of making the whole tree unreadable.
    #[serde(default, deserialize_with = "lenient_seen_with")]
    pub(super) seen_with: Option<HfSeenWith>,
}

fn lenient_seen_with<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<HfSeenWith>, D::Error> {
    let value = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    Ok(value.as_deref().and_then(HfSeenWith::parse))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            assert!(
                bytes.len() < 8 * 1024,
                "fixture request exceeded header limit"
            );
            bytes.push(socket.read_u8().await.unwrap());
        }
        String::from_utf8(bytes).unwrap()
    }

    async fn serve_once(status: &str, body: String) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let status = status.to_string();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            request
        });
        (base_url, server)
    }

    fn upstream_row(
        repo: &str,
        last_modified: chrono::DateTime<chrono::Utc>,
    ) -> crate::models::HuggingFaceModel {
        crate::models::HuggingFaceModel {
            repo_id: repo.into(),
            name: repo.into(),
            developer: "acme".into(),
            kind: "text-generation".into(),
            formats: vec![],
            quants: vec![],
            download_options: vec![],
            url: String::new(),
            release_date: Some(last_modified.to_rfc3339()),
            model_card: None,
            license: None,
            downloads: None,
            total_size_bytes: None,
            quant_sizes: None,
            compatible_engines: vec![],
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: None,
            cached: false,
            seen_with: None,
        }
    }

    #[tokio::test]
    async fn a_cached_branch_tree_is_reused_at_any_age_until_a_search_saw_a_change() {
        let (base_url, server) = serve_once(
            "200 OK",
            r#"[{"type":"file","path":"config.json"}]"#.to_string(),
        )
        .await;
        let temp = TempDir::new().unwrap();
        let search = std::sync::Arc::new(
            crate::model_library::HfSearchCache::new(temp.path().join("search.sqlite")).unwrap(),
        );
        let mut client = HuggingFaceClient::new(temp.path().join("hf")).unwrap();
        client.set_test_download_base_url(base_url);
        client.set_search_cache(search.clone());
        client.get_repo_files("acme/model").await.unwrap();
        server.await.unwrap();
        // The fixture answered once and is gone: any further request fails.
        let stored = client
            .stored_repo_tree("acme/model", &DownloadRevision::legacy_main())
            .await
            .unwrap();
        let mut tree = stored.tree;
        tree.cached_at = (chrono::Utc::now() - chrono::TimeDelta::days(30)).to_rfc3339();
        client.seed_test_tree("main", &tree);
        // A month old, and a search saw a change from before it was cached.
        search
            .cache_repo_details(&upstream_row(
                "acme/model",
                chrono::Utc::now() - chrono::TimeDelta::days(31),
            ))
            .unwrap();
        assert_eq!(
            client
                .get_repo_files("acme/model")
                .await
                .unwrap()
                .regular_files,
            ["config.json"]
        );
        // A search saw a change after it was cached: fetched again (and the
        // gone fixture makes that fail).
        search
            .cache_repo_details(&upstream_row(
                "acme/model",
                chrono::Utc::now() - chrono::TimeDelta::days(1),
            ))
            .unwrap();
        assert!(client.get_repo_files("acme/model").await.is_err());
    }

    #[tokio::test]
    async fn corrupt_repo_tree_cache_is_a_miss_that_refetches_and_repairs() {
        let (base_url, server) = serve_once(
            "200 OK",
            r#"[{"type":"file","path":"config.json"},{"type":"file","path":"model.bin","lfs":{"oid":"abc","size":4}}]"#
                .to_string(),
        )
        .await;
        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);
        let mut old_format = RepoFileTree {
            repo_id: "acme/model".into(),
            lfs_files: Vec::new(),
            regular_files: vec!["old.json".into()],
            regular_file_details: None,
            cached_at: chrono::Utc::now().to_rfc3339(),
            last_modified: None,
            cache_version: REPO_FILE_TREE_VERSION - 1,
        };
        client.seed_test_tree("main", &old_format);
        let main = DownloadRevision::legacy_main();
        assert!(client.stored_repo_tree("acme/model", &main).await.is_none());
        old_format.cache_version = REPO_FILE_TREE_VERSION;
        client.seed_test_tree("main", &old_format);
        assert!(client.stored_repo_tree("acme/model", &main).await.is_some());
        rusqlite::Connection::open(temp.path().join("search.sqlite"))
            .unwrap()
            .execute("UPDATE repo_trees SET tree = '{not json'", [])
            .unwrap();
        assert!(client.stored_repo_tree("acme/model", &main).await.is_none());

        let tree = client.get_repo_files("acme/model").await.unwrap();

        assert!(server
            .await
            .unwrap()
            .starts_with("GET /api/models/acme/model/tree/main?recursive=true HTTP/1.1"));
        assert_eq!(tree.regular_files, ["config.json"]);
        assert_eq!(tree.lfs_files.len(), 1);
        let repaired = client.stored_repo_tree("acme/model", &main).await.unwrap();
        assert_eq!(repaired.tree.regular_files, ["config.json"]);
        assert_eq!(repaired.seen_with, Some(HfSeenWith::Anonymous));
    }

    #[tokio::test]
    async fn read_paths_refuse_invalid_repository_ids_before_any_request() {
        let temp = TempDir::new().unwrap();
        let client = HuggingFaceClient::new(temp.path()).unwrap();
        let pinned = DownloadRevision::from_commit(&"a".repeat(40)).unwrap();
        let is_repo_refusal = |error: PumasError| matches!(error, PumasError::Validation { ref field, .. } if field == "repo_id");
        for repo_id in ["model", "../model", "acme/model/../../x", "acme/model?x=1"] {
            assert!(is_repo_refusal(
                client.get_model_snapshot(repo_id).await.unwrap_err()
            ));
            assert!(is_repo_refusal(
                client
                    .get_model_snapshot_at_revision(repo_id, &pinned)
                    .await
                    .unwrap_err()
            ));
            assert!(is_repo_refusal(
                client.get_repo_files(repo_id).await.unwrap_err()
            ));
            assert!(is_repo_refusal(
                client
                    .get_repo_files_at_revision(repo_id, &pinned)
                    .await
                    .unwrap_err()
            ));
            assert!(is_repo_refusal(
                client.classify_repo_bundle(repo_id).await.unwrap_err()
            ));
            assert!(is_repo_refusal(
                client.get_download_details(repo_id, &[]).await.unwrap_err()
            ));
        }
    }

    #[tokio::test]
    async fn search_encodes_the_pipeline_tag_filter() {
        let (base_url, server) = serve_once("200 OK", "[]".to_string()).await;
        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);
        let params = HfSearchParams {
            query: "llama".into(),
            kind: Some("text-generation&author=evil".into()),
            ..Default::default()
        };

        assert!(client.search(&params).await.unwrap().is_empty());

        let request = server.await.unwrap();
        let request_line = request.lines().next().unwrap();
        assert!(
            request_line.contains("&pipeline_tag=text-generation%26author%3Devil "),
            "{request_line}"
        );
        assert!(!request_line.contains("&author="), "{request_line}");
    }

    #[tokio::test]
    async fn revision_resolver_encodes_selectors_and_returns_immutable_commit() {
        let commit = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";
        for (selector, encoded) in [
            (None, "main"),
            (Some("release-v1.2"), "release-v1.2"),
            (Some("feature/quantized"), "feature%2Fquantized"),
            (Some("percent%branch"), "percent%25branch"),
        ] {
            let (base_url, server) = serve_once(
                "200 OK",
                format!(r#"{{"modelId":"acme/model","sha":"{commit}"}}"#),
            )
            .await;
            let temp = TempDir::new().unwrap();
            let mut client = HuggingFaceClient::new(temp.path()).unwrap();
            client.set_test_download_base_url(base_url);

            let revision = client
                .resolve_download_revision("acme/model", selector)
                .await
                .unwrap();

            assert_eq!(revision.as_str(), commit);
            assert!(server.await.unwrap().starts_with(&format!(
                "GET /api/models/acme/model/revision/{encoded} HTTP/1.1"
            )));
        }
    }

    #[tokio::test]
    async fn revision_resolver_rejects_substitution_of_an_explicit_immutable_commit() {
        let requested = "a".repeat(40);
        let returned = "b".repeat(40);
        let (base_url, server) = serve_once(
            "200 OK",
            format!(r#"{{"modelId":"acme/model","sha":"{returned}"}}"#),
        )
        .await;
        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);
        let error = client
            .resolve_download_revision("acme/model", Some(&requested))
            .await
            .unwrap_err();
        assert!(
            matches!(error, PumasError::Validation { ref field, .. } if field == "revision"),
            "expected contradictory revision validation, got {error:?}"
        );
        assert!(server.await.unwrap().starts_with(&format!(
            "GET /api/models/acme/model/revision/{requested} HTTP/1.1"
        )));
    }

    #[tokio::test]
    async fn revision_resolver_rejects_invalid_inputs_and_untrusted_responses() {
        let temp = TempDir::new().unwrap();
        let client = HuggingFaceClient::new(temp.path()).unwrap();
        for (repo_id, selector) in [
            ("model", Some("main")),
            ("../model", Some("main")),
            ("acme/model", Some("")),
            ("acme/model", Some(" branch")),
            ("acme/model", Some("branch\nname")),
        ] {
            assert!(matches!(
                client.resolve_download_revision(repo_id, selector).await,
                Err(PumasError::Validation { .. })
            ));
        }

        for (status, body, expected_field) in [
            (
                "200 OK",
                r#"{"modelId":"acme/model"}"#.to_string(),
                Some("revision"),
            ),
            (
                "200 OK",
                r#"{"modelId":"acme/model","sha":"not-a-commit"}"#.to_string(),
                Some("revision"),
            ),
            (
                "200 OK",
                r#"{"modelId":"other/model","sha":"abcdefabcdefabcdefabcdefabcdefabcdefabcd"}"#
                    .to_string(),
                Some("repo_id"),
            ),
            ("404 Not Found", "{}".to_string(), None),
        ] {
            let (base_url, server) = serve_once(status, body).await;
            let temp = TempDir::new().unwrap();
            let mut client = HuggingFaceClient::new(temp.path()).unwrap();
            client.set_test_download_base_url(base_url);

            let error = client
                .resolve_download_revision("acme/model", Some("release/v1"))
                .await
                .unwrap_err();

            match expected_field {
                Some(expected) => assert!(
                    matches!(
                        error,
                        PumasError::Validation { ref field, .. } if field == expected
                    ),
                    "expected validation field {expected}, got {error:?}"
                ),
                None => assert!(matches!(error, PumasError::Network { .. })),
            }
            assert!(server
                .await
                .unwrap()
                .starts_with("GET /api/models/acme/model/revision/release%2Fv1 HTTP/1.1"));
        }
    }

    #[tokio::test]
    async fn pinned_snapshot_uses_revision_endpoint_and_requires_matching_sha() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let (base_url, server) = serve_once(
            "200 OK",
            format!(r#"{{"modelId":"acme/model","sha":"{commit}"}}"#),
        )
        .await;
        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);
        let revision = DownloadRevision::from_commit(commit).unwrap();

        let (model, evidence) = client
            .get_model_snapshot_at_revision("acme/model", &revision)
            .await
            .unwrap();

        assert_eq!(model.repo_id, "acme/model");
        assert_eq!(evidence.repo_id.as_deref(), Some("acme/model"));
        assert!(server.await.unwrap().starts_with(&format!(
            "GET /api/models/acme/model/revision/{commit} HTTP/1.1"
        )));
    }

    #[tokio::test]
    async fn legacy_snapshot_keeps_api_route_and_does_not_require_sha() {
        let (base_url, server) =
            serve_once("200 OK", r#"{"modelId":"acme/model"}"#.to_string()).await;
        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);

        let (model, _) = client.get_model_snapshot("acme/model").await.unwrap();

        assert_eq!(model.repo_id, "acme/model");
        assert!(server
            .await
            .unwrap()
            .starts_with("GET /models/acme/model HTTP/1.1"));
    }

    #[tokio::test]
    async fn pinned_snapshot_rejects_absent_or_mismatched_sha() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for body in [
            r#"{"modelId":"acme/model"}"#.to_string(),
            r#"{"modelId":"acme/model","sha":"ffffffffffffffffffffffffffffffffffffffff"}"#
                .to_string(),
        ] {
            let (base_url, server) = serve_once("200 OK", body).await;
            let temp = TempDir::new().unwrap();
            let mut client = HuggingFaceClient::new(temp.path()).unwrap();
            client.set_test_download_base_url(base_url);
            let revision = DownloadRevision::from_commit(commit).unwrap();

            let error = client
                .get_model_snapshot_at_revision("acme/model", &revision)
                .await
                .unwrap_err();

            assert!(matches!(error, PumasError::Validation { .. }));
            assert!(server.await.unwrap().starts_with(&format!(
                "GET /api/models/acme/model/revision/{commit} HTTP/1.1"
            )));
        }
    }

    #[tokio::test]
    async fn pinned_snapshot_rejects_contradicting_repo_and_upstream_failure() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        for (status, body, expected_validation) in [
            (
                "200 OK",
                format!(r#"{{"modelId":"other/model","sha":"{commit}"}}"#),
                true,
            ),
            ("404 Not Found", "{}".to_string(), false),
        ] {
            let (base_url, server) = serve_once(status, body).await;
            let temp = TempDir::new().unwrap();
            let mut client = HuggingFaceClient::new(temp.path()).unwrap();
            client.set_test_download_base_url(base_url);
            let revision = DownloadRevision::from_commit(commit).unwrap();

            let error = client
                .get_model_snapshot_at_revision("acme/model", &revision)
                .await
                .unwrap_err();

            if expected_validation {
                assert!(matches!(
                    error,
                    PumasError::Validation { ref field, .. } if field == "repo_id"
                ));
            } else {
                assert!(matches!(error, PumasError::Network { .. }));
            }
            assert!(server.await.unwrap().starts_with(&format!(
                "GET /api/models/acme/model/revision/{commit} HTTP/1.1"
            )));
        }
    }

    #[tokio::test]
    async fn pinned_repo_tree_uses_revision_specific_urls_and_caches() {
        let first = "1111111111111111111111111111111111111111";
        let second = "2222222222222222222222222222222222222222";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (commit, filename) in [(first, "first.gguf"), (second, "second.gguf")] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                assert!(request.starts_with(&format!(
                    "GET /api/models/acme/model/tree/{commit}?recursive=true HTTP/1.1"
                )));
                requests.push(request);
                let body = format!(
                    r#"[{{"path":"{filename}","type":"file","lfs":{{"oid":"{commit}","size":1}}}}]"#
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);
        let first_revision = DownloadRevision::from_commit(first).unwrap();
        let second_revision = DownloadRevision::from_commit(second).unwrap();

        let first_tree = client
            .get_repo_files_at_revision("acme/model", &first_revision)
            .await
            .unwrap();
        let cached_first_tree = client
            .get_repo_files_at_revision("acme/model", &first_revision)
            .await
            .unwrap();
        let second_tree = client
            .get_repo_files_at_revision("acme/model", &second_revision)
            .await
            .unwrap();

        assert_eq!(first_tree.lfs_files[0].filename, "first.gguf");
        assert_eq!(cached_first_tree.lfs_files[0].filename, "first.gguf");
        assert_eq!(second_tree.lfs_files[0].filename, "second.gguf");
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn resolved_main_stays_pinned_after_branch_moves() {
        let first = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let second = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let main_commit = std::sync::Arc::new(std::sync::Mutex::new(first.to_string()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server_main = main_commit.clone();
        let server = tokio::spawn(async move {
            let mut request_lines = Vec::new();
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_request(&mut socket).await;
                let request_line = request.lines().next().unwrap().to_string();
                let current_main = server_main.lock().unwrap().clone();
                let body = if request_line == "GET /api/models/acme/model/revision/main HTTP/1.1" {
                    format!(r#"{{"modelId":"acme/model","sha":"{current_main}"}}"#)
                } else if request_line
                    == format!("GET /api/models/acme/model/revision/{first} HTTP/1.1")
                {
                    format!(r#"{{"modelId":"acme/model","sha":"{first}"}}"#)
                } else if request_line
                    == format!("GET /api/models/acme/model/tree/{first}?recursive=true HTTP/1.1")
                {
                    format!(
                        r#"[{{"path":"from-{first}.gguf","type":"file","lfs":{{"oid":"{first}","size":1}}}}]"#
                    )
                } else {
                    panic!("request escaped resolved commit: {request_line}");
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                request_lines.push(request_line);
            }
            request_lines
        });

        let resolved: serde_json::Value = reqwest::Client::new()
            .get(format!("{base_url}/api/models/acme/model/revision/main"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let revision = DownloadRevision::from_commit(resolved["sha"].as_str().unwrap()).unwrap();
        *main_commit.lock().unwrap() = second.to_string();

        let temp = TempDir::new().unwrap();
        let mut client = HuggingFaceClient::new(temp.path()).unwrap();
        client.set_test_download_base_url(base_url);
        let (model, _) = client
            .get_model_snapshot_at_revision("acme/model", &revision)
            .await
            .unwrap();
        let tree = client
            .get_repo_files_at_revision("acme/model", &revision)
            .await
            .unwrap();

        assert_eq!(revision.as_str(), first);
        assert_eq!(model.repo_id, "acme/model");
        assert_eq!(tree.lfs_files[0].filename, format!("from-{first}.gguf"));
        let request_lines = server.await.unwrap();
        assert_eq!(
            request_lines,
            vec![
                "GET /api/models/acme/model/revision/main HTTP/1.1".to_string(),
                format!("GET /api/models/acme/model/revision/{first} HTTP/1.1"),
                format!("GET /api/models/acme/model/tree/{first}?recursive=true HTTP/1.1"),
            ]
        );
    }
}
