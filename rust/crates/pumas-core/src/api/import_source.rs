//! Imports as downloads whose bytes are already on disk.
//!
//! `plan_model_import` searches backwards from local files to the repository,
//! revision and file set they came from (see
//! [`crate::model_library::source_identification`]) and builds the download a
//! user would have made. `start_source_import` ingests a confirmed plan
//! through that download: the local bytes seed its destination, the download
//! verifies them against the published SHA-256, fetches only what is missing
//! (with consent) and finalizes through the same importer. An import with no
//! confirmed source stays a copied import that keeps `pending_online_lookup`;
//! `reidentify_imported_models` repairs such records in place later.

use super::hf::{DownloadSeed, PreparedIntentDownload};
use crate::error::{PumasError, Result};
use crate::model_library::artifact_identity::DownloadRevision;
use crate::model_library::source_identification::{
    collect_local_files, identify_source, IdentificationInput, LocalInputFile,
};
use crate::model_library::volumes::look::recorded_file;
use crate::model_library::{self, DownloadRequest, HuggingFaceClient, ModelLibrary};
use crate::models::{
    ImportIngestMode, ImportPackagePlan, ModelImportPlan, ModelImportPlanItem, ModelMetadata,
    PlannedFileVerification, PlannedPackageFile, PlannedPackageFileState, RecordedSourceLookup,
    ReidentificationItem, ReidentificationReport, SourceIdentification, SourceIdentificationStatus,
    SourceImportRequest, SourceImportStarted, SourceLookupRecord, SourceMatchKind,
};
use crate::PumasApi;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A plan with the prepared download it was built from.
struct PlannedImport {
    plan: ModelImportPlan,
    prepared: Option<PreparedIntentDownload>,
    /// The repository the package plan downloads from: the confirmed source,
    /// or the repository the caller claimed when it publishes every local
    /// weight file whole or as the full file of a truncated local copy.
    source_repo: Option<String>,
}

fn hf_client(api: &PumasApi) -> Result<Arc<HuggingFaceClient>> {
    api.try_primary()?
        .hf_client
        .clone()
        .ok_or_else(|| PumasError::Config {
            message: "HuggingFace client not initialized".into(),
        })
}

async fn canonical_import_path(value: &str) -> Result<PathBuf> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(PumasError::InvalidParams {
            message: "path is required".into(),
        });
    }
    tokio::fs::canonicalize(trimmed).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            PumasError::FileNotFound(PathBuf::from(trimmed))
        } else {
            PumasError::io_with_path(error, trimmed)
        }
    })
}

/// The local files of one import item: a file, every file below a
/// directory, or an explicit set of loose files (a shard set).
async fn import_item_files(path: &Path, paths: &[String]) -> Result<Vec<LocalInputFile>> {
    if paths.is_empty() {
        let walk_path = path.to_path_buf();
        return tokio::task::spawn_blocking(move || collect_local_files(&walk_path))
            .await
            .map_err(|error| PumasError::Other(format!("Import path listing failed: {error}")))?;
    }
    let mut files = Vec::with_capacity(paths.len());
    for member in paths {
        let member = canonical_import_path(member).await?;
        if !tokio::fs::metadata(&member)
            .await
            .map_err(|error| PumasError::io_with_path(error, &member))?
            .is_file()
        {
            return Err(PumasError::InvalidParams {
                message: format!("{} in paths is not a file", member.display()),
            });
        }
        files.push(LocalInputFile {
            path: member,
            original_name: None,
            known_sha256: None,
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    files.dedup_by(|left, right| left.path == right.path);
    Ok(files)
}

async fn identify_files(
    client: &HuggingFaceClient,
    files: Vec<LocalInputFile>,
    claimed_repo_id: Option<String>,
) -> Result<SourceIdentification> {
    identify_source(
        client,
        IdentificationInput {
            files,
            claimed_repo_id,
            search_hints: Vec::new(),
        },
    )
    .await
}

/// A directory's own name is searched first: package files have generic
/// names (`model-00001-of-00003.safetensors`, `unet/...`).
async fn identify_import_path(
    client: &HuggingFaceClient,
    path: &Path,
    files: Vec<LocalInputFile>,
    claimed_repo_id: Option<String>,
) -> Result<SourceIdentification> {
    let search_hints = if tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_dir())
    {
        path.file_name()
            .map(|name| vec![name.to_string_lossy().to_string()])
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    identify_source(
        client,
        IdentificationInput {
            files,
            claimed_repo_id,
            search_hints,
        },
    )
    .await
}

/// Prepare the exact-files download of `files` at `revision`.
async fn prepare_source_download(
    library: &Arc<ModelLibrary>,
    client: &Arc<HuggingFaceClient>,
    repo_id: &str,
    files: &[String],
    revision: &DownloadRevision,
) -> Result<PreparedIntentDownload> {
    let request = source_download_request(repo_id, files);
    PumasApi::prepare_hf_download_owned_at_revision(
        library.clone(),
        client.clone(),
        &request,
        revision.clone(),
    )
    .await
}

/// The exact-files request a user would have made for these repository files.
fn source_download_request(repo_id: &str, files: &[String]) -> DownloadRequest {
    let (owner, name) = repo_id.split_once('/').unwrap_or((repo_id, repo_id));
    let mut files = files.to_vec();
    files.sort();
    files.dedup();
    DownloadRequest {
        repo_id: repo_id.to_string(),
        family: owner.to_string(),
        official_name: name.to_string(),
        model_type: None,
        quant: None,
        filename: None,
        filenames: Some(files),
        pipeline_tag: None,
        bundle_format: None,
        pipeline_class: None,
        release_date: None,
        download_url: None,
        model_card_json: None,
        license_status: None,
    }
}

async fn plan_path(api: &PumasApi, item: &ModelImportPlanItem) -> Result<PlannedImport> {
    let client = hf_client(api)?;
    let library = api.try_primary()?.model_library.clone();
    let path = canonical_import_path(&item.path).await?;
    let files = import_item_files(&path, &item.paths).await?;
    let identification = identify_import_path(&client, &path, files, item.repo_id.clone()).await?;
    let mut plan = ModelImportPlan {
        path: path.display().to_string(),
        package: None,
        ingest: ImportIngestMode::Copy,
        requires_fetch_consent: false,
        reasons: Vec::new(),
        identification,
    };
    // A claimed repository whose published files are the whole of every
    // local weight file, some of them truncated copies, is planned as the
    // download those copies were part of: the truncated bytes are resumed,
    // and the complete file is verified against its published SHA-256.
    let claimed_truncated = plan
        .identification
        .source
        .is_none()
        .then_some(item.repo_id.as_deref())
        .flatten()
        .and_then(|claim| {
            plan.identification.candidates.iter().find(|candidate| {
                candidate.repo_id.eq_ignore_ascii_case(claim)
                    && candidate.match_kind == SourceMatchKind::Truncated
            })
        })
        .cloned();
    if let Some(candidate) = &claimed_truncated {
        plan.reasons.push(format!(
            "{} is the claimed source: it publishes every local weight file, {} of them as the \
             complete file of a truncated local copy. The local bytes are resumed, and the \
             complete file is verified against its published SHA-256; a file whose local \
             bytes are not its start is fetched whole",
            candidate.repo_id,
            candidate.truncated_files.len()
        ));
    }
    let Some(source) = plan.identification.source.clone().or(claimed_truncated) else {
        plan.reasons.push(match plan.identification.status {
            SourceIdentificationStatus::Ambiguous => {
                "Several repositories publish these bytes; choose one and plan again with its repo_id"
                    .into()
            }
            SourceIdentificationStatus::Unavailable => {
                "The source could not be searched; a copied import keeps pending_online_lookup"
                    .into()
            }
            _ => "No confirmed source; a copied import keeps pending_online_lookup".into(),
        });
        return Ok(PlannedImport {
            plan,
            prepared: None,
            source_repo: None,
        });
    };
    let Some(commit) = source.revision.clone() else {
        plan.reasons
            .push("The confirmed source has no immutable revision".into());
        return Ok(PlannedImport {
            plan,
            prepared: None,
            source_repo: None,
        });
    };
    let revision = DownloadRevision::from_commit(&commit).map_err(|_| PumasError::Validation {
        field: "revision".into(),
        message: format!("{commit} is not an immutable commit"),
    })?;
    // The request names the matched weights; a download adds the shard
    // indexes they need, as it does for a user's selection.
    // The files a truncated copy is part of are requested too: their local
    // bytes are resumed.
    let requested = source
        .matched_files
        .iter()
        .map(|file| file.repo_path.clone())
        .chain(
            source
                .truncated_files
                .iter()
                .map(|file| file.repo_path.clone()),
        )
        .filter(|path| !model_library::is_weight_index(path))
        .collect::<Vec<_>>();
    let mut prepared =
        prepare_source_download(&library, &client, &source.repo_id, &requested, &revision).await;
    // A diffusers package needs every pipeline component, including those
    // without weights (tokenizer, scheduler). The files the local package
    // holds at the published paths are the selection its user made.
    if prepared.as_ref().is_ok_and(|prepared| {
        prepared.request().bundle_format == Some(crate::models::BundleFormat::DiffusersDirectory)
    }) {
        match crate::model_library::source_identification::SourceIndex::repository_tree(
            client.as_ref(),
            &source.repo_id,
            &revision,
        )
        .await
        {
            Ok(tree) => {
                let published = tree
                    .lfs_files
                    .iter()
                    .map(|file| file.filename.as_str())
                    .chain(tree.regular_files.iter().map(String::as_str))
                    .collect::<std::collections::BTreeSet<_>>();
                let mut package = requested.clone();
                package.extend(
                    plan.identification
                        .local_files
                        .iter()
                        .map(|local| local.original_name.clone())
                        .filter(|name| published.contains(name.as_str()))
                        .filter(|name| !model_library::is_weight_index(name)),
                );
                package.sort();
                package.dedup();
                prepared = prepare_source_download(
                    &library,
                    &client,
                    &source.repo_id,
                    &package,
                    &revision,
                )
                .await;
            }
            Err(error) => prepared = Err(error),
        }
    }
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            plan.reasons.push(format!(
                "The download of the confirmed source could not be planned: {error}"
            ));
            return Ok(PlannedImport {
                plan,
                prepared: None,
                source_repo: None,
            });
        }
    };
    let selection_client = client.clone();
    let selection_request = prepared.request().clone();
    let selection_revision = revision.clone();
    let selection = client
        .run_download_invocation(move |context| async move {
            selection_client
                .resolve_download_selection_in_invocation(
                    &context,
                    &selection_request,
                    selection_revision,
                )
                .await
        })
        .await;
    let selection = match selection {
        Ok(selection) => selection,
        Err(error) => {
            plan.reasons.push(format!(
                "The download's file selection could not be resolved: {error}"
            ));
            return Ok(PlannedImport {
                plan,
                prepared: None,
                source_repo: None,
            });
        }
    };
    let mut files = Vec::with_capacity(selection.files().len());
    for file in selection.files() {
        let matched = source
            .matched_files
            .iter()
            .find(|matched| matched.repo_path == file.filename);
        let truncated = source
            .truncated_files
            .iter()
            .find(|shortfall| shortfall.repo_path == file.filename);
        let regular = selection
            .tree()
            .regular_file_details
            .iter()
            .flatten()
            .find(|published| published.filename == file.filename);
        let verification_of = |matched: &crate::models::SourceFileMatch| {
            if matched.git_oid.is_some() {
                PlannedFileVerification::GitBlobOid
            } else {
                PlannedFileVerification::LfsSha256
            }
        };
        let planned = if let Some(matched) = matched {
            PlannedPackageFile {
                repo_path: file.filename.clone(),
                size: file.size.or(Some(matched.size)),
                sha256: Some(matched.sha256.clone()),
                state: PlannedPackageFileState::Local,
                local_path: Some(matched.local_path.clone()),
                verification: Some(verification_of(matched)),
                reused_bytes: Some(matched.size),
                fetch_bytes: Some(0),
            }
        } else if let Some(shortfall) = truncated.filter(|_| file.sha256.is_some()) {
            // Only an LFS file's bytes are resumed: its published SHA-256
            // verifies the assembled file. The prefix itself cannot be
            // checked before the rest arrives.
            PlannedPackageFile {
                repo_path: file.filename.clone(),
                size: file.size,
                sha256: file.sha256.clone(),
                state: PlannedPackageFileState::Truncated,
                local_path: Some(shortfall.local_path.clone()),
                verification: None,
                reused_bytes: Some(shortfall.local_size),
                fetch_bytes: Some(
                    shortfall
                        .published_size
                        .saturating_sub(shortfall.local_size),
                ),
            }
        } else if let Some(copy) =
            verified_local_copy(&plan.identification, &file.filename, file, regular).await?
        {
            let size = file.size.or(regular.map(|published| published.size));
            PlannedPackageFile {
                repo_path: file.filename.clone(),
                size,
                sha256: Some(copy.sha256),
                state: PlannedPackageFileState::Local,
                local_path: Some(copy.path),
                verification: Some(copy.verification),
                reused_bytes: size,
                fetch_bytes: Some(0),
            }
        } else {
            let size = file.size.or(regular.map(|published| published.size));
            PlannedPackageFile {
                repo_path: file.filename.clone(),
                size,
                sha256: file.sha256.clone(),
                state: PlannedPackageFileState::Missing,
                local_path: None,
                verification: None,
                reused_bytes: Some(0),
                fetch_bytes: size,
            }
        };
        if planned.state == PlannedPackageFileState::Truncated {
            plan.reasons.push(format!(
                "{}: {} on disk reused, {} to fetch",
                planned.repo_path,
                display_bytes(planned.reused_bytes.unwrap_or(0)),
                display_bytes(planned.fetch_bytes.unwrap_or(0))
            ));
        }
        files.push(planned);
    }
    let missing = files
        .iter()
        .filter(|file| file.state != PlannedPackageFileState::Local)
        .collect::<Vec<_>>();
    // Only what is not on disk is fetched: the rest of a truncated file.
    let missing_bytes = missing.iter().try_fold(0_u64, |total, file| {
        file.fetch_bytes.map(|size| total + size)
    });
    let model_id = prepared.model_ref().model_id.clone();
    let existing_model_id = library
        .index()
        .holds_model(&model_id)?
        .then(|| model_id.clone());
    let destination = library.build_artifact_model_path(
        prepared.model_type(),
        prepared.architecture_family(),
        prepared.selected_artifact_id(),
    );
    plan.requires_fetch_consent = !missing.is_empty();
    if let Some(existing) = &existing_model_id {
        plan.reasons
            .push(format!("{existing} is already in the library"));
    }
    plan.package = Some(ImportPackagePlan {
        repo_id: source.repo_id.clone(),
        revision: commit,
        requested_files: prepared.request().filenames.clone().unwrap_or_default(),
        model_id,
        selected_artifact_id: prepared.selected_artifact_id().to_string(),
        model_type: prepared.model_type().to_string(),
        pipeline_tag: prepared.request().pipeline_tag.clone(),
        destination: destination.display().to_string(),
        missing_files: missing.iter().map(|file| file.repo_path.clone()).collect(),
        missing_bytes,
        existing_model_id,
        files,
    });
    plan.ingest = ImportIngestMode::Download;
    Ok(PlannedImport {
        plan,
        prepared: Some(prepared),
        source_repo: Some(source.repo_id),
    })
}

/// "3.8 GB": a byte count for people, in the plan's reasons.
fn display_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A verified local copy of one selected file.
struct VerifiedLocalCopy {
    path: String,
    sha256: String,
    verification: PlannedFileVerification,
}

/// A local copy of a selected file that is not one of the matched weights:
/// a config, tokenizer, card or other companion. An LFS file must equal its
/// published SHA-256; a file published outside LFS must equal its published
/// size and Git blob id. The same path is preferred, then the same name.
async fn verified_local_copy(
    identification: &SourceIdentification,
    repo_path: &str,
    selected: &crate::model_library::SelectedDownloadFile,
    regular: Option<&crate::model_library::RegularFileInfo>,
) -> Result<Option<VerifiedLocalCopy>> {
    let expected_size = match (selected.size, regular) {
        (Some(size), _) => size,
        (None, Some(published)) => published.size,
        (None, None) => return Ok(None),
    };
    let name = repo_path.rsplit('/').next().unwrap_or(repo_path);
    let same_size = identification
        .local_files
        .iter()
        .filter(|local| local.size == expected_size)
        .collect::<Vec<_>>();
    let ordered = same_size
        .iter()
        .filter(|local| local.original_name == repo_path)
        .chain(same_size.iter().filter(|local| {
            local.original_name != repo_path
                && local
                    .original_name
                    .rsplit('/')
                    .next()
                    .is_some_and(|local_name| local_name.eq_ignore_ascii_case(name))
        }));
    for local in ordered {
        let path = Path::new(&local.path);
        if let Some(published) = selected.sha256.as_deref() {
            let digest = match &local.sha256 {
                Some(digest) => digest.clone(),
                None => {
                    crate::model_library::source_identification::local_sha256(path, expected_size)
                        .await?
                }
            };
            if digest.eq_ignore_ascii_case(published) {
                return Ok(Some(VerifiedLocalCopy {
                    path: local.path.clone(),
                    sha256: digest,
                    verification: PlannedFileVerification::LfsSha256,
                }));
            }
        } else if let Some(published) = regular {
            let (git_oid, sha256) =
                crate::model_library::source_identification::local_git_digests(path).await?;
            if git_oid.eq_ignore_ascii_case(&published.git_oid) {
                return Ok(Some(VerifiedLocalCopy {
                    path: local.path.clone(),
                    sha256,
                    verification: PlannedFileVerification::GitBlobOid,
                }));
            }
        }
    }
    Ok(None)
}

/// Local weight files of an existing record, by their recorded original
/// names and digests, so re-identification never rehashes known bytes or
/// searches by the library's renamed file names.
fn recorded_local_files(model_dir: &Path, metadata: &ModelMetadata) -> Result<Vec<LocalInputFile>> {
    match metadata.files.as_ref().filter(|files| !files.is_empty()) {
        Some(files) => Ok(files
            .iter()
            .filter_map(|file| Some((file, recorded_file(model_dir, &file.name)?)))
            .filter(|(_, path)| path.is_file())
            .map(|(file, path)| LocalInputFile {
                path,
                original_name: Some(
                    file.original_name
                        .clone()
                        .unwrap_or_else(|| file.name.clone()),
                ),
                known_sha256: file.sha256.clone().filter(|digest| digest.len() == 64),
            })
            .collect()),
        None => collect_local_files(model_dir).map(|files| {
            files
                .into_iter()
                .filter(|file| {
                    file.original_name
                        .as_deref()
                        .is_none_or(|name| name != "metadata.json" && name != "overrides.json")
                })
                .collect()
        }),
    }
}

/// Identify an existing record from its recorded files.
pub(super) async fn identify_recorded_model(
    client: &HuggingFaceClient,
    model_dir: &Path,
    metadata: &ModelMetadata,
) -> Result<SourceIdentification> {
    let files_dir = model_dir.to_path_buf();
    let files_metadata = metadata.clone();
    let files =
        tokio::task::spawn_blocking(move || recorded_local_files(&files_dir, &files_metadata))
            .await
            .map_err(|error| PumasError::Other(format!("Model file listing failed: {error}")))??;
    identify_files(client, files, metadata.repo_id.clone()).await
}

/// The legacy single-file lookup, answered by the reverse search. A source
/// is `hash` at confidence 1.0 only when its bytes are confirmed; every other
/// answer requires confirmation. `None` when no candidate corresponds.
pub(super) async fn lookup_metadata_for_file(
    client: &HuggingFaceClient,
    path: &Path,
) -> Result<Option<model_library::HfMetadataResult>> {
    use crate::models::SourceMatchKind;

    let identification = identify_files(
        client,
        vec![LocalInputFile {
            path: path.to_path_buf(),
            original_name: None,
            known_sha256: None,
        }],
        None,
    )
    .await?;
    if identification.status == SourceIdentificationStatus::Unavailable {
        return Err(PumasError::Network {
            message: identification.reasons.join("; "),
            cause: None,
        });
    }
    let candidate = identification.source.clone().or_else(|| {
        identification
            .candidates
            .iter()
            .find(|candidate| {
                !matches!(
                    candidate.match_kind,
                    SourceMatchKind::NoMatch | SourceMatchKind::Unchecked
                )
            })
            .cloned()
    });
    let Some(candidate) = candidate else {
        return Ok(None);
    };
    let byte_match = candidate.match_kind == SourceMatchKind::AllFilesMatch;
    let matched = candidate.matched_files.first();
    let model = client.get_model_info_cached(&candidate.repo_id).await?;
    Ok(Some(model_library::HfMetadataResult {
        repo_id: candidate.repo_id.clone(),
        official_name: Some(model.name),
        family: None,
        model_type: Some(model.kind),
        subtype: None,
        variant: None,
        precision: None,
        tags: vec![],
        base_model: None,
        download_url: Some(model.url),
        release_date: model.release_date,
        model_card_json: model
            .model_card
            .as_ref()
            .and_then(|card| serde_json::to_string(card).ok()),
        license_status: model
            .license
            .or_else(|| Some("license_unknown".to_string())),
        description: None,
        match_confidence: if !candidate.requires_confirmation {
            1.0
        } else if byte_match {
            0.9
        } else {
            0.5
        },
        match_method: if byte_match { "hash" } else { "filename_fuzzy" }.to_string(),
        requires_confirmation: candidate.requires_confirmation,
        hash_mismatch: candidate.match_kind == SourceMatchKind::NameOnly,
        matched_filename: matched.map(|file| file.repo_path.clone()).or_else(|| {
            candidate
                .truncated_files
                .first()
                .map(|file| file.repo_path.clone())
        }),
        pending_full_verification: false,
        fast_hash: None,
        expected_sha256: matched.map(|file| file.sha256.clone()),
    }))
}

/// Records whose source is not established: copied imports, records still
/// pending online lookup, and records matched by anything weaker than bytes.
fn needs_reidentification(metadata: &ModelMetadata) -> bool {
    let source = metadata.match_source.as_deref();
    if matches!(source, Some("download" | "download_partial")) {
        return false;
    }
    metadata.pending_online_lookup != Some(false)
        || source == Some("import")
        || (source == Some("hf") && metadata.match_method.as_deref() != Some("hash"))
}

/// Every top-level field re-identification changes, with short renderings of
/// the old and new values. Structured values are summarized, not dumped.
fn record_changes(
    before: &ModelMetadata,
    after: &ModelMetadata,
) -> Result<BTreeMap<String, [Option<String>; 2]>> {
    let render = |value: Option<&serde_json::Value>| match value {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        Some(value @ (serde_json::Value::Bool(_) | serde_json::Value::Number(_))) => {
            Some(value.to_string())
        }
        Some(serde_json::Value::Array(items)) => Some(format!("{} items", items.len())),
        Some(serde_json::Value::Object(fields)) => Some(format!("{} fields", fields.len())),
    };
    let before = serde_json::to_value(before)?;
    let after = serde_json::to_value(after)?;
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Ok(BTreeMap::new());
    };
    Ok(before
        .keys()
        .chain(after.keys())
        .filter(|field| field.as_str() != "updated_date")
        .filter(|field| before.get(*field) != after.get(*field))
        .map(|field| {
            (
                field.clone(),
                [render(before.get(field)), render(after.get(field))],
            )
        })
        .collect())
}

impl PumasApi {
    /// Progress of the automatic background source lookup: counts per state
    /// and each record this instance has queued or looked up.
    pub fn source_lookup_status(&self) -> Result<crate::models::BackgroundLookupStatus> {
        Ok(self.try_primary()?.source_lookup.status())
    }

    /// The lookup answer every library record holds, whichever instance or
    /// request recorded it: `applied`, `needs_confirmation` with the
    /// repositories to choose from, or `lookup_not_found` with when and why.
    /// Records no lookup has answered are not listed.
    pub async fn source_lookup_records(&self) -> Result<Vec<RecordedSourceLookup>> {
        let library = self.try_primary()?.model_library.clone();
        Ok(recorded_lookups(library.list_models().await?))
    }

    /// Identify the repository, revision and files a local path came from.
    /// Exact evidence (SHA-256 against published LFS files) confirms a source;
    /// names only nominate candidates, which always require confirmation.
    pub async fn identify_model_source(
        &self,
        path: &str,
        repo_id: Option<String>,
    ) -> Result<SourceIdentification> {
        let client = hf_client(self)?;
        let path = canonical_import_path(path).await?;
        let files = import_item_files(&path, &[]).await?;
        identify_import_path(&client, &path, files, repo_id).await
    }

    /// Plan imports: per path, the identification, the download a user would
    /// have made for the confirmed source, what is local, what is missing and
    /// where the model would live. Read-only.
    pub async fn plan_model_import(
        &self,
        items: Vec<ModelImportPlanItem>,
    ) -> Result<Vec<ModelImportPlan>> {
        let mut plans = Vec::with_capacity(items.len());
        for item in &items {
            plans.push(plan_path(self, item).await?.plan);
        }
        Ok(plans)
    }

    /// Ingest a local path through the download of its confirmed source. The
    /// plan is rebuilt here; the caller's acceptance is never trusted as
    /// evidence. Completion is observed like any download.
    pub async fn start_source_import(
        &self,
        request: SourceImportRequest,
    ) -> Result<SourceImportStarted> {
        let client = hf_client(self)?;
        let library: Arc<ModelLibrary> = self.try_primary()?.model_library.clone();
        let planned = plan_path(
            self,
            &ModelImportPlanItem {
                path: request.path.clone(),
                repo_id: Some(request.repo_id.clone()),
                paths: request.paths.clone(),
            },
        )
        .await?;
        let refuse = |message: String| PumasError::Validation {
            field: "import.source".into(),
            message,
        };
        let plan = planned.plan;
        planned
            .source_repo
            .as_ref()
            .filter(|source| source.eq_ignore_ascii_case(&request.repo_id))
            .ok_or_else(|| {
                refuse(format!(
                    "{} is not the confirmed source of {}: {}",
                    request.repo_id,
                    plan.path,
                    plan.identification
                        .reasons
                        .iter()
                        .chain(plan.reasons.iter())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("; ")
                ))
            })?;
        let (Some(package), Some(prepared)) = (plan.package.as_ref(), planned.prepared) else {
            return Err(refuse(plan.reasons.join("; ")));
        };
        if let Some(expected) = request.revision.as_deref() {
            if !expected.eq_ignore_ascii_case(&package.revision) {
                return Err(refuse(format!(
                    "{} moved from {expected} to {} since the plan; plan again",
                    package.repo_id, package.revision
                )));
            }
        }
        if let Some(existing) = &package.existing_model_id {
            return Err(refuse(format!("{existing} is already in the library")));
        }
        if !package.missing_files.is_empty() && !request.fetch_missing {
            return Err(refuse(format!(
                "The local copy lacks {} of the package; consent to fetching them (fetch_missing) or import without a source: {}",
                package.missing_files.len(),
                package.missing_files.join(", ")
            )));
        }
        let seeds = package
            .files
            .iter()
            .filter_map(|file| match file.state {
                PlannedPackageFileState::Local => Some(DownloadSeed {
                    repo_path: file.repo_path.clone(),
                    local_path: PathBuf::from(file.local_path.as_ref()?),
                    sha256: file.sha256.clone()?,
                    size: file.size?,
                    attested: file.verification == Some(PlannedFileVerification::GitBlobOid),
                    partial: false,
                }),
                // The local bytes seed the download's partial file; the
                // download resumes after them and verifies the whole file.
                PlannedPackageFileState::Truncated => Some(DownloadSeed {
                    repo_path: file.repo_path.clone(),
                    local_path: PathBuf::from(file.local_path.as_ref()?),
                    sha256: file.sha256.clone()?,
                    size: file.reused_bytes?,
                    attested: false,
                    partial: true,
                }),
                PlannedPackageFileState::Missing => None,
            })
            .collect::<Vec<_>>();
        let expected = prepared.model_ref().clone();
        let download_id = PumasApi::start_prepared_hf_download_seeded(
            library,
            client,
            prepared,
            Some(&expected),
            seeds,
        )
        .await?;
        Ok(SourceImportStarted {
            path: plan.path.clone(),
            download_id,
            model_id: package.model_id.clone(),
            repo_id: package.repo_id.clone(),
            revision: package.revision.clone(),
            ingested_files: package
                .files
                .iter()
                .filter(|file| file.state == PlannedPackageFileState::Local)
                .map(|file| file.repo_path.clone())
                .collect(),
            fetched_files: package.missing_files.clone(),
        })
    }

    /// Re-identify existing records whose source is not established, without
    /// moving or copying their files. A dry run reports what would change.
    /// Only a byte-confirmed source is applied; otherwise the outcome
    /// (`lookup_not_found`, `needs_confirmation`) is recorded on the record.
    /// `claims` names the repository the user chose for a record, which
    /// resolves an ambiguous match when its bytes match.
    pub async fn reidentify_imported_models(
        &self,
        model_ids: Option<Vec<String>>,
        dry_run: bool,
        claims: BTreeMap<String, String>,
    ) -> Result<ReidentificationReport> {
        let client = hf_client(self)?;
        let library = self.try_primary()?.model_library.clone();
        let explicit = model_ids.is_some();
        let ids = match model_ids {
            Some(ids) => ids,
            None => library
                .list_models()
                .await?
                .into_iter()
                .map(|record| record.id)
                .collect(),
        };
        let mut report = ReidentificationReport {
            dry_run,
            items: Vec::new(),
        };
        for model_id in ids {
            let selection = if explicit {
                RecordSelection::Any
            } else {
                RecordSelection::Unidentified
            };
            let options = ReidentifyOptions {
                dry_run,
                automatic: false,
                claim: claims.get(&model_id).cloned(),
                selection,
            };
            if let Some(item) = reidentify_record(&client, &library, &model_id, options).await? {
                report.items.push(item);
            }
        }
        Ok(report)
    }
}

/// Which records a re-identification considers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordSelection {
    /// Any record (an explicit request).
    Any,
    /// Records whose source is not established.
    Unidentified,
    /// Records whose source is not established and that no lookup has
    /// answered yet (the automatic background lookup).
    NeverLookedUp,
}

pub(super) struct ReidentifyOptions {
    pub dry_run: bool,
    pub automatic: bool,
    pub claim: Option<String>,
    pub selection: RecordSelection,
}

pub(super) fn is_selected(metadata: &ModelMetadata, selection: RecordSelection) -> bool {
    match selection {
        RecordSelection::Any => true,
        RecordSelection::Unidentified => needs_reidentification(metadata),
        RecordSelection::NeverLookedUp => {
            needs_reidentification(metadata) && metadata.source_lookup.is_none()
        }
    }
}

/// Copy what re-identification establishes from `from` onto the current
/// record, leaving every other field as concurrently written.
fn copy_identified_fields(from: &ModelMetadata, to: &mut ModelMetadata) {
    to.repo_id = from.repo_id.clone();
    to.upstream_revision = from.upstream_revision.clone();
    to.pipeline_tag = from.pipeline_tag.clone();
    to.huggingface_evidence = from.huggingface_evidence.clone();
    to.release_date = from.release_date.clone();
    to.download_url = from.download_url.clone();
    to.model_card = from.model_card.clone();
    to.license_status = from.license_status.clone();
    to.match_source = from.match_source.clone();
    to.match_method = from.match_method.clone();
    to.match_confidence = from.match_confidence;
    to.pending_online_lookup = from.pending_online_lookup;
    to.metadata_needs_review = from.metadata_needs_review;
    to.review_reasons = from.review_reasons.clone();
    to.review_status = from.review_status.clone();
    to.task_type_primary = from.task_type_primary.clone();
    to.task_classification_source = from.task_classification_source.clone();
    to.task_classification_confidence = from.task_classification_confidence;
    to.input_modalities = from.input_modalities.clone();
    to.output_modalities = from.output_modalities.clone();
    to.source_lookup = from.source_lookup.clone();
    to.lookup_attempts = from.lookup_attempts;
    to.last_lookup_attempt = from.last_lookup_attempt.clone();
    to.updated_date = from.updated_date.clone();
}

fn lookup_record(
    state: crate::models::SourceLookupState,
    reason: String,
    candidates: Vec<String>,
    automatic: bool,
) -> crate::models::SourceLookupRecord {
    crate::models::SourceLookupRecord {
        state,
        at: chrono::Utc::now().to_rfc3339(),
        reason,
        candidates,
        automatic,
    }
}

/// Re-identify one record. `Ok(None)` when the record has no metadata or is
/// not selected. An identification that could not run (offline) records
/// nothing and is reported with status `unavailable`; network failures of
/// the source snapshot are returned as errors for the caller to defer.
pub(super) async fn reidentify_record(
    client: &HuggingFaceClient,
    library: &Arc<ModelLibrary>,
    model_id: &str,
    options: ReidentifyOptions,
) -> Result<Option<ReidentificationItem>> {
    use crate::models::SourceLookupState;

    let model_dir = library.library_root().join(model_id);
    let load_library = library.clone();
    let load_dir = model_dir.clone();
    let Some(metadata) = tokio::task::spawn_blocking(move || load_library.load_metadata(&load_dir))
        .await
        .map_err(|error| PumasError::Other(format!("Metadata load failed: {error}")))??
    else {
        return Ok(None);
    };
    if !is_selected(&metadata, options.selection) {
        return Ok(None);
    }
    let claimed = options.claim.clone().or_else(|| metadata.repo_id.clone());
    let files_dir = model_dir.clone();
    let files_metadata = metadata.clone();
    let files =
        tokio::task::spawn_blocking(move || recorded_local_files(&files_dir, &files_metadata))
            .await
            .map_err(|error| PumasError::Other(format!("Model file listing failed: {error}")))??;
    let identification = identify_files(client, files, claimed).await?;
    let mut item = ReidentificationItem {
        model_id: model_id.to_string(),
        changes: BTreeMap::new(),
        applied: false,
        reasons: Vec::new(),
        lookup: None,
        identification,
    };
    let now = chrono::Utc::now().to_rfc3339();
    let mut updated = metadata.clone();
    updated.lookup_attempts = Some(metadata.lookup_attempts.unwrap_or(0) + 1);
    updated.last_lookup_attempt = Some(now.clone());

    // A negative or weak answer reached while part of the search failed is
    // not an answer: it is deferred like an unreachable Hub.
    let incomplete_negative = item.identification.incomplete
        && matches!(
            item.identification.status,
            SourceIdentificationStatus::Unidentified
                | SourceIdentificationStatus::NeedsConfirmation
        );
    match (
        &item.identification.status,
        item.identification.source.clone(),
    ) {
        (_, None) if incomplete_negative => {
            item.reasons.push(
                "Part of the search failed; the answer may change, so nothing is recorded and the lookup is retried later"
                    .into(),
            );
            return Ok(Some(item));
        }
        (SourceIdentificationStatus::Unavailable, _) => {
            item.reasons.push(
                "The source could not be searched now; nothing is recorded and the lookup is retried later"
                    .into(),
            );
            return Ok(Some(item));
        }
        (_, Some(source)) => {
            let revision = DownloadRevision::from_commit(source.revision.as_deref().unwrap_or(""))
                .map_err(|_| PumasError::Validation {
                    field: "revision".into(),
                    message: "Confirmed source has no immutable revision".into(),
                })?;
            let (remote, evidence) = client
                .get_model_snapshot_at_revision(&source.repo_id, &revision)
                .await?;
            updated.repo_id = Some(source.repo_id.clone());
            updated.upstream_revision = revision.as_persisted().map(ToOwned::to_owned);
            updated.pipeline_tag = evidence
                .pipeline_tag
                .clone()
                .or_else(|| Some(remote.kind.clone()).filter(|kind| kind != "unknown"));
            updated.huggingface_evidence = Some(evidence);
            updated.release_date = remote.release_date.clone().or(updated.release_date);
            updated.download_url = Some(remote.url.clone());
            if remote.model_card.is_some() {
                updated.model_card = remote.model_card.clone();
            }
            updated.license_status = remote
                .license
                .clone()
                .or_else(|| Some("license_unknown".into()));
            updated.match_source = Some("hf".into());
            updated.match_method = Some("hash".into());
            updated.match_confidence = Some(1.0);
            updated.pending_online_lookup = Some(false);
            updated.metadata_needs_review = Some(false);
            updated.review_reasons = Some(Vec::new());
            updated.review_status = Some("not_required".into());
            model_library::apply_pipeline_task_semantics(
                library.index(),
                &mut updated,
                !options.dry_run,
            )?;
            updated.source_lookup = Some(lookup_record(
                SourceLookupState::Applied,
                source.reasons.first().cloned().unwrap_or_else(|| {
                    format!(
                        "Every weight file equals a file {} publishes",
                        source.repo_id
                    )
                }),
                vec![source.repo_id.clone()],
                options.automatic,
            ));
        }
        (SourceIdentificationStatus::Unidentified, None) => {
            updated.source_lookup = Some(lookup_record(
                SourceLookupState::LookupNotFound,
                item.identification.reasons.join("; "),
                Vec::new(),
                options.automatic,
            ));
            item.reasons
                .push("No candidate publishes these bytes; the record keeps its metadata".into());
        }
        (_, None) => {
            let candidates = item
                .identification
                .candidates
                .iter()
                .filter(|candidate| {
                    !matches!(
                        candidate.match_kind,
                        crate::models::SourceMatchKind::NoMatch
                            | crate::models::SourceMatchKind::Unchecked
                    )
                })
                .map(|candidate| candidate.repo_id.clone())
                .collect::<Vec<_>>();
            updated.source_lookup = Some(lookup_record(
                SourceLookupState::NeedsConfirmation,
                item.identification.reasons.join("; "),
                candidates,
                options.automatic,
            ));
            item.reasons.push(
                "Only ambiguous or weaker matches exist; nothing is applied until a user confirms one"
                    .into(),
            );
        }
    }
    item.lookup = updated.source_lookup.clone();
    item.changes = record_changes(&metadata, &updated)?;
    if !options.dry_run && !item.changes.is_empty() {
        updated.updated_date = Some(now);
        let applied =
            item.lookup.as_ref().map(|lookup| lookup.state) == Some(SourceLookupState::Applied);
        // The record may have been answered (a user confirmation, another
        // lookup) while this one searched. The background lookup writes only
        // if the record is still unanswered; a user's request always writes.
        let written = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let write = written.clone();
        let automatic = options.automatic;
        let selection = options.selection;
        library
            .update_metadata(&model_dir, move |current| {
                if automatic && !is_selected(current, selection) {
                    return;
                }
                copy_identified_fields(&updated, current);
                write.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .await?;
        if !written.load(std::sync::atomic::Ordering::SeqCst) {
            item.lookup = None;
            item.reasons.push(
                "The record was answered meanwhile; this lookup's result was discarded".into(),
            );
            return Ok(Some(item));
        }
        library.index_model_dir(&model_dir).await?;
        item.applied = applied;
    }
    Ok(Some(item))
}

/// The lookup answers held by `records`, in their order. A record whose
/// answer does not decode is left out rather than guessed.
fn recorded_lookups(records: Vec<crate::ModelRecord>) -> Vec<RecordedSourceLookup> {
    records
        .into_iter()
        .filter_map(|record| {
            let lookup = record.metadata.get("source_lookup")?.clone();
            let lookup = serde_json::from_value::<SourceLookupRecord>(lookup).ok()?;
            Some(RecordedSourceLookup {
                model_id: record.id,
                lookup,
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "import_source_tests.rs"]
mod tests;
