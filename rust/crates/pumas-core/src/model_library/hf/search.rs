//! HuggingFace model search with caching and enrichment.
//!
//! Provides search against the HuggingFace Hub API with transparent
//! SQLite caching, result enrichment with download options, and
//! conversion from API response types to internal model types. `answer` decides
//! whether Hugging Face or the local store answers.

use super::metadata::Visibility;
use super::types::{infer_pipeline_tag_from_config, HfSearchResult, HfSibling};
use super::HuggingFaceClient;
use crate::error::Result;
use crate::model_library::hf_cache::{
    CachedSearch, LearnedFrom, RepoFacts, RepoWrite, SearchWrite,
};
use crate::model_library::sharding::group_weight_files;
use crate::model_library::types::HfSeenWith;
use crate::model_library::types::{HfSearchParams, HuggingFaceModel, RepoFileTree};
use crate::models::{DownloadOption, FileGroup};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use tracing::{debug, warn};

mod answer;

pub(super) use answer::SearchCoordination;
use answer::SearchFailure;

const DEFAULT_SEARCH_LIMIT: usize = 20;
const MIN_QUANT_COVERAGE_GAP_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const MIN_EXPECTED_QUANT_COVERAGE_PERCENT: u64 = 90;

fn quant_token_regex() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:^|[._/-])((?:UD-)?(?:IQ\d+_[A-Z0-9_]+|Q\d+_[A-Z0-9_]+)|fp16|fp32|bf16|f16|f32|int8|int4)(?:$|[._/-])",
        )
        .ok()
    })
    .as_ref()
}

/// The quant a weight file's name carries, as search groups download choices
/// by it (`Q6_K_L`, never its prefix `Q6_K`).
///
/// The last one in the name counts: a model can have a quant in its own name
/// (`gemma-qat-q4_0-unquantized.Q4_K_M.gguf`). A name without one takes its
/// folder's (`Q4_K_M/model-00001-of-00003.gguf`).
///
/// A last `F16` or `F32` is no choice of search, since projectors carry it
/// too, but the quant before it is still not the file's.
pub(crate) fn file_quant_token(filename: &str) -> Option<&str> {
    let pattern = quant_token_regex()?;
    filename
        .rsplit('/')
        .find_map(|part| {
            let mut last = None;
            let mut from = 0;
            while let Some(quant) = pattern
                .captures_at(part, from)
                .and_then(|found| found.get(1))
            {
                // The separator after one quant can be the one before the next.
                from = quant.end();
                last = Some(quant.as_str());
            }
            last
        })
        .filter(|quant| {
            !["f16", "f32"]
                .iter()
                .any(|full| quant.eq_ignore_ascii_case(full))
        })
}

/// Whether a repository file belongs to a quant choice: its name carries
/// exactly that quant, or, when it carries no quant search knows, contains it.
pub(crate) fn file_carries_quant(filename: &str, quant: &str) -> bool {
    match file_quant_token(filename) {
        Some(token) => token.eq_ignore_ascii_case(quant),
        None => filename.contains(quant),
    }
}

fn quant_tag_regex() -> Option<&'static regex::Regex> {
    static RE: OnceLock<Option<regex::Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(?:(?:UD-)?(?:IQ\d+_[A-Z0-9_]+|Q\d+_[A-Z0-9_]+)|fp16|fp32|bf16|int8|int4)$",
        )
        .ok()
    })
    .as_ref()
}

fn quant_option_size_sum(download_options: &[DownloadOption]) -> u64 {
    download_options.iter().filter_map(|o| o.size_bytes).sum()
}

fn extract_license(
    tags: &[String],
    model_card: Option<&HashMap<String, serde_json::Value>>,
) -> Option<String> {
    if let Some(license) = model_card
        .and_then(|card| card.get("license"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(license.to_string());
    }

    tags.iter().find_map(|tag| {
        tag.strip_prefix("license:")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    })
}

fn likely_missing_quant_variants(
    quants: &[String],
    total_size_bytes: Option<u64>,
    download_options: &[DownloadOption],
) -> bool {
    if quants.is_empty() || download_options.is_empty() {
        return false;
    }

    // Quant-based GGUF options do not use file groups.
    if download_options.iter().any(|o| o.file_group.is_some()) {
        return false;
    }
    // If we already expose at least as many options as known quants,
    // low size coverage is likely due to auxiliary LFS files, not missing quants.
    if download_options.len() >= quants.len() {
        return false;
    }

    let Some(total) = total_size_bytes else {
        return false;
    };
    if total == 0 {
        return false;
    }

    let covered = quant_option_size_sum(download_options);
    if covered == 0 || covered >= total {
        return false;
    }

    let gap = total - covered;
    let coverage_percent = covered.saturating_mul(100) / total;

    gap > MIN_QUANT_COVERAGE_GAP_BYTES && coverage_percent < MIN_EXPECTED_QUANT_COVERAGE_PERCENT
}

/// One entry of a search answer.
#[derive(serde::Deserialize)]
struct ListedModel {
    #[serde(flatten)]
    model: HfSearchResult,
    // Read apart: a form this build does not know must not lose the search.
    #[serde(default)]
    private: serde_json::Value,
    #[serde(default)]
    gated: serde_json::Value,
    #[serde(default)]
    disabled: serde_json::Value,
    #[serde(default)]
    sha: Option<String>,
}

/// Hugging Face's answer to a search.
struct SearchPage {
    models: Vec<HuggingFaceModel>,
    /// What each entry says besides the model, in the same order.
    facts: Vec<RepoFacts>,
    seen_with: HfSeenWith,
    etag: Option<String>,
}

enum SearchReply {
    Page(SearchPage),
    /// The page the sent validator belongs to still stands.
    Unchanged,
}

/// The Hub's pipeline tag for a search's kind filter.
fn pipeline_tag(kind: &str) -> &str {
    match kind {
        "llm" => "text-generation",
        "reranker" => "text-ranking",
        "diffusion" => "text-to-image",
        "audio" => "automatic-speech-recognition",
        tag => tag,
    }
}

/// The tag for a repository row written from a search: `search` is how a
/// new search request was sent (`None` for a cache hit), `learned` how the
/// download details on the row were seen (see `enrich_models_observed`).
/// Anything learned with the token makes the row token-seen; `None` keeps
/// the row's existing tag when part of it comes from an untagged record or
/// no new search was sent.
fn row_seen_with(
    search: Option<HfSeenWith>,
    learned: Option<Option<HfSeenWith>>,
) -> Option<HfSeenWith> {
    match (search, learned) {
        (Some(HfSeenWith::Token), _) | (_, Some(Some(HfSeenWith::Token))) => {
            Some(HfSeenWith::Token)
        }
        (Some(HfSeenWith::Anonymous), None | Some(Some(HfSeenWith::Anonymous))) => {
            Some(HfSeenWith::Anonymous)
        }
        _ => None,
    }
}

impl HuggingFaceClient {
    /// The stored answer to this search, if there is one.
    async fn cached_search(&self, params: &HfSearchParams) -> Option<CachedSearch> {
        let params = params.clone();
        self.with_store(move |store| {
            store.cached_search(
                &params.query,
                params.kind.as_deref(),
                params.limit.unwrap_or(DEFAULT_SEARCH_LIMIT),
                params.offset.unwrap_or(0),
            )
        })
        .await?
        .unwrap_or_else(|error| {
            warn!("Search cache unavailable, asking Hugging Face: {error}");
            None
        })
    }

    /// Add download details to a stored answer, so extraction fixes reach
    /// repositories cached before them. No search was sent: a changed row
    /// keeps its observation time (and its place in the size bound's order),
    /// and its tag unless it now carries details learned with the token.
    async fn enrich_cached_search(
        &self,
        params: &HfSearchParams,
        models: Vec<HuggingFaceModel>,
    ) -> Vec<HuggingFaceModel> {
        let hydrate_limit = params.hydrate_limit.unwrap_or(models.len());
        let enriched = self.enrich_models_observed(&models, hydrate_limit).await;
        let mut changed = Vec::new();
        for (before, (after, learned)) in models.iter().zip(&enriched) {
            if learned.is_some()
                && (before.download_options != after.download_options
                    || before.total_size_bytes != after.total_size_bytes)
            {
                changed.push((after.clone(), row_seen_with(None, *learned)));
            }
        }
        if !changed.is_empty() {
            let rewritten = self
                .with_store(move |store| {
                    changed.iter().try_for_each(|(model, seen_with)| {
                        store.rewrite_repo_details_unobserved(model, *seen_with)
                    })
                })
                .await;
            if let Some(Err(error)) = rewritten {
                warn!("Failed to refresh cached repo details: {error}");
            }
            self.enforce_cache_bound().await;
        }
        enriched.into_iter().map(|(model, _)| model).collect()
    }

    /// Ask Hugging Face and store its answer. `cached` is the answer already
    /// held, whose validator is sent when it belongs to this same request;
    /// `source` names the API and access a cooldown applies to.
    async fn search_huggingface(
        &self,
        params: &HfSearchParams,
        cached: Option<CachedSearch>,
        source: String,
    ) -> std::result::Result<Vec<HuggingFaceModel>, SearchFailure> {
        let limit = params.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
        let url = self.search_url(params);
        // A validator learned with a token is never sent.
        let known = cached.filter(|cached| {
            cached.same_limit
                && cached.seen_with == Some(HfSeenWith::Anonymous)
                && cached.source_url.as_deref() == Some(url.as_str())
        });
        let etag = known.as_ref().and_then(|cached| cached.etag.clone());
        let page = match self.request_search(&url, etag.as_deref(), source).await? {
            SearchReply::Page(page) => page,
            SearchReply::Unchanged => {
                let Some(known) = known else {
                    return Err(SearchFailure::Status(reqwest::StatusCode::NOT_MODIFIED));
                };
                return Ok(self.confirm_search(params, url, known).await);
            }
        };

        // Enrich models with download options from cache or API
        let enriched = self
            .enrich_models_observed(&page.models, params.hydrate_limit.unwrap_or(limit))
            .await;
        let models = enriched.iter().map(|(model, _)| model.clone()).collect();

        let params = params.clone();
        let stored = self
            .with_store(move |store| {
                let observed_at = Some(chrono::Utc::now());
                let repo_ids: Vec<String> = enriched
                    .iter()
                    .map(|(model, _)| model.repo_id.clone())
                    .collect();
                let repos: Vec<RepoWrite<'_>> = enriched
                    .iter()
                    .zip(&page.facts)
                    .map(|((model, learned), facts)| RepoWrite {
                        model,
                        download_options: Some(&model.download_options),
                        seen_with: row_seen_with(Some(page.seen_with), *learned),
                        facts: Some(facts),
                        learned_from: LearnedFrom::Search,
                        observed_at,
                    })
                    .collect();
                store.record_search(
                    &SearchWrite {
                        query: &params.query,
                        kind: params.kind.as_deref(),
                        limit,
                        offset: params.offset.unwrap_or(0),
                        repo_ids: &repo_ids,
                        seen_with: Some(page.seen_with),
                        etag: page.etag.as_deref(),
                        source_url: page.etag.as_ref().map(|_| url.as_str()),
                    },
                    &repos,
                )
            })
            .await;
        match stored {
            Some(Ok(())) => self.enforce_cache_bound().await,
            Some(Err(error)) => warn!("Failed to cache search results: {error}"),
            None => {}
        }
        Ok(models)
    }

    /// Hugging Face confirmed `known`: record that, and answer with it as
    /// seen now.
    async fn confirm_search(
        &self,
        params: &HfSearchParams,
        url: String,
        known: CachedSearch,
    ) -> Vec<HuggingFaceModel> {
        let repo_ids: Vec<String> = known
            .models
            .iter()
            .map(|model| model.repo_id.clone())
            .collect();
        let confirmed = self
            .with_store(move |store| store.confirm_search(&url, known.searched_at, &repo_ids))
            .await;
        if let Some(Err(error)) = confirmed {
            warn!("Failed to record a confirmed search: {error}");
        }
        let now = chrono::Utc::now().to_rfc3339();
        self.enrich_cached_search(params, known.models)
            .await
            .into_iter()
            .map(|model| HuggingFaceModel {
                observed_at: Some(now.clone()),
                cached: false,
                seen_with: None,
                ..model
            })
            .collect()
    }

    /// The search request. `full`: last-modified times and file names;
    /// `config`: architectures; `cardData`: what a model lookup would add, so
    /// a listed model needs none.
    fn search_url(&self, params: &HfSearchParams) -> String {
        let mut url = format!(
            "{}/models?search={}&limit={}&offset={}&full=true&config=true&cardData=true",
            self.api_base_url(),
            urlencoding::encode(&params.query),
            params.limit.unwrap_or(DEFAULT_SEARCH_LIMIT),
            params.offset.unwrap_or(0)
        );
        if let Some(kind) = &params.kind {
            url.push_str(&format!(
                "&pipeline_tag={}",
                urlencoding::encode(pipeline_tag(kind))
            ));
        }
        url
    }

    /// Send a search. The credential is read once, so the reported tag
    /// matches the request; `etag` goes only with an anonymous one. A pause
    /// Hugging Face asks for is recorded for `source`.
    async fn request_search(
        &self,
        url: &str,
        etag: Option<&str>,
        source: String,
    ) -> std::result::Result<SearchReply, SearchFailure> {
        let mut request = self.client.get(url);
        let auth = self.auth_header_value().await;
        let seen_with = HfSeenWith::from_auth(auth.as_ref());
        let etag = etag.filter(|_| auth.is_none());
        if let Some(etag) = etag {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }

        let response = request
            .send()
            .await
            .map_err(|e| SearchFailure::Unreachable {
                message: format!("HuggingFace API request failed: {}", e),
                cause: e.to_string(),
            })?;

        let retry_after_secs = self.record_pause(source, &response).await;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SearchFailure::RateLimited { retry_after_secs });
        }
        if etag.is_some() && response.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(SearchReply::Unchanged);
        }
        if !response.status().is_success() {
            return Err(SearchFailure::Status(response.status()));
        }

        let etag = super::metadata::response_etag(response.headers());
        let results: Vec<ListedModel> = response.json().await.map_err(|e| {
            SearchFailure::Unreadable(format!("Failed to parse HuggingFace response: {}", e))
        })?;

        // Convert to our model type, recording when HuggingFace answered.
        let observed_at = chrono::Utc::now().to_rfc3339();
        let (models, facts) = results
            .into_iter()
            .map(|listed| {
                let visibility = serde_json::json!({
                    "private": listed.private,
                    "gated": listed.gated,
                    "disabled": listed.disabled,
                });
                let visibility = serde_json::from_value::<Visibility>(visibility)
                    .map_or("unknown", |visibility| visibility.observed());
                let facts = RepoFacts {
                    tags: listed.model.tags.clone(),
                    visibility: visibility.to_owned(),
                    revision: listed.sha,
                };
                let model = HuggingFaceModel {
                    observed_at: Some(observed_at.clone()),
                    cached: false,
                    ..Self::convert_search_result(listed.model)
                };
                (model, facts)
            })
            .unzip();
        Ok(SearchReply::Page(SearchPage {
            models,
            facts,
            seen_with,
            etag,
        }))
    }

    /// What a repository's file tree alone says about it.
    pub(in crate::model_library) fn model_from_tree(tree: &RepoFileTree) -> HuggingFaceModel {
        let files: Vec<HfSibling> = tree
            .lfs_files
            .iter()
            .map(|file| &file.filename)
            .chain(&tree.regular_files)
            .map(|name| HfSibling {
                rfilename: name.clone(),
            })
            .collect();
        let has = |endings: &[&str]| {
            files.iter().any(|file| {
                let name = file.rfilename.to_lowercase();
                endings.iter().any(|ending| name.ends_with(ending))
            })
        };
        // As the Hub tags formats, for the formats a file name gives away.
        let tags = [
            ("gguf", has(&[".gguf"])),
            ("safetensors", has(&[".safetensors"])),
            ("pytorch", has(&[".bin", ".pt", ".pth"])),
            ("onnx", has(&[".onnx"])),
        ]
        .into_iter()
        .filter(|(_, present)| *present)
        .map(|(format, _)| format.to_owned())
        .collect();
        HuggingFaceModel {
            total_size_bytes: tree
                .lfs_files
                .iter()
                .try_fold(0_u64, |total, file| total.checked_add(file.size)),
            ..Self::convert_search_result(HfSearchResult {
                model_id: tree.repo_id.clone(),
                tags,
                pipeline_tag: None,
                last_modified: None,
                downloads: None,
                siblings: files,
                config: None,
                card_data: None,
            })
        }
    }

    /// Enrich models with download options from the local catalog or the Hub,
    /// also saying for each model how the download details it now
    /// carries were seen: `None` when it gained none, `Some(None)` when they
    /// come from a record that has no tag.
    async fn enrich_models_observed(
        &self,
        models: &[HuggingFaceModel],
        hydrate_limit: usize,
    ) -> Vec<(HuggingFaceModel, Option<Option<HfSeenWith>>)> {
        let mut enriched = Vec::with_capacity(models.len());

        for (index, model) in models.iter().enumerate() {
            let mut model = model.clone();

            // The catalog row, unless Hugging Face reports a newer change.
            let (repo_id, last_modified) = (model.repo_id.clone(), model.release_date.clone());
            let cached = self
                .with_store(move |store| {
                    let stale = store
                        .needs_refresh(&repo_id, last_modified.as_deref())
                        .unwrap_or(true);
                    if stale {
                        None
                    } else {
                        store.get_repo_details(&repo_id).ok().flatten()
                    }
                })
                .await
                .flatten();
            if let Some(cached) = cached {
                if !cached.download_options.is_empty() {
                    // For non-quant repos, re-enrich if cached options
                    // lack file_group data (pre-grouping cache entries).
                    let needs_regroup = model.quants.is_empty()
                        && cached
                            .download_options
                            .iter()
                            .all(|o| o.file_group.is_none());
                    // Self-heal stale quant caches where only the first
                    // shard size was stored per quant (shows as ~0.01 GB).
                    let likely_truncated_quant_sizes = !model.quants.is_empty()
                                && cached.download_options.len() > 1
                                && cached.total_size_bytes.unwrap_or(0) > 10 * 1024 * 1024 * 1024
                                && cached.download_options.iter().any(|o| {
                                    o.file_group.is_none()
                                        && matches!(o.size_bytes, Some(size) if size > 0 && size < 128 * 1024 * 1024)
                                });
                    // Self-heal legacy quant extraction where IQ/UD variants
                    // were not included in cached options.
                    let missing_quant_variants = likely_missing_quant_variants(
                        &model.quants,
                        cached.total_size_bytes,
                        &cached.download_options,
                    );

                    if !needs_regroup && !likely_truncated_quant_sizes && !missing_quant_variants {
                        model.download_options = cached.download_options;
                        model.total_size_bytes = cached.total_size_bytes;
                        enriched.push((model, Some(cached.seen_with)));
                        continue;
                    }
                }
            }

            if index >= hydrate_limit {
                enriched.push((model, None));
                continue;
            }

            // Fetch from API
            let mut learned = None;
            let changed_at = model
                .release_date
                .as_deref()
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .map(|value| value.with_timezone(&chrono::Utc));
            match self
                .download_details_observed(&model.repo_id, &model.quants, changed_at, true)
                .await
            {
                Ok((details, seen_with)) => {
                    model.download_options = details.download_options;
                    model.total_size_bytes = details.total_size_bytes;
                    learned = Some(seen_with);
                }
                Err(e) => {
                    debug!("Failed to fetch repo files for {}: {}", model.repo_id, e);
                    // Keep model without download options
                }
            }

            enriched.push((model, learned));
        }

        enriched
    }

    /// Extract download options from repo file tree.
    ///
    /// For GGUF repos with recognisable quant patterns the options remain
    /// quant-based (unchanged behaviour).  For non-quant repos (safetensors,
    /// diffusers layouts) the LFS files are grouped by shard set so that the
    /// UI shows one entry per logical weight file rather than one per shard.
    fn extract_download_options_from_tree(
        tree: &RepoFileTree,
        quants: &[String],
    ) -> Vec<DownloadOption> {
        // First try quant-based extraction (GGUF repos, fp16/bf16 variants).
        let mut options = Self::extract_quant_based_options(tree, quants);
        if options.is_empty() {
            // No quants detected – use shard-aware grouping.
            options = Self::extract_grouped_options(tree);
        }
        for option in &mut options {
            option.companion_size_bytes = companion_size_for_option(tree, option);
        }
        options
    }

    /// Quant-based option extraction for GGUF and precision-variant repos.
    fn extract_quant_based_options(tree: &RepoFileTree, quants: &[String]) -> Vec<DownloadOption> {
        // Group matching files per quant. A quant token is not always a unique
        // artifact: some repos publish multiple standalone variants with the
        // same quant. Those must be exposed as exact file selections instead of
        // being collapsed into one oversized quant option.
        let mut quant_files: BTreeMap<String, Vec<crate::model_library::types::LfsFileInfo>> =
            BTreeMap::new();

        for lfs_file in &tree.lfs_files {
            if !lfs_file.filename.ends_with(".gguf")
                && !lfs_file.filename.ends_with(".safetensors")
                && !lfs_file.filename.ends_with(".bin")
            {
                continue;
            }

            let quant = file_quant_token(&lfs_file.filename).or_else(|| {
                quants
                    .iter()
                    .find(|quant| file_carries_quant(&lfs_file.filename, quant))
                    .map(String::as_str)
            });
            if let Some(quant) = quant {
                // A quant is the same in any case, as when files are selected.
                let quant = quant_files
                    .keys()
                    .find(|known| known.eq_ignore_ascii_case(quant))
                    .cloned()
                    .unwrap_or_else(|| quant.to_string());
                quant_files.entry(quant).or_default().push(lfs_file.clone());
            }
        }

        let has_ambiguous_quant = quant_files.values().any(|files| {
            let (groups, _) = group_weight_files(files);
            files.len() > 1
                && (groups.len() > 1 || groups.iter().any(|group| group.shard_count == 1))
        });

        quant_files
            .into_iter()
            .flat_map(|(quant, files)| {
                let (groups, _) = group_weight_files(&files);
                if has_ambiguous_quant {
                    return groups
                        .into_iter()
                        .map(|group| DownloadOption {
                            quant: quant.clone(),
                            size_bytes: Some(group.total_size),
                            file_group: Some(FileGroup {
                                filenames: group.filenames,
                                shard_count: group.shard_count,
                                label: group.label,
                            }),
                            companion_size_bytes: None,
                            library_model_ids: None,
                        })
                        .collect::<Vec<_>>();
                }

                let size_bytes = files.iter().map(|file| file.size).sum();
                vec![DownloadOption {
                    quant,
                    size_bytes: Some(size_bytes),
                    file_group: None,
                    companion_size_bytes: None,
                    library_model_ids: None,
                }]
            })
            .collect()
    }

    /// Shard-aware option extraction for repos without quant patterns.
    ///
    /// Groups sharded files into single entries and includes standalone
    /// weight files as individual options, each with a [`FileGroup`]
    /// describing the exact files to download.
    fn extract_grouped_options(tree: &RepoFileTree) -> Vec<DownloadOption> {
        let (weight_groups, _non_weight) = group_weight_files(&tree.lfs_files);

        weight_groups
            .into_iter()
            .map(|g| {
                let display = if g.shard_count > 1 {
                    format!("{} ({} shards)", g.label, g.shard_count)
                } else {
                    g.label.clone()
                };
                DownloadOption {
                    quant: display,
                    size_bytes: Some(g.total_size),
                    file_group: Some(FileGroup {
                        filenames: g.filenames,
                        shard_count: g.shard_count,
                        label: g.label,
                    }),
                    companion_size_bytes: None,
                    library_model_ids: None,
                }
            })
            .collect()
    }

    /// Convert HF search result to our model type.
    pub(super) fn convert_search_result(result: HfSearchResult) -> HuggingFaceModel {
        // Extract name from modelId (after the /)
        let name = result
            .model_id
            .split('/')
            .next_back()
            .unwrap_or(&result.model_id)
            .to_string();

        // Extract developer from modelId (before the /)
        let developer = result.model_id.split('/').next().unwrap_or("").to_string();

        // Determine kind: prefer pipeline_tag, fall back to config-based inference
        let kind = result
            .pipeline_tag
            .or_else(|| Self::infer_pipeline_tag_from_tags(&result.tags))
            .or_else(|| infer_pipeline_tag_from_config(result.config.as_ref()))
            .unwrap_or_else(|| "unknown".to_string());

        // Extract formats and quants from tags
        let formats: Vec<String> = result
            .tags
            .iter()
            .filter(|t| ["gguf", "safetensors", "pytorch", "onnx", "basalt"].contains(&t.as_str()))
            .cloned()
            .collect();

        // Extract quants from tags first
        let mut quants: Vec<String> = result
            .tags
            .iter()
            .filter(|t| quant_tag_regex().is_some_and(|pattern| pattern.is_match(t)))
            .cloned()
            .collect();

        // If no quants from tags, extract from sibling filenames (GGUF models)
        if quants.is_empty() {
            quants = Self::extract_quants_from_filenames(&result.siblings);
        }

        // Build URL for the model page
        let url = format!("https://huggingface.co/{}", result.model_id);
        let model_card = result.card_data.filter(|card| !card.is_empty());
        let license = extract_license(&result.tags, model_card.as_ref());

        // Detect compatible inference engines based on formats
        let compatible_engines = crate::models::detect_compatible_engines(&formats);

        HuggingFaceModel {
            repo_id: result.model_id,
            name,
            developer,
            kind,
            formats,
            quants,
            download_options: vec![], // Populated by get_download_options
            url,
            release_date: result.last_modified,
            model_card,
            license,
            downloads: result.downloads,
            total_size_bytes: None,
            quant_sizes: None,
            compatible_engines,
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: None,
            cached: false,
            seen_with: None,
        }
    }

    /// Extract quantization names from sibling filenames.
    ///
    /// Looks for patterns like Q4_K_M, Q8_0, etc. in GGUF/model filenames.
    fn extract_quants_from_filenames(siblings: &[HfSibling]) -> Vec<String> {
        use std::collections::HashSet;

        let mut quants: HashSet<String> = HashSet::new();

        for sibling in siblings {
            let filename = &sibling.rfilename;
            // Only check model files (gguf, safetensors, etc.)
            if filename.ends_with(".gguf")
                || filename.ends_with(".safetensors")
                || filename.ends_with(".bin")
            {
                quants.extend(file_quant_token(filename).map(str::to_string));
            }
        }

        let mut sorted: Vec<String> = quants.into_iter().collect();
        sorted.sort();
        sorted
    }

    pub(crate) fn infer_pipeline_tag_from_tags(tags: &[String]) -> Option<String> {
        for tag in tags {
            let normalized = tag.trim().to_lowercase().replace([' ', '_'], "-");
            match normalized.as_str() {
                "text-ranking" | "text-reranking" | "reranking" => {
                    return Some("text-ranking".to_string());
                }
                "text-to-speech" | "speech-synthesis" => {
                    return Some("text-to-speech".to_string());
                }
                "text-to-audio" => {
                    return Some("text-to-audio".to_string());
                }
                "automatic-speech-recognition" | "speech-recognition" | "asr" => {
                    return Some("automatic-speech-recognition".to_string());
                }
                "audio-classification" => {
                    return Some("audio-classification".to_string());
                }
                "image-classification" | "zero-shot-image-classification" => {
                    return Some("image-classification".to_string());
                }
                "image-segmentation" | "mask-generation" => {
                    return Some("image-segmentation".to_string());
                }
                "object-detection" | "zero-shot-object-detection" => {
                    return Some("object-detection".to_string());
                }
                "depth-estimation" => {
                    return Some("depth-estimation".to_string());
                }
                "image-to-text" | "image-text-to-text" => {
                    return Some("image-text-to-text".to_string());
                }
                "feature-extraction" | "image-feature-extraction" => {
                    return Some("feature-extraction".to_string());
                }
                "video-classification" => {
                    return Some("video-classification".to_string());
                }
                _ => {}
            }
        }
        None
    }

    pub async fn get_download_details(
        &self,
        repo_id: &str,
        quants: &[String],
    ) -> Result<crate::models::HfDownloadDetails> {
        self.download_details_observed(repo_id, quants, None, false)
            .await
            .map(|(details, _)| details)
    }

    /// Download details and how the tree they come from was seen. A cached
    /// tree from before `changed_at` (a fresh search's `lastModified`) is
    /// fetched again. `optional` ones are not asked for while Hugging Face
    /// wants a pause.
    async fn download_details_observed(
        &self,
        repo_id: &str,
        quants: &[String],
        changed_at: Option<chrono::DateTime<chrono::Utc>>,
        optional: bool,
    ) -> Result<(crate::models::HfDownloadDetails, Option<HfSeenWith>)> {
        let (tree, seen_with) = self
            .repo_files_at_revision_observed(
                repo_id,
                &crate::model_library::artifact_identity::DownloadRevision::legacy_main(),
                true,
                changed_at,
                optional,
            )
            .await?;
        let download_options = Self::extract_download_options_from_tree(&tree, quants);
        let total_size_bytes = Some(tree.lfs_files.iter().map(|f| f.size).sum());

        Ok((
            crate::models::HfDownloadDetails {
                repo_id: repo_id.to_string(),
                download_options,
                total_size_bytes,
            },
            seen_with,
        ))
    }
}

/// Size of the non-weight files that download with `option`, using the same
/// selection as the download itself: a file group downloads as explicit
/// files, and a quant downloads every weight whose name carries it.
fn companion_size_for_option(tree: &RepoFileTree, option: &DownloadOption) -> Option<u64> {
    use super::companions::{companion_size_bytes, select_companion_files, CompanionMode};
    use super::types::FileToDownload;
    let (payload, mode) = match &option.file_group {
        Some(group) => (
            group
                .filenames
                .iter()
                .map(|filename| FileToDownload {
                    filename: filename.clone(),
                    size: None,
                    sha256: None,
                    git_oid: None,
                })
                .collect::<Vec<_>>(),
            CompanionMode::ExplicitFiles,
        ),
        None => (
            tree.lfs_files
                .iter()
                .filter(|file| file_carries_quant(&file.filename, &option.quant))
                .map(|file| FileToDownload {
                    filename: file.filename.clone(),
                    size: Some(file.size),
                    sha256: Some(file.sha256.clone()),
                    git_oid: None,
                })
                .collect(),
            CompanionMode::Scoped,
        ),
    };
    companion_size_bytes(tree, &select_companion_files(tree, &payload, mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_library::hf_cache::HfSearchCache;
    use crate::model_library::types::LfsFileInfo;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn lfs(filename: &str, size: u64) -> LfsFileInfo {
        LfsFileInfo {
            filename: filename.to_string(),
            size,
            sha256: String::new(),
        }
    }

    #[cfg(feature = "test-support")]
    #[tokio::test]
    async fn live_search_results_record_their_fetch_time_and_are_not_cached() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let root = TempDir::new().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let fixture =
            crate::model_library::test_support::HfLoopbackFixture::parse(&origin).unwrap();
        let client =
            HuggingFaceClient::new_with_loopback_fixture(root.path().into(), fixture).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 8192);
                request.push(stream.read_u8().await.unwrap());
            }
            assert!(String::from_utf8(request)
                .unwrap()
                .starts_with("GET /models?search=fixture"));
            let body = br#"[{"modelId":"fixture/model","downloads":3}]"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
        });
        let before = chrono::Utc::now();
        let models = client
            .search(&HfSearchParams {
                query: "fixture".into(),
                kind: None,
                limit: Some(1),
                hydrate_limit: Some(0),
                offset: None,
                format: None,
                refresh: false,
            })
            .await
            .unwrap();
        let after = chrono::Utc::now();
        server.await.unwrap();
        assert_eq!(models.len(), 1);
        assert!(!models[0].cached);
        let observed_at =
            chrono::DateTime::parse_from_rfc3339(models[0].observed_at.as_deref().unwrap())
                .unwrap();
        assert!(before <= observed_at && observed_at <= after);
    }

    #[test]
    fn download_options_report_the_size_of_their_companion_files() {
        use crate::model_library::types::RegularFileInfo;
        let detail = |filename: &str, size| RegularFileInfo {
            filename: filename.to_string(),
            size,
            git_oid: "c".repeat(40),
        };
        let tree = RepoFileTree {
            repo_id: "acme/model-GGUF".to_string(),
            lfs_files: vec![
                lfs("Q4_K_M/model-Q4_K_M.gguf", 4_000),
                lfs("Q8_0/model-Q8_0.gguf", 8_000),
                lfs("imatrix.dat", 900),
            ],
            regular_files: vec![
                "README.md".into(),
                "LICENSE".into(),
                "Q4_K_M/notes.md".into(),
            ],
            regular_file_details: Some(vec![
                detail("README.md", 30),
                detail("LICENSE", 20),
                detail("Q4_K_M/notes.md", 5),
            ]),
            cached_at: "2026-01-01T00:00:00Z".to_string(),
            last_modified: None,
            cache_version: crate::model_library::types::REPO_FILE_TREE_VERSION,
        };

        let options = HuggingFaceClient::extract_download_options_from_tree(
            &tree,
            &["Q4_K_M".into(), "Q8_0".into()],
        );

        let q4 = options
            .iter()
            .find(|option| option.quant == "Q4_K_M")
            .unwrap();
        assert_eq!(q4.size_bytes, Some(4_000));
        // Calibration data is not a companion: only the card, license and notes.
        assert_eq!(q4.companion_size_bytes, Some(55));
        let q8 = options
            .iter()
            .find(|option| option.quant == "Q8_0")
            .unwrap();
        assert_eq!(q8.companion_size_bytes, Some(50));
    }

    #[test]
    fn the_last_quant_of_a_file_name_is_its_quant() {
        for (filename, quant) in [
            ("g-it-qat-q4_0-unquantized.Q4_K_M.gguf", Some("Q4_K_M")),
            ("g-it-qat-q4_0-unquantized.Q4_0.gguf", Some("Q4_0")),
            ("model-fp16-Q8_0.gguf", Some("Q8_0")),
            ("Q6_K_L/model-00001-of-00002.gguf", Some("Q6_K_L")),
            ("q4_0/model-Q6_K.gguf", Some("Q6_K")),
            ("model.gguf", None),
            ("g-it-qat-q4_0-unquantized.F16.gguf", None),
            ("mmproj-model-f16.gguf", None),
        ] {
            assert_eq!(file_quant_token(filename), quant, "{filename}");
        }
        let full = "g-it-qat-q4_0-unquantized.F16.gguf";
        assert!(file_carries_quant(full, "F16"));
        assert!(!file_carries_quant(full, "Q4_0"));
    }

    #[test]
    fn files_that_differ_in_the_case_of_a_quant_stay_separate_choices() {
        let tree = RepoFileTree {
            repo_id: "acme/model-GGUF".to_string(),
            lfs_files: vec![lfs("a-Q4_K_M.gguf", 4_000), lfs("a-q4_k_m.gguf", 5_000)],
            regular_files: vec![],
            regular_file_details: None,
            cached_at: "2026-01-01T00:00:00Z".to_string(),
            last_modified: None,
            cache_version: crate::model_library::types::REPO_FILE_TREE_VERSION,
        };
        let options = HuggingFaceClient::extract_download_options_from_tree(&tree, &[]);
        let files: Vec<_> = options
            .iter()
            .map(|option| option.file_group.as_ref().unwrap().filenames.clone())
            .collect();
        assert_eq!(files, [["a-Q4_K_M.gguf"], ["a-q4_k_m.gguf"]]);
    }

    #[test]
    fn a_quant_choice_counts_only_its_own_companions() {
        use crate::model_library::types::RegularFileInfo;
        let tree = RepoFileTree {
            repo_id: "acme/model-GGUF".to_string(),
            lfs_files: vec![
                lfs("Q6_K/model-Q6_K.gguf", 6_000),
                lfs("Q6_K_L/model-Q6_K_L.gguf", 7_000),
            ],
            regular_files: vec!["Q6_K/notes.md".into(), "Q6_K_L/notes.md".into()],
            regular_file_details: Some(
                [("Q6_K/notes.md", 5), ("Q6_K_L/notes.md", 70)]
                    .map(|(filename, size)| RegularFileInfo {
                        filename: filename.to_string(),
                        size,
                        git_oid: "c".repeat(40),
                    })
                    .to_vec(),
            ),
            cached_at: "2026-01-01T00:00:00Z".to_string(),
            last_modified: None,
            cache_version: crate::model_library::types::REPO_FILE_TREE_VERSION,
        };
        let options = HuggingFaceClient::extract_download_options_from_tree(
            &tree,
            &["Q6_K".into(), "Q6_K_L".into()],
        );
        let sizes: Vec<_> = options
            .iter()
            .map(|option| (option.quant.as_str(), option.companion_size_bytes))
            .collect();
        assert_eq!(sizes, [("Q6_K", Some(5)), ("Q6_K_L", Some(70))]);
    }

    #[test]
    fn test_quant_options_sum_sharded_sizes() {
        let tree = RepoFileTree {
            repo_id: "unsloth/Qwen3.5-122B-A10B-GGUF".to_string(),
            lfs_files: vec![
                lfs("UD-Q3_K_M/model-00001-of-00003.gguf", 10_900_000),
                lfs("UD-Q3_K_M/model-00002-of-00003.gguf", 49_700_000_000),
                lfs("UD-Q3_K_M/model-00003-of-00003.gguf", 37_500_000_000),
                lfs("Q2_K/model-Q2_K.gguf", 41_800_000_000),
            ],
            regular_files: vec![],
            regular_file_details: None,
            cached_at: "2026-01-01T00:00:00Z".to_string(),
            last_modified: None,
            cache_version: crate::model_library::types::REPO_FILE_TREE_VERSION,
        };

        let options = HuggingFaceClient::extract_quant_based_options(
            &tree,
            &["Q2_K".into(), "Q3_K_M".into()],
        );

        assert_eq!(options.len(), 2);
        assert_eq!(options[0].quant, "Q2_K");
        assert_eq!(options[0].size_bytes, Some(41_800_000_000));
        assert_eq!(options[1].quant, "UD-Q3_K_M");
        assert_eq!(options[1].size_bytes, Some(87_210_900_000));
    }

    #[test]
    fn test_quant_options_preserve_same_quant_standalone_variants() {
        let tree = RepoFileTree {
            repo_id: "DavidAU/OpenAi-GPT-oss-20b-HERETIC-uncensored-NEO-Imatrix-gguf".to_string(),
            lfs_files: vec![
                lfs("OpenAI-20B-NEO-Uncensored2-Q5_1.gguf", 15_700_000_000),
                lfs(
                    "OpenAI-20B-NEO-CODEPlus-Uncensored-Q5_1.gguf",
                    15_700_000_000,
                ),
                lfs("OpenAI-20B-NEO-HRR-DI-Uncensored-Q5_1.gguf", 16_500_000_000),
                lfs("OpenAI-20B-NEOPlus-Uncensored-Q8_0.gguf", 22_100_000_000),
            ],
            regular_files: vec![],
            regular_file_details: None,
            cached_at: "2026-01-01T00:00:00Z".to_string(),
            last_modified: None,
            cache_version: crate::model_library::types::REPO_FILE_TREE_VERSION,
        };

        let options =
            HuggingFaceClient::extract_quant_based_options(&tree, &["Q5_1".into(), "Q8_0".into()]);

        assert_eq!(options.len(), 4);
        assert!(options.iter().all(|option| option.file_group.is_some()));
        assert_eq!(
            options
                .iter()
                .filter(|option| option.quant == "Q5_1")
                .map(|option| option.size_bytes)
                .collect::<Vec<_>>(),
            vec![
                Some(15_700_000_000),
                Some(16_500_000_000),
                Some(15_700_000_000)
            ]
        );
        assert_eq!(
            options
                .iter()
                .filter_map(|option| option.file_group.as_ref())
                .map(|group| group.label.as_str())
                .collect::<Vec<_>>(),
            vec![
                "OpenAI-20B-NEO-CODEPlus-Uncensored-Q5_1.gguf",
                "OpenAI-20B-NEO-HRR-DI-Uncensored-Q5_1.gguf",
                "OpenAI-20B-NEO-Uncensored2-Q5_1.gguf",
                "OpenAI-20B-NEOPlus-Uncensored-Q8_0.gguf"
            ]
        );
    }

    #[test]
    fn test_extract_quants_from_filenames_includes_ud_and_iq_variants() {
        let siblings = vec![
            HfSibling {
                rfilename: "UD-Q3_K_M/model-00001-of-00003.gguf".to_string(),
            },
            HfSibling {
                rfilename: "Qwen3.5-35B-A3B-IQ4_XS.gguf".to_string(),
            },
            HfSibling {
                rfilename: "Q2_K/model.gguf".to_string(),
            },
        ];

        let quants = HuggingFaceClient::extract_quants_from_filenames(&siblings);

        assert_eq!(quants, vec!["IQ4_XS", "Q2_K", "UD-Q3_K_M"]);
    }

    #[test]
    fn test_likely_missing_quant_variants_detects_large_coverage_gap() {
        let options = vec![
            DownloadOption {
                quant: "Q4_K_M".to_string(),
                size_bytes: Some(22_016_023_168),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            },
            DownloadOption {
                quant: "Q6_K".to_string(),
                size_bytes: Some(28_852_861_568),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            },
        ];

        let total = Some(369_031_399_680);
        let quants = vec![
            "Q4_K_M".to_string(),
            "Q6_K".to_string(),
            "UD-IQ4_XS".to_string(),
        ];
        assert!(likely_missing_quant_variants(&quants, total, &options));
    }

    #[test]
    fn test_likely_missing_quant_variants_false_when_coverage_is_reasonable() {
        let options = vec![
            DownloadOption {
                quant: "Q4_K_M".to_string(),
                size_bytes: Some(22_016_023_168),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            },
            DownloadOption {
                quant: "Q6_K".to_string(),
                size_bytes: Some(28_852_861_568),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            },
        ];

        let total = Some(52_000_000_000);
        let quants = vec!["Q4_K_M".to_string(), "Q6_K".to_string()];
        assert!(!likely_missing_quant_variants(&quants, total, &options));
    }

    #[test]
    fn test_likely_missing_quant_variants_false_when_options_cover_known_quants() {
        let options = vec![
            DownloadOption {
                quant: "Q4_K_M".to_string(),
                size_bytes: Some(22_016_023_168),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            },
            DownloadOption {
                quant: "Q6_K".to_string(),
                size_bytes: Some(28_852_861_568),
                file_group: None,
                companion_size_bytes: None,
                library_model_ids: None,
            },
        ];

        // Low coverage vs total could happen if aux LFS files are very large.
        let total = Some(369_031_399_680);
        let quants = vec!["Q4_K_M".to_string(), "Q6_K".to_string()];
        assert!(!likely_missing_quant_variants(&quants, total, &options));
    }

    #[test]
    fn test_infer_pipeline_tag_from_tags_detects_text_ranking() {
        let tags = vec!["GGUF".to_string(), "Text Ranking".to_string()];
        assert_eq!(
            HuggingFaceClient::infer_pipeline_tag_from_tags(&tags).as_deref(),
            Some("text-ranking")
        );
    }

    #[test]
    fn test_convert_search_result_prefers_text_ranking_tags_when_pipeline_missing() {
        let result = HfSearchResult {
            model_id: "QuantFactory/Qwen3-Reranker-4B-GGUF".to_string(),
            tags: vec!["gguf".to_string(), "text-ranking".to_string()],
            pipeline_tag: None,
            last_modified: None,
            downloads: None,
            siblings: vec![],
            config: None,
            card_data: None,
        };
        let converted = HuggingFaceClient::convert_search_result(result);
        assert_eq!(converted.kind, "text-ranking");
    }

    #[test]
    fn test_infer_pipeline_tag_from_tags_detects_text_to_speech() {
        let tags = vec!["onnx".to_string(), "Text To Speech".to_string()];
        assert_eq!(
            HuggingFaceClient::infer_pipeline_tag_from_tags(&tags).as_deref(),
            Some("text-to-speech")
        );
    }

    #[test]
    fn test_convert_search_result_prefers_audio_tags_when_pipeline_missing() {
        let result = HfSearchResult {
            model_id: "KittenML/kitten-tts-mini-0.8".to_string(),
            tags: vec!["onnx".to_string(), "speech_synthesis".to_string()],
            pipeline_tag: None,
            last_modified: None,
            downloads: None,
            siblings: vec![],
            config: None,
            card_data: None,
        };
        let converted = HuggingFaceClient::convert_search_result(result);
        assert_eq!(converted.kind, "text-to-speech");
    }

    #[test]
    fn test_infer_pipeline_tag_from_tags_detects_depth_and_multimodal_tasks() {
        let depth_tags = vec!["Depth Estimation".to_string()];
        assert_eq!(
            HuggingFaceClient::infer_pipeline_tag_from_tags(&depth_tags).as_deref(),
            Some("depth-estimation")
        );

        let vlm_tags = vec!["image-text-to-text".to_string()];
        assert_eq!(
            HuggingFaceClient::infer_pipeline_tag_from_tags(&vlm_tags).as_deref(),
            Some("image-text-to-text")
        );
    }

    #[tokio::test]
    async fn test_enrich_models_with_zero_hydrate_limit_preserves_cached_details() {
        let temp = TempDir::new().unwrap();
        let cache_path = temp.path().join("search.sqlite");
        let cache = Arc::new(HfSearchCache::new(&cache_path).unwrap());
        let client = HuggingFaceClient::with_cache(temp.path(), cache.clone()).unwrap();

        let model = HuggingFaceModel {
            repo_id: "test/model".to_string(),
            name: "model".to_string(),
            developer: "test".to_string(),
            kind: "text-generation".to_string(),
            formats: vec!["gguf".to_string()],
            quants: vec!["Q4_K_M".to_string()],
            download_options: vec![],
            url: "https://huggingface.co/test/model".to_string(),
            release_date: Some("2026-01-01T00:00:00Z".to_string()),
            model_card: None,
            license: None,
            downloads: Some(1),
            total_size_bytes: None,
            quant_sizes: None,
            compatible_engines: vec!["llama.cpp".to_string()],
            runtime_providers: Vec::new(),
            serving_task: None,
            observed_at: None,
            cached: false,
            seen_with: None,
        };

        let mut cached = model.clone();
        cached.download_options = vec![DownloadOption {
            quant: "Q4_K_M".to_string(),
            size_bytes: Some(42),
            file_group: None,
            companion_size_bytes: None,
            library_model_ids: None,
        }];
        cached.total_size_bytes = Some(42);
        cache.cache_repo_details(&cached).unwrap();

        let enriched = client.enrich_models_observed(&[model], 0).await;
        assert_eq!(enriched.len(), 1);
        // Reused from the cached row, which has no tag.
        assert_eq!(enriched[0].1, Some(None));
        let enriched: Vec<_> = enriched.into_iter().map(|(model, _)| model).collect();
        assert_eq!(enriched[0].download_options.len(), 1);
        assert_eq!(enriched[0].download_options[0].quant, "Q4_K_M");
        assert_eq!(enriched[0].download_options[0].size_bytes, Some(42));
        assert_eq!(enriched[0].total_size_bytes, Some(42));
    }
}
