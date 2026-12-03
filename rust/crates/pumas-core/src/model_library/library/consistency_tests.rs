//! Placement and record agree: the consistency check reports where they do
//! not, and its repair settles them through the reclassification path.
use super::*;
use crate::api::RuntimeTasks;
use tempfile::TempDir;

async fn fixture() -> (TempDir, ModelLibrary) {
    let temp = tempfile::tempdir().unwrap();
    let library = ModelLibrary::new(temp.path().join("library"))
        .await
        .unwrap();
    let downloads = temp.path().join("downloads");
    std::fs::create_dir(&downloads).unwrap();
    library
        .install_mutation_authority(
            RuntimeTasks::new(),
            crate::model_library::DownloadDestinationRoot::open(library.library_root()).unwrap(),
            Arc::new(crate::model_library::DownloadPersistence::new(&downloads)),
        )
        .unwrap();
    (temp, library)
}

type Relocations = Arc<StdMutex<Vec<(String, String)>>>;

fn record_relocations(library: &ModelLibrary) -> Relocations {
    let seen: Relocations = Arc::default();
    let sink = seen.clone();
    library.set_model_relocation_notifier(Some(Arc::new(move |old, new| {
        sink.lock().unwrap().push((old, new));
        Box::pin(async {})
    })));
    seen
}

/// A strict schema-v2 record filed under the model ID's bucket and family.
async fn add_model(
    library: &ModelLibrary,
    model_id: &str,
    files: &[(&str, &str)],
    pipeline_tag: &str,
) -> PathBuf {
    let dir = library.library_root().join(model_id);
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let parts: Vec<&str> = model_id.split('/').collect();
    let signature = crate::model_library::task_signature::normalize_task_signature(pipeline_tag);
    let metadata = ModelMetadata {
        schema_version: Some(2),
        model_id: Some(model_id.to_string()),
        model_type: Some(parts[0].to_string()),
        family: Some(parts[1].to_string()),
        cleaned_name: Some(parts[2].to_string()),
        official_name: Some(parts[2].to_string()),
        pipeline_tag: Some(pipeline_tag.to_string()),
        task_type_primary: Some(pipeline_tag.to_string()),
        task_classification_source: Some("hf-pipeline-tag".into()),
        task_classification_confidence: Some(1.0),
        model_type_resolution_source: Some("model-type-resolver-medium-hints".into()),
        model_type_resolution_confidence: Some(0.65),
        input_modalities: Some(signature.input_modalities),
        output_modalities: Some(signature.output_modalities),
        ..Default::default()
    };
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();
    dir
}

/// LTX-2's own declaration: a video transformer and VAE beside the audio VAE
/// and vocoder of its soundtrack.
const LTX2_MODEL_INDEX: &str = r#"{
  "_class_name": "LTX2Pipeline",
  "audio_vae": ["diffusers", "AutoencoderKLLTX2Audio"],
  "text_encoder": ["transformers", "Gemma3ForConditionalGeneration"],
  "tokenizer": ["transformers", "GemmaTokenizerFast"],
  "transformer": ["diffusers", "LTX2VideoTransformer3DModel"],
  "vae": ["diffusers", "AutoencoderKLLTX2Video"],
  "vocoder": ["ltx2", "LTX2VocoderWithBWE"]
}"#;

#[tokio::test]
async fn a_video_package_tagged_audio_is_reported_then_moved_to_video() {
    let (_temp, library) = fixture().await;
    let relocations = record_relocations(&library);
    let old_id = "audio/ltx-2_3/ltx-sdnq";
    let old_dir = add_model(
        &library,
        old_id,
        &[("model_index.json", LTX2_MODEL_INDEX)],
        "text-to-audio",
    )
    .await;
    // A family directory an earlier move emptied.
    std::fs::create_dir_all(library.library_root().join("diffusion/trellis")).unwrap();
    library
        .index()
        .set_link_exclusion(old_id, "comfyui", true)
        .unwrap();

    let check = library.check_consistency().await.unwrap();
    assert!(check.dry_run);
    assert_eq!(check.misfiled_models.len(), 1, "{check:#?}");
    let finding = &check.misfiled_models[0];
    assert_eq!(finding.model_id, old_id);
    assert_eq!(finding.storage_bucket, "audio");
    assert_eq!(finding.recorded_category, "audio");
    assert_eq!(finding.category, "video");
    assert_eq!(
        finding.category_source.as_deref(),
        Some(crate::model_library::diffusers_pipeline::DIFFUSERS_PIPELINE_SOURCE)
    );
    assert_eq!(
        finding.target_model_id.as_deref(),
        Some("video/ltx-2_3/ltx-sdnq")
    );
    assert_eq!(finding.blocked_reason, None);
    assert_eq!(
        check.empty_directories,
        vec!["diffusion/trellis".to_string()]
    );

    // A dry run plans and changes nothing.
    let planned = library.repair_consistency(true).await.unwrap();
    assert!(planned.dry_run);
    assert!(planned
        .repairs
        .iter()
        .all(|repair| repair.outcome == ConsistencyRepairOutcome::Planned));
    assert_eq!(planned.repairs.len(), 2);
    assert!(old_dir.exists());
    assert!(library.index().get(old_id).unwrap().is_some());
    assert!(relocations.lock().unwrap().is_empty());

    let repaired = library.repair_consistency(false).await.unwrap();
    assert!(!repaired.dry_run);
    assert!(
        repaired
            .repairs
            .iter()
            .all(|repair| repair.outcome == ConsistencyRepairOutcome::Applied),
        "{repaired:#?}"
    );
    let new_id = "video/ltx-2_3/ltx-sdnq";
    let new_dir = library.library_root().join(new_id);
    assert!(new_dir.join("model_index.json").is_file());
    assert!(!old_dir.exists());
    assert!(
        !library.library_root().join("audio/ltx-2_3").exists(),
        "the family directory the move emptied is removed"
    );
    assert!(
        library.library_root().join("audio").exists(),
        "storage buckets are layout"
    );
    assert!(!library.library_root().join("diffusion/trellis").exists());

    // Index, record and other records all name the new identity.
    assert!(library.index().get(old_id).unwrap().is_none());
    let indexed = library.index().get(new_id).unwrap().unwrap();
    assert_eq!(indexed.model_type, "video");
    let metadata = library.load_metadata(&new_dir).unwrap().unwrap();
    assert_eq!(metadata.model_id.as_deref(), Some(new_id));
    assert_eq!(metadata.model_type.as_deref(), Some("video"));
    assert_eq!(metadata.task_type_primary.as_deref(), Some("text-to-video"));
    assert_eq!(metadata.output_modalities, Some(vec!["video".to_string()]));
    assert_eq!(
        library.index().count_model_link_exclusions(new_id).unwrap(),
        1,
        "rows that name the model move with it"
    );
    assert_eq!(
        relocations.lock().unwrap().as_slice(),
        &[(old_id.to_string(), new_id.to_string())]
    );

    let settled = library.check_consistency().await.unwrap();
    assert!(settled.misfiled_models.is_empty(), "{settled:#?}");
    assert!(settled.empty_directories.is_empty(), "{settled:#?}");
}

#[tokio::test]
async fn a_family_move_removes_the_directory_it_empties_and_keeps_references() {
    let (_temp, library) = fixture().await;
    let relocations = record_relocations(&library);
    let old_id = "audio/old-family/whisper";
    add_model(
        &library,
        old_id,
        &[(
            "config.json",
            r#"{"architectures":["WhisperForConditionalGeneration"],"model_type":"whisper"}"#,
        )],
        "automatic-speech-recognition",
    )
    .await;
    // The record names another family than the path: reclassification
    // moves it within its bucket.
    let dir = library.library_root().join(old_id);
    let mut metadata = library.load_metadata(&dir).unwrap().unwrap();
    metadata.family = Some("openai".into());
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();
    library
        .index()
        .set_link_exclusion(old_id, "comfyui", true)
        .unwrap();

    let moved = library.reclassify_model(old_id).await.unwrap();
    let new_id = "audio/openai/whisper";
    assert_eq!(moved.as_deref(), Some(new_id));
    assert!(!library.library_root().join("audio/old-family").exists());
    assert_eq!(
        library.index().count_model_link_exclusions(new_id).unwrap(),
        1
    );
    assert!(library.index().get(old_id).unwrap().is_none());
    assert_eq!(
        relocations.lock().unwrap().as_slice(),
        &[(old_id.to_string(), new_id.to_string())]
    );
}

#[tokio::test]
async fn a_family_directory_that_still_holds_a_model_stays() {
    let (_temp, library) = fixture().await;
    let config = r#"{"architectures":["WhisperForConditionalGeneration"],"model_type":"whisper"}"#;
    for name in ["first", "second"] {
        add_model(
            &library,
            &format!("audio/shared/{name}"),
            &[("config.json", config)],
            "automatic-speech-recognition",
        )
        .await;
    }
    let dir = library.library_root().join("audio/shared/first");
    let mut metadata = library.load_metadata(&dir).unwrap().unwrap();
    metadata.family = Some("openai".into());
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();

    library
        .reclassify_model("audio/shared/first")
        .await
        .unwrap();
    assert!(library.library_root().join("audio/shared/second").is_dir());
}

#[tokio::test]
async fn a_repair_into_an_occupied_identity_is_refused_with_its_reason() {
    let (_temp, library) = fixture().await;
    for id in ["audio/ltx-2_3/ltx-sdnq", "video/ltx-2_3/ltx-sdnq"] {
        add_model(
            &library,
            id,
            &[("model_index.json", LTX2_MODEL_INDEX)],
            "text-to-audio",
        )
        .await;
    }
    let report = library.repair_consistency(false).await.unwrap();
    let refused = report
        .repairs
        .iter()
        .find(|repair| repair.subject == "audio/ltx-2_3/ltx-sdnq")
        .unwrap();
    assert_eq!(refused.outcome, ConsistencyRepairOutcome::Refused);
    assert!(refused
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("already exists")));
    assert!(library
        .library_root()
        .join("audio/ltx-2_3/ltx-sdnq")
        .is_dir());
}

#[tokio::test]
async fn a_stale_index_row_at_the_target_refuses_the_move_and_keeps_references() {
    let (_temp, library) = fixture().await;
    let id = "audio/ltx-2_3/ltx-sdnq";
    let dir = add_model(
        &library,
        id,
        &[("model_index.json", LTX2_MODEL_INDEX)],
        "text-to-audio",
    )
    .await;
    library
        .index()
        .set_link_exclusion(id, "comfyui", true)
        .unwrap();
    // A row for the target identity without its directory.
    let target = "video/ltx-2_3/ltx-sdnq";
    let metadata = library.load_metadata(&dir).unwrap().unwrap();
    let stale =
        projection::metadata_to_record(target, &library.library_root().join(target), &metadata);
    library.index().upsert(&stale).unwrap();

    let report = library.repair_consistency(false).await.unwrap();
    let finding = &report.misfiled_models[0];
    assert_eq!(
        finding.blocked_code,
        Some(ConsistencyBlockCode::StaleTargetRow)
    );
    assert!(!finding.needs_confirmation);
    assert!(finding
        .blocked_reason
        .as_deref()
        .is_some_and(|reason| reason.contains("index row already holds")));
    // Even the reclassification path itself refuses before moving.
    let refused = library
        .reclassify_model_with_placement(id, ReclassifyPlacement::FollowCategory)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("index row already holds"));
    assert!(dir.is_dir());
    assert_eq!(library.index().count_model_link_exclusions(id).unwrap(), 1);
}

#[tokio::test]
async fn a_model_with_application_links_is_not_moved_under_them() {
    let (temp, library) = fixture().await;
    let id = "audio/ltx-2_3/ltx-sdnq";
    let dir = add_model(
        &library,
        id,
        &[("model_index.json", LTX2_MODEL_INDEX)],
        "text-to-audio",
    )
    .await;
    library
        .link_registry()
        .read()
        .await
        .register(crate::model_library::link_registry::create_link_entry(
            id,
            dir.join("model_index.json"),
            temp.path().join("app/models/model_index.json"),
            crate::model_library::types::LinkType::Symlink,
            "comfyui",
            None,
        ))
        .await
        .unwrap();

    let report = library.repair_consistency(false).await.unwrap();
    let refused = report
        .repairs
        .iter()
        .find(|repair| repair.subject == id)
        .unwrap();
    assert_eq!(refused.outcome, ConsistencyRepairOutcome::Refused);
    assert!(refused
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("application link")));
    assert!(dir.is_dir());
}

#[tokio::test]
async fn a_repair_refuses_a_model_that_changed_since_its_check() {
    let (_temp, library) = fixture().await;
    let id = "audio/ltx-2_3/ltx-sdnq";
    let dir = add_model(
        &library,
        id,
        &[("model_index.json", LTX2_MODEL_INDEX)],
        "text-to-audio",
    )
    .await;
    let checked = library.check_consistency().await.unwrap().misfiled_models[0].clone();
    // A person chooses a category after the check.
    library
        .set_model_category(id, Some(ModelType::Diffusion))
        .await
        .unwrap();
    let refused = library.apply_checked_finding(&checked).await.unwrap_err();
    assert_eq!(refused.code, ConsistencyBlockCode::ChangedSinceCheck);
    assert!(refused
        .error
        .to_string()
        .contains("changed since the consistency check"));
    assert!(dir.is_dir());
}

#[tokio::test]
async fn a_fallback_guess_never_restates_a_recorded_category_in_a_repair() {
    let (_temp, library) = fixture().await;
    let id = "diffusion/flux2/vae";
    let dir = library.library_root().join(id);
    std::fs::create_dir_all(&dir).unwrap();
    // Only the weights' format signature says audio.
    std::fs::write(
        dir.join("weights.gguf"),
        crate::model_library::test_gguf_with_string_keys(&[("general.architecture", "whisper")], 8),
    )
    .unwrap();
    add_model(&library, id, &[], "text-to-image").await;
    // No task tag either: nothing but the fallback describes it.
    let mut metadata = library.load_metadata(&dir).unwrap().unwrap();
    metadata.pipeline_tag = None;
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();

    let report = library.repair_consistency(false).await.unwrap();
    let finding = report
        .misfiled_models
        .iter()
        .find(|finding| finding.model_id == id)
        .unwrap();
    assert_eq!(finding.category, "audio");
    assert!(finding.needs_confirmation);
    assert_eq!(
        finding.blocked_code,
        Some(ConsistencyBlockCode::NeedsConfirmation)
    );
    assert!(report
        .repairs
        .iter()
        .filter(|repair| repair.subject == id)
        .all(|repair| repair.outcome == ConsistencyRepairOutcome::Refused
            && repair.needs_confirmation
            && repair.reason_code == Some(ConsistencyBlockCode::NeedsConfirmation)));
    assert!(dir.is_dir(), "the model stays where it is");

    // Ordinary re-detection records the fallback's category in place; the
    // repair still does not move the model on it.
    // (The GGUF names its own family, so re-detection files it there.)
    let id = library.reclassify_model(id).await.unwrap().unwrap();
    assert!(id.starts_with("diffusion/"), "{id}");
    let report = library.repair_consistency(false).await.unwrap();
    let finding = report
        .misfiled_models
        .iter()
        .find(|finding| finding.model_id == id)
        .unwrap();
    assert_eq!(finding.recorded_category, "audio");
    assert!(finding.needs_confirmation, "{finding:#?}");
    assert!(library.library_root().join(&id).is_dir());
}

#[tokio::test]
async fn a_move_on_a_task_tag_alone_waits_for_a_persons_category() {
    // LTX-2.3 fp8 single-file checkpoints: recorded as video from their task
    // tag, stored under audio/. Nothing in their files says video.
    let (_temp, library) = fixture().await;
    let id = "audio/ltx-2_3/ltx-2_3-fp8";
    let dir = add_model(
        &library,
        id,
        &[("README.md", "# LTX-2.3 fp8")],
        "image-to-video",
    )
    .await;
    let mut metadata = library.load_metadata(&dir).unwrap().unwrap();
    metadata.model_type = Some("video".into());
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();

    let report = library.repair_consistency(false).await.unwrap();
    let finding = report
        .misfiled_models
        .iter()
        .find(|finding| finding.model_id == id)
        .unwrap_or_else(|| panic!("{report:#?}"));
    assert_eq!(finding.category, "video");
    assert_eq!(
        finding.category_source.as_deref(),
        Some("model-type-resolver-medium-hints")
    );
    assert!(finding.needs_confirmation, "{finding:#?}");
    assert_eq!(
        finding.blocked_code,
        Some(ConsistencyBlockCode::NeedsConfirmation)
    );
    let wire = serde_json::to_value(finding).unwrap();
    assert_eq!(wire["needs_confirmation"], true);
    assert_eq!(wire["blocked_code"], "needs_confirmation");
    // The reason stays readable for people.
    assert!(finding
        .blocked_reason
        .as_deref()
        .is_some_and(|reason| reason.starts_with("needs confirmation")
            && reason.contains("set_model_category")));
    assert!(dir.is_dir(), "the model stays until a person confirms it");

    // A person's choice is strong evidence: the next repair places it.
    library
        .set_model_category(id, Some(ModelType::Video))
        .await
        .unwrap();
    assert!(dir.is_dir(), "choosing a category never moves the model");
    let report = library.repair_consistency(false).await.unwrap();
    let new_id = "video/ltx-2_3/ltx-2_3-fp8";
    let finding = report
        .misfiled_models
        .iter()
        .find(|finding| finding.model_id == id)
        .unwrap_or_else(|| panic!("{report:#?}"));
    assert_eq!(finding.blocked_reason, None, "{finding:#?}");
    assert_eq!(finding.target_model_id.as_deref(), Some(new_id));
    assert!(report.repairs.iter().any(|repair| repair.subject == id
        && repair.outcome == ConsistencyRepairOutcome::Applied
        && repair.target.as_deref() == Some(new_id)));
    assert!(!dir.exists());
    assert!(library.library_root().join(new_id).is_dir());
    assert!(library.index().get(new_id).unwrap().is_some());
}

#[tokio::test]
async fn a_family_only_move_goes_ahead_on_weak_category_evidence() {
    // Stored under the bucket its task tag gives it, but in a family
    // directory its record no longer names. The weak evidence is about the
    // category, which nothing disputes.
    let (_temp, library) = fixture().await;
    let old_id = "video/old-family/ltx-2_3-fp8";
    let dir = add_model(
        &library,
        old_id,
        &[("README.md", "# LTX-2.3 fp8")],
        "image-to-video",
    )
    .await;
    let mut metadata = library.load_metadata(&dir).unwrap().unwrap();
    metadata.family = Some("ltx-2_3".into());
    library.save_metadata(&dir, &metadata).await.unwrap();
    library.index_model_dir(&dir).await.unwrap();

    let report = library.repair_consistency(false).await.unwrap();
    let new_id = "video/ltx-2_3/ltx-2_3-fp8";
    let finding = report
        .misfiled_models
        .iter()
        .find(|finding| finding.model_id == old_id)
        .unwrap_or_else(|| panic!("{report:#?}"));
    assert_eq!(
        finding.category_source.as_deref(),
        Some("model-type-resolver-medium-hints")
    );
    assert_eq!(finding.storage_bucket, "video");
    assert_eq!(finding.recorded_category, "video");
    assert_eq!(finding.category, "video");
    assert_eq!(finding.target_model_id.as_deref(), Some(new_id));
    assert_eq!(finding.blocked_reason, None, "{finding:#?}");
    assert!(report
        .repairs
        .iter()
        .any(|repair| repair.subject == old_id
            && repair.outcome == ConsistencyRepairOutcome::Applied));
    assert!(!dir.exists());
    assert!(library.library_root().join(new_id).is_dir());
    assert!(!library.library_root().join("video/old-family").exists());
}
