//! Finalize a non-Hugging-Face download whose verified files are in a
//! library-private stage. Classification and the record come from the files,
//! the package's own declarations and the requester's optional hint, exactly
//! as a Hugging Face download takes them; there is no source-specific
//! qualifier.
use super::*;
#[cfg(feature = "s3")]
use crate::model_library::DownloadRecoveryDestination;
use crate::models::HuggingFaceEvidence;
#[cfg(feature = "s3")]
use std::collections::BTreeMap;

/// The requester's optional model-type and task hint. It is taken the way a
/// Hugging Face download takes `model_type` and `pipeline_tag`: a task the
/// package declares itself outranks the requested one, the requested values
/// are kept as evidence, and file facts (a GGUF decision or ranking head, for
/// example) still outrank both.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DownloadHints {
    pub model_type: Option<String>,
    pub pipeline_tag: Option<String>,
}

impl DownloadHints {
    /// Blank and `unknown` hints carry nothing, as for Hugging Face downloads.
    pub(crate) fn new(model_type: Option<String>, pipeline_tag: Option<String>) -> Self {
        let normalize = |value: Option<String>| {
            value
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("unknown"))
        };
        Self {
            model_type: normalize(model_type),
            pipeline_tag: normalize(pipeline_tag),
        }
    }
}

/// Catalog facts and provenance for one staged download.
#[cfg(feature = "s3")]
pub(crate) struct StagedDownloadSpec {
    pub official_name: String,
    pub family: String,
    /// Where the bytes came from (for example `s3://bucket/prefix`). Recorded
    /// as the model's download URL; there is no remote model card.
    pub source_uri: String,
    /// SHA-256 computed at custody for every staged file, by logical path.
    pub file_sha256: BTreeMap<String, String>,
    pub hints: DownloadHints,
}

/// How a staged package is classified before it is placed in the library.
/// The placement and the record are one category: the finalization writes the
/// record with this category as its hint, from the same files.
pub(super) struct StagedClassification {
    /// Placement model type: the resolved category.
    pub model_type: String,
    pub resolution: ModelTypeResolution,
    pub diffusers: bool,
    pub declarations: PackageDeclarations,
}

/// Classify the files in `stage_dir` the way a download is classified. Uses
/// `name_hint` (the directory name the model will have) in place of the stage's
/// own name. `primary` is the package's primary weight file: when nothing else
/// classifies the package, its format signature does, exactly as it does for
/// the record a finalization writes. Blocking.
pub(super) fn classify_staged_package(
    index: &crate::index::ModelIndex,
    stage_dir: &Path,
    name_hint: &str,
    hints: &DownloadHints,
    primary: Option<&Path>,
    source: Option<&SourceDeclarations>,
) -> Result<StagedClassification> {
    let mut declarations = package_declarations(stage_dir)
        .with_source(source)
        .with_hints(hints);
    let bundle = validate_diffusers_directory_for_import(stage_dir);
    let diffusers = bundle.validation_state == crate::models::AssetValidationState::Valid;
    if let Some(class) = bundle.classification.as_ref().filter(|_| diffusers) {
        if declarations.pipeline_tag.is_none() {
            // The package's own pipeline declares its task.
            declarations.pipeline_tag = Some(class.task.to_string());
        }
    }
    let resolution = crate::model_library::resolve_model_type_with_rules_named(
        index,
        stage_dir,
        Some(name_hint),
        declarations.pipeline_tag.as_deref(),
        hints.model_type.as_deref(),
        declarations.evidence.as_ref(),
    )?;
    let file_type = primary.and_then(|path| identify_model_type(path).ok());
    let resolution = crate::model_library::library::apply_file_signature_fallback(
        resolution,
        file_type.as_ref(),
    );
    let model_type = resolution.model_type.as_str().to_string();
    Ok(StagedClassification {
        model_type,
        resolution,
        diffusers,
        declarations,
    })
}

impl ModelImporter {
    /// Classify the source of a copied import before it is copied, the way
    /// a download of the same package is classified: a directory through the
    /// staged-package rules (its files, declarations, the source repository's
    /// declarations and the requester's hint); a lone file from its format
    /// header (a GGUF decision head is a file fact), the source repository's
    /// declarations and the hint, and finally its format signature.
    pub(super) fn classify_copy_source(
        &self,
        source_path: &Path,
        spec: &ModelImportSpec,
        source: Option<&SourceDeclarations>,
        type_info: &ModelTypeInfo,
    ) -> Result<(ModelTypeResolution, PackageDeclarations)> {
        let index = self.library.index();
        let name = normalize_name(&spec.official_name);
        let hints = DownloadHints::new(spec.model_type.clone(), None);
        if source_path.is_dir() {
            let primary = self.choose_primary_file(source_path)?;
            let classified = classify_staged_package(
                index,
                source_path,
                &name,
                &hints,
                primary.as_deref(),
                source,
            )?;
            return Ok((classified.resolution, classified.declarations));
        }
        let declarations = PackageDeclarations::default()
            .with_source(source)
            .with_hints(&hints);
        let resolution = if type_info.model_type == ModelType::Decision {
            ModelTypeResolution {
                model_type: ModelType::Decision,
                source: "model-type-gguf-decision-head".to_string(),
                confidence: 0.95,
                review_reasons: Vec::new(),
            }
        } else {
            let resolved = crate::model_library::resolve_model_type_from_huggingface_evidence(
                index,
                Some(&name),
                declarations.pipeline_tag.as_deref(),
                hints.model_type.as_deref(),
                declarations.evidence.as_ref(),
            )?;
            crate::model_library::library::apply_file_signature_fallback(resolved, Some(type_info))
        };
        Ok((resolution, declarations))
    }
}

#[cfg(feature = "s3")]
impl ModelImporter {
    /// Open, or create, the library-private stage named for one acquisition
    /// operation. A later attempt of the same operation finds the same stage,
    /// so an interrupted transfer resumes in it.
    pub(crate) async fn open_acquisition_stage(
        &self,
        name: String,
        create: bool,
    ) -> Result<Option<DownloadRecoveryDestination>> {
        let root = self.library.mutation_authority()?.root().clone();
        self.library
            .run_import_blocking("open acquisition stage", move || {
                root.open_named_import_stage(&name, create)
            })
            .await?
    }

    /// Remove an abandoned acquisition stage and everything in it.
    pub(crate) async fn remove_acquisition_stage(
        &self,
        stage: DownloadRecoveryDestination,
    ) -> Result<()> {
        self.library
            .run_import_blocking("remove acquisition stage", move || {
                stage.remove_model_directory_all()
            })
            .await?
    }

    /// Publish verified staged files as a library model and finalize them as a
    /// download. Placement uses the model type the staged files declare; the
    /// record is produced by the in-place download finalization. A refusal
    /// before publication leaves the stage for the caller; after the rename,
    /// the directory is the model and only its metadata can still be missing.
    pub(crate) async fn finalize_staged_download(
        &self,
        stage: DownloadRecoveryDestination,
        spec: StagedDownloadSpec,
    ) -> Result<ModelImportResult> {
        let stage_dir = stage.display_path().to_path_buf();
        let index = self.library.index().clone();
        let importer = self.clone();
        let name_hint = normalize_name(&spec.official_name);
        let hints = spec.hints.clone();
        let (model_type, primary, declarations) = self
            .library
            .run_import_blocking("classify staged download", move || {
                let primary_path = importer.choose_primary_file(&stage_dir)?;
                let classified = classify_staged_package(
                    &index,
                    &stage_dir,
                    &name_hint,
                    &hints,
                    primary_path.as_deref(),
                    None,
                )?;
                let primary = primary_path.and_then(|path| {
                    path.strip_prefix(&stage_dir)
                        .ok()
                        .and_then(|relative| relative.to_str())
                        .map(|relative| relative.replace(std::path::MAIN_SEPARATOR, "/"))
                });
                Ok::<_, PumasError>((classified.model_type, primary, classified.declarations))
            })
            .await??;

        let target_path = self.library.build_model_path(
            &model_type,
            &spec.family,
            &normalize_name(&spec.official_name),
        );
        let authority = self.library.mutation_authority()?;
        let library = self.library.clone();
        let publish_path = target_path.clone();
        self.library
            .run_import_blocking("publish staged download", move || -> Result<()> {
                let grant = Arc::new(authority.root().try_acquire_execution_grant()?);
                let target = authority.root().resolve(&publish_path)?;
                let model_id = target.library_model_id();
                if library.index().get(&model_id)?.is_some() {
                    return Err(PumasError::Validation {
                        field: "import.destination".into(),
                        message: format!("Model {model_id} already exists in the library"),
                    });
                }
                let _guard = authority
                    .protect_metadata_under_grant(&[(model_id, publish_path.clone())], grant)?;
                target.assert_no_intent_deletion_claim()?;
                if target.model_directory_exists()? {
                    return Err(PumasError::Validation {
                        field: "import.destination".into(),
                        message: "A model directory already exists at this location".into(),
                    });
                }
                // The finalization below indexes the model itself; the move
                // must not reach the watcher as an external change.
                library.notify_owned_move_destination(&publish_path);
                match stage.publish_model_directory_noreplace(&target)? {
                    crate::metadata::AtomicPublication::Durable => Ok(()),
                    crate::metadata::AtomicPublication::PublishedDurabilityUnknown { error }
                    | crate::metadata::AtomicPublication::VisibilityUnknown { error, .. } => {
                        Err(error)
                    }
                }
            })
            .await??;

        let mut expected_files: Vec<String> = spec.file_sha256.keys().cloned().collect();
        expected_files.sort();
        let finalize = InPlaceImportSpec {
            model_dir: target_path,
            official_name: spec.official_name,
            family: spec.family,
            model_type: Some(model_type),
            repo_id: None,
            download_request: None,
            known_sha256: primary.and_then(|path| spec.file_sha256.get(&path).cloned()),
            compute_hashes: false,
            expected_files: Some(expected_files),
            pipeline_tag: declarations.pipeline_tag,
            huggingface_evidence: declarations.evidence,
            release_date: None,
            download_url: Some(spec.source_uri),
            model_card_json: declarations.model_card_json,
            license_status: declarations.license,
            source_unavailable: None,
        };
        self.import_in_place_with_mode(
            &finalize,
            InPlaceImportMode::FinalizeDownload,
            &DownloadRevision::legacy_main(),
            crate::model_library::CustodyRefusal::default(),
        )
        .await
    }
}

/// What a package declares about itself in its own files: `config.json`
/// (architectures, model type) and the model card front matter in
/// `README.md` (pipeline tag, tags, license). These are the same facts a Hugging
/// Face download reads from the Hub, which derives them from those files. A
/// package without a card has no card; that is recorded as absent.
#[derive(Default)]
pub(super) struct PackageDeclarations {
    pub evidence: Option<HuggingFaceEvidence>,
    pub pipeline_tag: Option<String>,
    pub model_card_json: Option<String>,
    pub license: Option<String>,
}

impl PackageDeclarations {
    /// Add the requester's hint the way a Hugging Face download records it:
    /// the declared task wins, the requested one fills its absence, and both
    /// requested values are kept as evidence.
    /// The source repository's declarations, when it was looked up, take
    /// the place of the package's own copies, as for a download.
    fn with_source(mut self, source: Option<&SourceDeclarations>) -> Self {
        let Some(source) = source else {
            return self;
        };
        if source.pipeline_tag.is_some() {
            self.pipeline_tag = source.pipeline_tag.clone();
        }
        if source.evidence.is_some() {
            self.evidence = source.evidence.clone();
        }
        if source.model_card_json.is_some() {
            self.model_card_json = source.model_card_json.clone();
        }
        if source.license.is_some() {
            self.license = source.license.clone();
        }
        self
    }

    fn with_hints(mut self, hints: &DownloadHints) -> Self {
        if hints == &DownloadHints::default() {
            return self;
        }
        if self.pipeline_tag.is_none() {
            self.pipeline_tag = hints.pipeline_tag.clone();
        }
        let evidence = self.evidence.get_or_insert_with(|| HuggingFaceEvidence {
            captured_at: Some(chrono::Utc::now().to_rfc3339()),
            ..Default::default()
        });
        evidence.requested_model_type = hints.model_type.clone();
        evidence.requested_pipeline_tag = hints.pipeline_tag.clone();
        self
    }
}

const DECLARATION_LIMIT: u64 = 1024 * 1024;

fn read_declaration(dir: &Path, name: &str) -> Option<String> {
    use std::io::Read;
    let path = dir.join(name);
    // Only a regular file is read: never through a link, never a FIFO or
    // a device, which could block the reader.
    if !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(DECLARATION_LIMIT)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn yaml_to_json(value: &yaml_rust2::Yaml) -> serde_json::Value {
    use yaml_rust2::Yaml;
    match value {
        Yaml::String(text) | Yaml::Real(text) => serde_json::Value::String(text.clone()),
        Yaml::Integer(number) => serde_json::Value::from(*number),
        Yaml::Boolean(flag) => serde_json::Value::Bool(*flag),
        Yaml::Array(items) => serde_json::Value::Array(items.iter().map(yaml_to_json).collect()),
        Yaml::Hash(map) => serde_json::Value::Object(
            map.iter()
                .filter_map(|(key, value)| {
                    key.as_str()
                        .map(|key| (key.to_owned(), yaml_to_json(value)))
                })
                .collect(),
        ),
        _ => serde_json::Value::Null,
    }
}

/// The YAML front matter of a model card, as a JSON object.
fn card_front_matter(readme: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let body = readme
        .trim_start()
        .strip_prefix("---")?
        .trim_start_matches([' ', '\t']);
    let body = body
        .strip_prefix("\r\n")
        .or_else(|| body.strip_prefix('\n'))?;
    let end = body.find("\n---")?;
    let documents = yaml_rust2::YamlLoader::load_from_str(&body[..end]).ok()?;
    match yaml_to_json(documents.first()?) {
        serde_json::Value::Object(map) => Some(map),
        _ => None,
    }
}

fn package_declarations(dir: &Path) -> PackageDeclarations {
    let config = read_declaration(dir, "config.json").and_then(|text| {
        serde_json::from_str::<crate::model_library::hf::HfModelConfig>(&text).ok()
    });
    let card = read_declaration(dir, "README.md").and_then(|text| card_front_matter(&text));
    let text = |key: &str| {
        card.as_ref()
            .and_then(|card| card.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let card_pipeline_tag = text("pipeline_tag");
    let license = text("license");
    let tags = card
        .as_ref()
        .and_then(|card| card.get("tags"))
        .and_then(serde_json::Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|tags| !tags.is_empty());
    let pipeline_tag = card_pipeline_tag
        .clone()
        .or_else(|| crate::model_library::hf::infer_pipeline_tag_from_config(config.as_ref()));
    let architectures = config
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
    let config_model_type = config
        .as_ref()
        .and_then(|config| config.model_type.as_ref())
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());
    let evidence = (pipeline_tag.is_some()
        || tags.is_some()
        || architectures.is_some()
        || config_model_type.is_some())
    .then(|| HuggingFaceEvidence {
        repo_id: None,
        captured_at: Some(chrono::Utc::now().to_rfc3339()),
        remote_kind: pipeline_tag.clone(),
        pipeline_tag: pipeline_tag.clone(),
        tags,
        architectures,
        config_model_type,
        sibling_filenames: None,
        selected_filenames: None,
        requested_model_type: None,
        requested_pipeline_tag: None,
        requested_quant: None,
    });
    PackageDeclarations {
        evidence,
        pipeline_tag,
        model_card_json: card.map(|card| serde_json::Value::Object(card).to_string()),
        license,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_come_from_config_and_card_front_matter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{"architectures":["VitsModel"],"model_type":"vits"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "\n---\nlicense: cc-by-nc-4.0\ntags:\n- mms\n- vits\npipeline_tag: text-to-speech\n---\n# MMS\n",
        )
        .unwrap();
        let declared = package_declarations(dir.path());
        assert_eq!(declared.pipeline_tag.as_deref(), Some("text-to-speech"));
        assert_eq!(declared.license.as_deref(), Some("cc-by-nc-4.0"));
        let evidence = declared.evidence.unwrap();
        assert_eq!(evidence.config_model_type.as_deref(), Some("vits"));
        assert_eq!(evidence.architectures, Some(vec!["VitsModel".to_string()]));
        assert_eq!(
            evidence.tags,
            Some(vec!["mms".to_string(), "vits".to_string()])
        );
        assert!(declared.model_card_json.unwrap().contains("text-to-speech"));
    }

    #[test]
    fn a_package_without_declarations_records_them_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "# no front matter\n").unwrap();
        let declared = package_declarations(dir.path());
        assert!(declared.evidence.is_none());
        assert!(declared.model_card_json.is_none());
        assert!(declared.license.is_none());
    }

    #[test]
    fn hints_fill_an_undeclared_task_and_are_kept_as_requested_evidence() {
        let hints = DownloadHints::new(
            Some(" embedding ".into()),
            Some("feature-extraction".into()),
        );
        assert_eq!(hints.model_type.as_deref(), Some("embedding"));
        let declared = PackageDeclarations::default().with_hints(&hints);
        assert_eq!(declared.pipeline_tag.as_deref(), Some("feature-extraction"));
        let evidence = declared.evidence.unwrap();
        assert_eq!(evidence.requested_model_type.as_deref(), Some("embedding"));
        assert_eq!(
            evidence.requested_pipeline_tag.as_deref(),
            Some("feature-extraction")
        );
        assert!(evidence.pipeline_tag.is_none());
    }

    #[test]
    fn a_declared_task_outranks_the_requested_one_and_blank_hints_carry_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "---\npipeline_tag: sentence-similarity\n---\n",
        )
        .unwrap();
        let hints = DownloadHints::new(None, Some("text-generation".into()));
        let declared = package_declarations(dir.path()).with_hints(&hints);
        assert_eq!(
            declared.pipeline_tag.as_deref(),
            Some("sentence-similarity")
        );
        assert_eq!(
            declared.evidence.unwrap().requested_pipeline_tag.as_deref(),
            Some("text-generation")
        );
        assert_eq!(
            DownloadHints::new(Some("unknown".into()), Some("  ".into())),
            DownloadHints::default()
        );
        assert!(PackageDeclarations::default()
            .with_hints(&DownloadHints::default())
            .evidence
            .is_none());
    }

    /// A staged package nothing but its weights' format classifies (a GGUF
    /// without a decision or ranking head, no card, no hint) is placed under
    /// the category its record states.
    #[cfg(feature = "s3")]
    #[tokio::test]
    async fn a_staged_package_is_placed_where_its_record_says_without_a_hint() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("downloads")).unwrap();
        let library = Arc::new(
            ModelLibrary::new(temp.path().join("library"))
                .await
                .unwrap(),
        );
        library
            .install_mutation_authority(
                crate::api::RuntimeTasks::new(),
                crate::model_library::DownloadDestinationRoot::open(library.library_root())
                    .unwrap(),
                Arc::new(crate::model_library::DownloadPersistence::new(
                    &temp.path().join("downloads"),
                )),
            )
            .unwrap();
        let importer = ModelImporter::new(library.clone());
        let stage = importer
            .open_acquisition_stage("s3-placement-fixture".into(), true)
            .await
            .unwrap()
            .unwrap();
        let weights = crate::model_library::test_gguf_with_string_keys(
            &[
                ("general.architecture", "gemma3"),
                ("general.type", "model"),
            ],
            64,
        );
        std::fs::write(stage.display_path().join("model-Q8_0.gguf"), &weights).unwrap();
        let sha256 = {
            use sha2::Digest;
            hex::encode(sha2::Sha256::digest(&weights))
        };
        let result = importer
            .finalize_staged_download(
                stage,
                StagedDownloadSpec {
                    official_name: "embedding-model".into(),
                    family: "gemma3".into(),
                    source_uri: "s3://bucket/prefix".into(),
                    file_sha256: [("model-Q8_0.gguf".to_string(), sha256)].into(),
                    hints: DownloadHints::default(),
                },
            )
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        let model_id = result.model_id.unwrap();
        let bucket = model_id.split('/').next().unwrap();
        let recorded = library
            .load_metadata(&library.library_root().join(&model_id))
            .unwrap()
            .unwrap()
            .model_type
            .unwrap();
        assert_eq!(
            bucket, recorded,
            "placement and record agree for {model_id}"
        );
        assert_ne!(bucket, "unknown", "the file signature classifies it");
        assert_eq!(
            library.index().get(&model_id).unwrap().unwrap().model_type,
            recorded
        );
    }
}
