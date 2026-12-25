//! Model import and file-inspection wire declarations (SF-01 family B1).
//!
//! These are the types the import handlers (`handlers/models/imports.rs`)
//! deserialize and serialize, so the exported desktop declaration is the
//! producer's own shape. The handlers keep accepting the camelCase aliases
//! and unknown fields they always accepted; the desktop sends the canonical
//! spelling only.

use pumas_library::model_library::HfMetadataResult;
use pumas_library::models::{
    BackgroundLookupStatus, ImportPathClassification, ModelImportPlan, ModelImportPlanItem,
    ModelImportResult, RecordedSourceLookup, ReidentificationReport, SourceImportRequest,
    SourceImportStarted,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// `import_external_diffusers_directory` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ExternalDiffusersImportParams {
    #[serde(alias = "sourcePath")]
    pub source_path: String,
    pub family: String,
    #[serde(alias = "officialName")]
    pub official_name: String,
    #[serde(default, alias = "repoId")]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

/// `classify_model_import_paths` request. At least one path is required.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ClassifyModelImportPathsParams {
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1)))]
    pub paths: Vec<String>,
}

/// `plan_model_import` request. At least one item is required.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct PlanModelImportParams {
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1)))]
    pub items: Vec<ModelImportPlanItem>,
}

/// `start_source_import` request: the core source-import request as sent.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct StartSourceImportParams(pub SourceImportRequest);

/// `reidentify_imported_models` request. An omitted or null `dry_run` is a
/// dry run: writing must be asked for.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ReidentifyImportedModelsParams {
    #[serde(default, alias = "modelIds")]
    pub model_ids: Option<Vec<String>>,
    #[serde(default, alias = "dryRun")]
    pub dry_run: Option<bool>,
    /// Caller-claimed sources: model ID to repository ID.
    #[serde(default)]
    pub claims: Option<BTreeMap<String, String>>,
}

/// Request naming one existing local model file (`lookup_hf_metadata_for_file`,
/// `validate_file_type`, `get_embedded_metadata`).
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelFileParams {
    #[serde(alias = "filePath")]
    pub file_path: String,
}

/// `lookup_hf_metadata_for_bundle_directory` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct BundleDirectoryParams {
    #[serde(alias = "directoryPath")]
    pub directory_path: String,
}

/// `detect_sharded_sets` request.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct DetectShardedSetsParams {
    pub files: Vec<String>,
}

/// `search_hf_models` request. `limit` defaults to 25 results and
/// `hydrate_limit` (results enriched with download details) to `limit`.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SearchHfModelsParams {
    pub query: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default, alias = "hydrateLimit")]
    pub hydrate_limit: Option<usize>,
    /// Ask Hugging Face again instead of reusing a cached result (an explicit
    /// user refresh). Cached results never expire by age.
    #[serde(default)]
    pub refresh: Option<bool>,
    /// Models Pumas has seen that match: `only` answers with them at once and
    /// sends no request; `include` adds those the search does not list after
    /// its own results. By default (`none`) they answer only when Hugging
    /// Face does not.
    #[serde(default)]
    pub local: Option<pumas_library::model_library::HfLocalMatches>,
    /// Names one search box. While its searches keep coming only the last is
    /// sent to Hugging Face; the others return `superseded`.
    #[serde(default)]
    pub session: Option<String>,
}

/// `set_hf_cache_settings` request: the size bound over the Hugging Face
/// caches together, in bytes. 0 is refused with a reason.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SetHfCacheSettingsParams {
    pub max_bytes: u64,
}

/// `set_card_media_settings` request: how much of the media its card embeds
/// each model may store.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SetCardMediaSettingsParams {
    /// Bytes per model. 0 turns saving card media off.
    pub max_bytes: u64,
    /// Files per model.
    pub max_files: u32,
}

/// `import_batch` result: one result per requested import.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ImportBatchOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    imported: usize,
    failed: usize,
    results: Vec<ModelImportResult>,
}

impl ImportBatchOutcome {
    pub(crate) fn new(results: Vec<ModelImportResult>) -> Self {
        let imported = results.iter().filter(|result| result.success).count();
        Self {
            success: true,
            imported,
            failed: results.len() - imported,
            results,
        }
    }
}

/// `classify_model_import_paths` result: one classification per requested
/// path, so never empty.
#[derive(Debug, Serialize)]
#[serde(transparent)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ImportPathClassificationsOutcome(
    #[cfg_attr(feature = "export-contract", schemars(length(min = 1)))]
    pub  Vec<ImportPathClassification>,
);

/// `plan_model_import` result.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ModelImportPlansOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    plans: Vec<ModelImportPlan>,
}

impl ModelImportPlansOutcome {
    pub(crate) fn new(plans: Vec<ModelImportPlan>) -> Self {
        Self {
            success: true,
            plans,
        }
    }
}

/// `start_source_import` result.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SourceImportStartedOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    import: SourceImportStarted,
}

impl SourceImportStartedOutcome {
    pub(crate) fn new(import: SourceImportStarted) -> Self {
        Self {
            success: true,
            import,
        }
    }
}

/// `reidentify_imported_models` result.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ReidentificationOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    report: ReidentificationReport,
}

impl ReidentificationOutcome {
    pub(crate) fn new(report: ReidentificationReport) -> Self {
        Self {
            success: true,
            report,
        }
    }
}

/// `get_source_lookup_status` result: background lookup progress and the
/// lookup answer each library record holds.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct SourceLookupStatusOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    status: BackgroundLookupStatus,
    records: Vec<RecordedSourceLookup>,
}

impl SourceLookupStatusOutcome {
    pub(crate) fn new(status: BackgroundLookupStatus, records: Vec<RecordedSourceLookup>) -> Self {
        Self {
            success: true,
            status,
            records,
        }
    }
}

/// `lookup_hf_metadata_for_file` / `lookup_hf_metadata_for_bundle_directory`
/// result: a match, no match, or the public reason the lookup failed.
#[derive(Debug, Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum HfMetadataLookupOutcome {
    Found(Box<HfMetadataLookupFound>),
    NotFound(HfMetadataLookupNotFound),
    Failed(HfMetadataLookupFailed),
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfMetadataLookupFound {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    found: bool,
    metadata: HfMetadataResult,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfMetadataLookupNotFound {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = false)))]
    found: bool,
    metadata: (),
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct HfMetadataLookupFailed {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = false)))]
    success: bool,
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = false)))]
    found: bool,
    error: String,
}

impl HfMetadataLookupOutcome {
    pub(crate) fn new(lookup: pumas_library::Result<Option<HfMetadataResult>>) -> Self {
        match lookup {
            Ok(Some(metadata)) => Self::Found(Box::new(HfMetadataLookupFound {
                success: true,
                found: true,
                metadata,
            })),
            Ok(None) => Self::NotFound(HfMetadataLookupNotFound {
                success: true,
                found: false,
                metadata: (),
            }),
            Err(error) => Self::Failed(HfMetadataLookupFailed {
                success: false,
                found: false,
                error: super::PublicError::from(&error).message.into_owned(),
            }),
        }
    }
}

/// `detect_sharded_sets` result: shard-set name to its member paths.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct ShardedSetsOutcome {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    sets: BTreeMap<String, Vec<String>>,
}

impl ShardedSetsOutcome {
    pub(crate) fn new(sets: BTreeMap<String, Vec<String>>) -> Self {
        Self {
            success: true,
            sets,
        }
    }
}

/// The file kinds `get_embedded_metadata` reads, and `unsupported` for any
/// other file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum EmbeddedMetadataFileType {
    Gguf,
    Safetensors,
    Unsupported,
}

/// `get_embedded_metadata` result: the file's embedded metadata (GGUF
/// key/values or the safetensors header), or the reason it was not read.
#[derive(Debug, Serialize)]
#[serde(untagged)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) enum EmbeddedMetadataOutcome {
    Read(EmbeddedMetadataRead),
    Failed(EmbeddedMetadataFailed),
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct EmbeddedMetadataRead {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = true)))]
    success: bool,
    file_type: EmbeddedMetadataFileType,
    /// Free-form metadata as stored in the file.
    metadata: Value,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "export-contract", derive(schemars::JsonSchema))]
pub(crate) struct EmbeddedMetadataFailed {
    #[cfg_attr(feature = "export-contract", schemars(extend("const" = false)))]
    success: bool,
    file_type: EmbeddedMetadataFileType,
    error: String,
    metadata: (),
}

impl EmbeddedMetadataOutcome {
    pub(crate) fn read(file_type: EmbeddedMetadataFileType, metadata: Value) -> Self {
        Self::Read(EmbeddedMetadataRead {
            success: true,
            file_type,
            metadata,
        })
    }

    pub(crate) fn failed(file_type: EmbeddedMetadataFileType, error: String) -> Self {
        Self::Failed(EmbeddedMetadataFailed {
            success: false,
            file_type,
            error,
            metadata: (),
        })
    }
}

/// Producer evidence for the import declarations: values built by the
/// production outcome constructors, classification and shard detection run on
/// real temporary files, and every optional field populated somewhere. Request
/// probes record whether the Rust request type accepts each desktop request.
#[cfg(feature = "export-contract")]
pub(crate) fn model_import_fixtures() -> anyhow::Result<Value> {
    use pumas_library::models::{
        BackgroundLookupCounts, BackgroundLookupModel, BackgroundLookupState,
        BundleComponentManifestEntry, BundleComponentState, BundleFormat,
        FileTypeValidationResponse, ImportIngestMode, ImportPackagePlan, ImportPathCandidate,
        ImportPathCandidateKind, ImportPathClassificationKind, LocalSourceFile,
        PlannedFileVerification, PlannedPackageFile, PlannedPackageFileState, ReidentificationItem,
        SecurityTier, SourceCandidate, SourceCandidateOrigin, SourceFileMatch, SourceFileShortfall,
        SourceIdentification, SourceIdentificationStatus, SourceLookupRecord, SourceLookupState,
        SourceMatchKind,
    };
    use serde_json::{json, Map};
    use std::time::Duration;

    let root = tempfile::TempDir::new()?;
    let diffusers = root.path().join("diffusers-bundle");
    std::fs::create_dir_all(diffusers.join("unet"))?;
    std::fs::write(
        diffusers.join("model_index.json"),
        br#"{"_class_name":"StableDiffusionPipeline","unet":["diffusers","UNet2DConditionModel"],"vae":["diffusers","AutoencoderKL"]}"#,
    )?;
    std::fs::write(diffusers.join("unet/config.json"), b"{}")?;
    let mut shard_files = Vec::new();
    for index in 1..=2 {
        let shard = root
            .path()
            .join(format!("model-0000{index}-of-00002.safetensors"));
        std::fs::write(&shard, b"shard")?;
        shard_files.push(shard);
    }
    let lone = root.path().join("lone.gguf");
    std::fs::write(&lone, b"GGUF")?;
    shard_files.push(lone);

    let imported = ModelImportResult {
        path: "/models/incoming/model.gguf".into(),
        success: true,
        model_id: Some("llm/example/model".into()),
        model_path: Some("/library/llm/example/model".into()),
        error: None,
        security_tier: Some(SecurityTier::Safe),
    };
    let refused = ModelImportResult {
        path: "/models/incoming/weights.bin".into(),
        success: false,
        model_id: None,
        model_path: None,
        error: Some("Pickle weights need acknowledgement".into()),
        security_tier: Some(SecurityTier::Pickle),
    };

    let mut classifications: Vec<ImportPathClassification> = [
        diffusers.clone(),
        root.path().to_path_buf(),
        root.path().join("missing"),
    ]
    .iter()
    .map(pumas_library::model_library::classify_import_path)
    .collect();
    let manifest = vec![BundleComponentManifestEntry {
        name: "unet".into(),
        relative_path: "unet".into(),
        source_library: Some("diffusers".into()),
        class_name: Some("UNet2DConditionModel".into()),
        state: BundleComponentState::Present,
    }];
    classifications.push(ImportPathClassification {
        path: "/models/incoming".into(),
        kind: ImportPathClassificationKind::MultiModelContainer,
        suggested_family: Some("stable-diffusion".into()),
        suggested_official_name: Some("Incoming".into()),
        model_type: Some("diffusion".into()),
        bundle_format: Some(BundleFormat::DiffusersDirectory),
        pipeline_class: Some("StableDiffusionPipeline".into()),
        component_manifest: Some(manifest.clone()),
        reasons: vec!["several model roots".into()],
        candidates: vec![ImportPathCandidate {
            path: "/models/incoming/sd".into(),
            kind: ImportPathCandidateKind::ExternalDiffusersBundle,
            display_name: "sd".into(),
            model_type: Some("diffusion".into()),
            bundle_format: Some(BundleFormat::DiffusersDirectory),
            pipeline_class: Some("StableDiffusionPipeline".into()),
            component_manifest: Some(manifest),
            reasons: vec!["model_index.json".into()],
        }],
    });

    let matched = SourceFileMatch {
        local_path: "/models/incoming/model.gguf".into(),
        repo_path: "model.gguf".into(),
        size: 4096,
        sha256: "a".repeat(64),
        git_oid: Some("b".repeat(40)),
    };
    let candidate = SourceCandidate {
        repo_id: "example/model".into(),
        revision: Some("c".repeat(40)),
        origins: vec![
            SourceCandidateOrigin::Claimed,
            SourceCandidateOrigin::EmbeddedRepoUrl,
        ],
        match_kind: SourceMatchKind::AllFilesMatch,
        matched_files: vec![matched],
        truncated_files: vec![SourceFileShortfall {
            local_path: "/models/incoming/part.gguf".into(),
            repo_path: "part.gguf".into(),
            local_size: 10,
            published_size: 20,
        }],
        unmatched_files: vec!["/models/incoming/extra.gguf".into()],
        requires_confirmation: false,
        reasons: vec!["every weight file matched".into()],
    };
    let identification = SourceIdentification {
        status: SourceIdentificationStatus::Confirmed,
        source: Some(candidate.clone()),
        candidates: vec![candidate],
        local_files: vec![LocalSourceFile {
            path: "/models/incoming/model.gguf".into(),
            original_name: "model.gguf".into(),
            size: 4096,
            sha256: Some("a".repeat(64)),
            weight: true,
        }],
        embedded_metadata: BTreeMap::from([("general.name".into(), "Example".into())]),
        reasons: vec!["confirmed".into()],
        incomplete: false,
    };
    let plan = ModelImportPlan {
        path: "/models/incoming/model.gguf".into(),
        identification: identification.clone(),
        package: Some(ImportPackagePlan {
            repo_id: "example/model".into(),
            revision: "c".repeat(40),
            requested_files: vec![
                "model.gguf".into(),
                "model-2.gguf".into(),
                "config.json".into(),
            ],
            model_id: "llm/example/model".into(),
            selected_artifact_id: "example/model::Q4".into(),
            model_type: "llm".into(),
            pipeline_tag: Some("text-generation".into()),
            destination: "/library/llm/example/model".into(),
            files: vec![
                PlannedPackageFile {
                    repo_path: "model.gguf".into(),
                    size: Some(4096),
                    sha256: Some("a".repeat(64)),
                    state: PlannedPackageFileState::Local,
                    local_path: Some("/models/incoming/model.gguf".into()),
                    verification: Some(PlannedFileVerification::LfsSha256),
                    reused_bytes: Some(4096),
                    fetch_bytes: Some(0),
                },
                // A truncated local copy: its bytes are reused and the rest
                // is fetched.
                PlannedPackageFile {
                    repo_path: "model-2.gguf".into(),
                    size: Some(8192),
                    sha256: Some("b".repeat(64)),
                    state: PlannedPackageFileState::Truncated,
                    local_path: Some("/models/incoming/model-2.gguf".into()),
                    verification: None,
                    reused_bytes: Some(3072),
                    fetch_bytes: Some(5120),
                },
                PlannedPackageFile {
                    repo_path: "config.json".into(),
                    size: None,
                    sha256: None,
                    state: PlannedPackageFileState::Missing,
                    local_path: None,
                    verification: None,
                    reused_bytes: Some(0),
                    fetch_bytes: None,
                },
            ],
            missing_files: vec!["model-2.gguf".into(), "config.json".into()],
            missing_bytes: Some(5632),
            existing_model_id: Some("llm/example/model".into()),
        }),
        ingest: ImportIngestMode::Download,
        requires_fetch_consent: true,
        reasons: vec!["companions are fetched".into()],
    };
    let copy_plan = ModelImportPlan {
        path: "/models/incoming/unknown.gguf".into(),
        identification: SourceIdentification {
            status: SourceIdentificationStatus::Unavailable,
            source: None,
            candidates: Vec::new(),
            local_files: Vec::new(),
            embedded_metadata: BTreeMap::new(),
            reasons: Vec::new(),
            incomplete: true,
        },
        package: None,
        ingest: ImportIngestMode::Copy,
        requires_fetch_consent: false,
        reasons: vec!["offline".into()],
    };
    let lookup = SourceLookupRecord {
        state: SourceLookupState::NeedsConfirmation,
        at: "2026-12-01T00:00:00Z".into(),
        reason: "two repositories publish these bytes".into(),
        candidates: vec!["example/model".into(), "mirror/model".into()],
        automatic: true,
    };
    let report = ReidentificationReport {
        dry_run: true,
        items: vec![ReidentificationItem {
            model_id: "llm/example/model".into(),
            identification,
            lookup: Some(lookup.clone()),
            changes: BTreeMap::from([("repo_id".into(), [None, Some("example/model".into())])]),
            applied: false,
            reasons: vec!["dry run".into()],
        }],
    };
    let status = BackgroundLookupStatus {
        enabled: true,
        concurrency: 2,
        counts: BackgroundLookupCounts {
            queued: 1,
            running: 1,
            applied: 1,
            lookup_not_found: 1,
            needs_confirmation: 1,
            deferred: 1,
            failed: 1,
        },
        models: vec![BackgroundLookupModel {
            model_id: "llm/example/model".into(),
            state: BackgroundLookupState::Deferred,
            reason: Some("offline".into()),
            retry_at: Some("2026-12-01T01:00:00Z".into()),
            updated_at: "2026-12-01T00:00:00Z".into(),
        }],
        last_pass_at: Some("2026-12-01T00:00:00Z".into()),
    };
    let hf_metadata = HfMetadataResult {
        repo_id: "example/model".into(),
        official_name: Some("Example".into()),
        family: Some("llama".into()),
        model_type: Some("llm".into()),
        subtype: Some("chat".into()),
        variant: Some("7B".into()),
        precision: Some("q4".into()),
        tags: vec!["gguf".into()],
        base_model: Some("base/model".into()),
        download_url: Some("https://huggingface.co/example/model".into()),
        release_date: Some("2026-01-01".into()),
        model_card_json: Some("{\"license\":\"mit\"}".into()),
        license_status: Some("mit".into()),
        description: Some("An example".into()),
        match_confidence: 0.5,
        match_method: "filename_fuzzy".into(),
        requires_confirmation: true,
        hash_mismatch: false,
        matched_filename: Some("model.gguf".into()),
        pending_full_verification: true,
        fast_hash: Some("d".repeat(64)),
        expected_sha256: Some("a".repeat(64)),
    };
    let sets = pumas_library::sharding::detect_sharded_sets(&shard_files)
        .into_iter()
        .map(|(name, files)| {
            let files = files
                .iter()
                .map(|file| file.to_string_lossy().into_owned())
                .collect();
            (name, files)
        })
        .collect();
    let timeout = |seconds| pumas_library::PumasError::Timeout(Duration::from_secs(seconds));

    let mut fixtures = Map::new();
    let mut put = |key: &str, value: Value| {
        fixtures.insert(key.into(), value);
    };
    put(
        "model_import_request_probes",
        Value::Array(request_probes()),
    );
    put(
        "import_batch",
        serde_json::to_value(ImportBatchOutcome::new(vec![imported.clone(), refused]))?,
    );
    put(
        "import_batch_empty",
        serde_json::to_value(ImportBatchOutcome::new(Vec::new()))?,
    );
    put("import_external_diffusers", serde_json::to_value(imported)?);
    put(
        "import_path_classifications",
        serde_json::to_value(ImportPathClassificationsOutcome(classifications))?,
    );
    put(
        "model_import_plans",
        serde_json::to_value(ModelImportPlansOutcome::new(vec![plan, copy_plan]))?,
    );
    put(
        "source_import_started",
        serde_json::to_value(SourceImportStartedOutcome::new(SourceImportStarted {
            path: "/models/incoming/model.gguf".into(),
            download_id: "download-1".into(),
            model_id: "llm/example/model".into(),
            repo_id: "example/model".into(),
            revision: "c".repeat(40),
            ingested_files: vec!["model.gguf".into()],
            fetched_files: vec!["config.json".into()],
        }))?,
    );
    put(
        "reidentification",
        serde_json::to_value(ReidentificationOutcome::new(report))?,
    );
    put(
        "source_lookup_status",
        serde_json::to_value(SourceLookupStatusOutcome::new(
            status,
            vec![RecordedSourceLookup {
                model_id: "llm/example/model".into(),
                lookup,
            }],
        ))?,
    );
    put(
        "source_lookup_status_idle",
        serde_json::to_value(SourceLookupStatusOutcome::new(
            BackgroundLookupStatus::default(),
            Vec::new(),
        ))?,
    );
    put(
        "hf_metadata_lookup_found",
        serde_json::to_value(HfMetadataLookupOutcome::new(Ok(Some(hf_metadata))))?,
    );
    put(
        "hf_metadata_lookup_not_found",
        serde_json::to_value(HfMetadataLookupOutcome::new(Ok(None)))?,
    );
    put(
        "hf_metadata_lookup_failed",
        serde_json::to_value(HfMetadataLookupOutcome::new(Err(timeout(30))))?,
    );
    put(
        "sharded_sets",
        serde_json::to_value(ShardedSetsOutcome::new(sets))?,
    );
    put(
        "file_type_valid",
        serde_json::to_value(FileTypeValidationResponse {
            success: true,
            error: None,
            valid: true,
            detected_type: "gguf".into(),
        })?,
    );
    put(
        "file_type_error",
        serde_json::to_value(FileTypeValidationResponse {
            success: false,
            error: Some("File not found".into()),
            valid: false,
            detected_type: "error".into(),
        })?,
    );
    put(
        "embedded_metadata_gguf",
        serde_json::to_value(EmbeddedMetadataOutcome::read(
            EmbeddedMetadataFileType::Gguf,
            json!({"general.name": "Example", "general.architecture": "llama"}),
        ))?,
    );
    put(
        "embedded_metadata_safetensors",
        serde_json::to_value(EmbeddedMetadataOutcome::read(
            EmbeddedMetadataFileType::Safetensors,
            json!({"weight": {"dtype": "F16", "shape": [2, 2], "data_offsets": [0, 8]},
                   "ratio": 0.5, "flag": null, "ok": true}),
        ))?,
    );
    put(
        "embedded_metadata_failed",
        serde_json::to_value(EmbeddedMetadataOutcome::failed(
            EmbeddedMetadataFileType::Gguf,
            super::PublicError::from(&timeout(1)).message.into_owned(),
        ))?,
    );
    put(
        "embedded_metadata_unsupported",
        serde_json::to_value(EmbeddedMetadataOutcome::failed(
            EmbeddedMetadataFileType::Unsupported,
            "Unsupported file type: bin".into(),
        ))?,
    );
    put(
        "hf_auth_authenticated",
        serde_json::to_value(super::HfAuthOutcome::from(
            pumas_library::model_library::HfAuthStatus {
                authenticated: true,
                username: Some("example-user".into()),
                token_source: Some("pumas_keychain".into()),
                token_store: Some(pumas_library::secret_store::SecretStoreStatus::Available),
                legacy_token_file: None,
                pumas_token_saved: true,
            },
        ))?,
    );
    put(
        "hf_auth_anonymous",
        serde_json::to_value(super::HfAuthOutcome::from(
            pumas_library::model_library::HfAuthStatus {
                authenticated: false,
                username: None,
                token_source: None,
                token_store: Some(
                    pumas_library::secret_store::SecretStoreStatus::Unavailable {
                        reason: "no OS keychain is available on this host".into(),
                    },
                ),
                legacy_token_file: Some(pumas_library::model_library::HfLegacyTokenFile {
                    path: "/home/example/.config/pumas/hf_token".into(),
                    reason: "this plain-text token could not be moved into the OS keychain".into(),
                }),
                pumas_token_saved: false,
            },
        ))?,
    );
    put(
        "github_token_status",
        serde_json::to_value(super::GitHubTokenOutcome::from(
            pumas_library::GitHubTokenStatus {
                token_source: Some("pumas_keychain".into()),
                saved_token: true,
                token_store: pumas_library::secret_store::SecretStoreStatus::Available,
            },
        ))?,
    );
    put(
        "github_token_anonymous",
        serde_json::to_value(super::GitHubTokenOutcome::from(
            pumas_library::GitHubTokenStatus {
                token_source: None,
                saved_token: false,
                token_store: pumas_library::secret_store::SecretStoreStatus::Unavailable {
                    reason: "no OS keychain is available on this host".into(),
                },
            },
        ))?,
    );
    put(
        "hf_token_mutation",
        serde_json::to_value(super::SuccessOutcome::new())?,
    );
    Ok(Value::Object(fixtures))
}

/// Desktop request spellings, valid and malformed, and whether the Rust
/// request type the handler parses accepts each one.
#[cfg(feature = "export-contract")]
fn request_probes() -> Vec<Value> {
    use serde::de::DeserializeOwned;
    use serde_json::json;

    fn legacy<T: DeserializeOwned>(method: &str, params: Value) -> Value {
        let accepted = serde_json::from_value::<T>(params.clone()).is_ok();
        json!({"method": method, "params": params, "accepted": accepted})
    }
    fn command(method: &str, params: Value) -> Value {
        let accepted = super::parse_command(method, Some(&params)).is_ok();
        json!({"method": method, "params": params, "accepted": accepted})
    }
    vec![
        legacy::<ExternalDiffusersImportParams>(
            "import_external_diffusers_directory",
            json!({"source_path": "/models/sd", "family": "sd", "official_name": "SD",
                   "repo_id": null, "tags": ["a"]}),
        ),
        legacy::<ExternalDiffusersImportParams>(
            "import_external_diffusers_directory",
            json!({"source_path": "/models/sd", "family": "sd"}),
        ),
        legacy::<ClassifyModelImportPathsParams>(
            "classify_model_import_paths",
            json!({"paths": ["/models/a.gguf"]}),
        ),
        legacy::<ClassifyModelImportPathsParams>(
            "classify_model_import_paths",
            json!({"paths": "/models/a.gguf"}),
        ),
        legacy::<PlanModelImportParams>(
            "plan_model_import",
            json!({"items": [{"path": "/models/a.gguf", "repo_id": null,
                              "paths": ["/models/a.gguf"]}]}),
        ),
        legacy::<PlanModelImportParams>(
            "plan_model_import",
            json!({"items": [{"repo_id": "example/model"}]}),
        ),
        legacy::<StartSourceImportParams>(
            "start_source_import",
            json!({"path": "/models/a", "repo_id": "example/model", "revision": null,
                   "fetch_missing": true, "paths": ["/models/a/x.gguf"]}),
        ),
        legacy::<StartSourceImportParams>("start_source_import", json!({"path": "/models/a"})),
        legacy::<ReidentifyImportedModelsParams>(
            "reidentify_imported_models",
            json!({"model_ids": null, "dry_run": true,
                   "claims": {"llm/example/model": "example/model"}}),
        ),
        legacy::<ReidentifyImportedModelsParams>(
            "reidentify_imported_models",
            json!({"dry_run": "yes"}),
        ),
        legacy::<ModelFileParams>(
            "lookup_hf_metadata_for_file",
            json!({"file_path": "/models/a.gguf"}),
        ),
        legacy::<ModelFileParams>("validate_file_type", json!({})),
        legacy::<BundleDirectoryParams>(
            "lookup_hf_metadata_for_bundle_directory",
            json!({"directory_path": "/models/sd"}),
        ),
        legacy::<DetectShardedSetsParams>(
            "detect_sharded_sets",
            json!({"files": ["/models/a-00001-of-00002.gguf"]}),
        ),
        legacy::<DetectShardedSetsParams>("detect_sharded_sets", json!({"files": [1]})),
        legacy::<SearchHfModelsParams>(
            "search_hf_models",
            json!({"query": "llama", "kind": null, "limit": 5, "hydrate_limit": 0}),
        ),
        legacy::<SearchHfModelsParams>("search_hf_models", json!({"query": "llama", "limit": -1})),
        legacy::<SearchHfModelsParams>(
            "search_hf_models",
            json!({"query": "llama", "limit": 5, "refresh": true}),
        ),
        legacy::<SearchHfModelsParams>(
            "search_hf_models",
            json!({"query": "llama", "local": "include", "session": "find-models"}),
        ),
        legacy::<SearchHfModelsParams>(
            "search_hf_models",
            json!({"query": "llama", "local": "sometimes"}),
        ),
        legacy::<SetHfCacheSettingsParams>(
            "set_hf_cache_settings",
            json!({"max_bytes": 2_000_000_000_u64}),
        ),
        legacy::<SetHfCacheSettingsParams>("set_hf_cache_settings", json!({"max_bytes": -1})),
        legacy::<SetHfCacheSettingsParams>("set_hf_cache_settings", json!({})),
        legacy::<SetCardMediaSettingsParams>(
            "set_card_media_settings",
            json!({"max_bytes": 200_000_000, "max_files": 200}),
        ),
        legacy::<SetCardMediaSettingsParams>("set_card_media_settings", json!({"max_bytes": 1})),
        command(
            "start_model_download_from_hf",
            json!({"repo_id": "example/model", "family": "llama", "official_name": "Example",
                   "model_type": null, "pipeline_tag": "text-generation", "release_date": null,
                   "download_url": null, "quant": "Q4_K_M", "filenames": ["model.gguf"]}),
        ),
        command(
            "start_model_download_from_hf",
            json!({"repo_id": "example/model", "family": "llama"}),
        ),
        command(
            "start_model_conversion",
            json!({"model_id": "llm/example/model", "direction": "gguf_to_safetensors",
                   "target_quant": null, "output_name": null,
                   "imatrix_calibration_file": null, "force_imatrix": null}),
        ),
        command(
            "start_model_conversion",
            json!({"model_id": "llm/example/model"}),
        ),
        command(
            "cancel_model_conversion",
            json!({"conversion_id": "conversion-1"}),
        ),
        command("cancel_model_conversion", json!({"conversion_id": 7})),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // The typed outcomes keep the wire the handlers built with `json!`.
    #[test]
    fn typed_outcomes_keep_the_existing_wire_shapes() {
        let not_found = serde_json::to_value(HfMetadataLookupOutcome::new(Ok(None))).unwrap();
        assert_eq!(
            not_found,
            json!({"success": true, "found": false, "metadata": null})
        );
        let failed = serde_json::to_value(HfMetadataLookupOutcome::new(Err(
            pumas_library::PumasError::NotFound {
                resource: "repo".into(),
            },
        )))
        .unwrap();
        assert_eq!(failed["success"], false);
        assert_eq!(failed["found"], false);
        assert!(failed["error"].is_string());
        assert!(failed.get("metadata").is_none());

        let unsupported = serde_json::to_value(EmbeddedMetadataOutcome::failed(
            EmbeddedMetadataFileType::Unsupported,
            "Unsupported file type: bin".into(),
        ))
        .unwrap();
        assert_eq!(
            unsupported,
            json!({"success": false, "file_type": "unsupported",
                   "error": "Unsupported file type: bin", "metadata": null})
        );
        let read = serde_json::to_value(EmbeddedMetadataOutcome::read(
            EmbeddedMetadataFileType::Safetensors,
            json!({"a": 1}),
        ))
        .unwrap();
        assert_eq!(
            read,
            json!({"success": true, "file_type": "safetensors", "metadata": {"a": 1}})
        );

        let batch = serde_json::to_value(ImportBatchOutcome::new(Vec::new())).unwrap();
        assert_eq!(
            batch,
            json!({"success": true, "imported": 0, "failed": 0, "results": []})
        );
        let sets = serde_json::to_value(ShardedSetsOutcome::new(BTreeMap::new())).unwrap();
        assert_eq!(sets, json!({"success": true, "sets": {}}));
    }

    #[test]
    fn requests_keep_their_aliases_and_dry_run_default() {
        let params: ReidentifyImportedModelsParams =
            serde_json::from_value(json!({"modelIds": ["a"], "dryRun": null})).unwrap();
        assert_eq!(params.model_ids, Some(vec!["a".to_string()]));
        assert_eq!(params.dry_run, None);
        let params: ModelFileParams =
            serde_json::from_value(json!({"filePath": "/m/a.gguf", "filename": "a.gguf"})).unwrap();
        assert_eq!(params.file_path, "/m/a.gguf");
        assert!(
            serde_json::from_value::<SearchHfModelsParams>(json!({"query": "q", "limit": -1}))
                .is_err()
        );
    }
}
