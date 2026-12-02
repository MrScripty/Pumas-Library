//! Finalize a non-Hugging-Face download whose verified files were acquired
//! into a library-private stage. The stage is published as the model
//! directory and then finalized by the same in-place download finalization a
//! Hugging Face download uses, so classification and metadata come from the
//! files and the package's own declarations, never from a source-specific
//! qualifier.
use super::*;
use crate::model_library::DownloadRecoveryDestination;
use crate::models::HuggingFaceEvidence;
use std::collections::BTreeMap;

/// Catalog facts and provenance for one staged download.
pub(crate) struct StagedDownloadSpec {
    pub official_name: String,
    pub family: String,
    /// Where the bytes came from (for example `s3://bucket/prefix`). Recorded
    /// as the model's download URL; there is no remote model card.
    pub source_uri: String,
    /// SHA-256 computed at custody for every staged file, by logical path.
    pub file_sha256: BTreeMap<String, String>,
}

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
        let (model_type, primary, declarations) = self
            .library
            .run_import_blocking("classify staged download", move || {
                let declarations = package_declarations(&stage_dir);
                let diffusers = validate_diffusers_directory_for_import(&stage_dir)
                    .validation_state
                    == crate::models::AssetValidationState::Valid;
                let model_type = if diffusers {
                    "diffusion".to_string()
                } else {
                    resolve_model_type_with_rules(
                        &index,
                        &stage_dir,
                        declarations.pipeline_tag.as_deref(),
                        None,
                        declarations.evidence.as_ref(),
                    )?
                    .model_type
                    .as_str()
                    .to_string()
                };
                let primary = importer.choose_primary_file(&stage_dir)?.and_then(|path| {
                    path.strip_prefix(&stage_dir)
                        .ok()
                        .and_then(|relative| relative.to_str())
                        .map(|relative| relative.replace(std::path::MAIN_SEPARATOR, "/"))
                });
                Ok::<_, PumasError>((model_type, primary, declarations))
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
        };
        self.import_in_place_with_mode(
            &finalize,
            InPlaceImportMode::FinalizeDownload,
            &DownloadRevision::legacy_main(),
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
struct PackageDeclarations {
    evidence: Option<HuggingFaceEvidence>,
    pipeline_tag: Option<String>,
    model_card_json: Option<String>,
    license: Option<String>,
}

const DECLARATION_LIMIT: u64 = 1024 * 1024;

fn read_declaration(dir: &Path, name: &str) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(dir.join(name)).ok()?;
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
}
