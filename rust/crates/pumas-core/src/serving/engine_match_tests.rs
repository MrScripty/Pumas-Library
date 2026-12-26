use super::*;
use crate::providers::ProviderRegistry;

fn runnable(matches: &[RuntimeProviderMatch]) -> Vec<RuntimeProviderId> {
    matches
        .iter()
        .filter(|entry| entry.runnable)
        .map(|entry| entry.provider)
        .collect()
}

fn refusal_code(matches: &[RuntimeProviderMatch], id: RuntimeProviderId) -> ModelServeErrorCode {
    matches
        .iter()
        .find(|entry| entry.provider == id)
        .and_then(|entry| entry.refusal.as_ref())
        .map(|refusal| refusal.code)
        .expect("refused provider")
}

#[test]
fn a_category_narrowed_by_its_own_tag_names_its_serving_tasks() {
    let task = ModelServingTask::resolve("diffusion", [Some("image-to-3d")]);
    assert_eq!(task.state, ModelTaskState::Known);
    assert_eq!(task.tasks, [ServingTask::MeshGeneration]);
    assert_eq!(task.declared_task.as_deref(), Some("image-to-3d"));
    assert_eq!(
        task.reason,
        "diffusion models (image-to-3d) need an engine that serves 3D generation"
    );

    let audio = ModelServingTask::resolve("audio", [Some("automatic-speech-recognition")]);
    assert_eq!(audio.tasks, [ServingTask::SpeechRecognition]);
}

/// An operation offered from a tag has an engine that serving accepts: what a
/// tag names is always part of what the match asks an engine for.
#[test]
fn a_tag_never_names_work_outside_its_category() {
    for tag in [
        "text-generation",
        "question-answering",
        "summarization",
        "image-text-to-text",
        "visual-question-answering",
        "document-question-answering",
        "video-text-to-text",
        "image-to-text",
        "feature-extraction",
        "sentence-similarity",
        "image-feature-extraction",
        "text-ranking",
        "text-classification",
        "text-to-image",
        "image-to-image",
        "image-to-3d",
        "text-to-video",
        "automatic-speech-recognition",
        "text-to-speech",
    ] {
        let named = task_tag_serving_tasks(tag).unwrap();
        let matched = ModelServingTask::for_repository(tag);
        assert_eq!(matched.state, ModelTaskState::Known, "{tag}");
        assert!(
            named.iter().all(|task| matched.tasks.contains(task)),
            "{tag}: {named:?} is not within {:?}",
            matched.tasks
        );
    }
    assert_eq!(task_tag_serving_tasks("image-segmentation"), None);
}

#[test]
fn a_tag_from_another_category_does_not_override_the_library_category() {
    // Real library: rerankers whose repositories are tagged text-classification.
    let task = ModelServingTask::resolve("reranker", [Some("text-classification")]);
    assert_eq!(task.tasks, [ServingTask::Reranking]);
    assert_eq!(task.declared_task, None);

    // The library's classification wins over a stale Hugging Face tag.
    let video = ModelServingTask::resolve("video", [Some("text-to-video"), Some("text-to-audio")]);
    assert_eq!(video.declared_task.as_deref(), Some("text-to-video"));
}

#[test]
fn a_category_without_a_narrowing_tag_covers_all_its_tasks() {
    let task = ModelServingTask::resolve("diffusion", [None, Some("unknown")]);
    assert_eq!(
        task.tasks,
        [ServingTask::ImageGeneration, ServingTask::MeshGeneration]
    );
}

#[test]
fn an_unknown_category_takes_the_declared_tags_category() {
    let task = ModelServingTask::resolve("unknown", [Some("text-generation")]);
    assert_eq!(task.category, "llm");
    assert_eq!(task.tasks, [ServingTask::Chat, ServingTask::Completion]);
}

#[test]
fn an_unknown_task_is_reported_and_matched_on_format_only() {
    let task = ModelServingTask::resolve("unknown", [None]);
    assert_eq!(task.state, ModelTaskState::Unknown);
    assert!(task.tasks.is_empty());
    assert!(task.reason.contains("matched on artifact format only"));
    let matches = match_providers(
        ModelArtifacts::Primary(Some(ExecutableArtifactFormat::Gguf)),
        &task,
        &PrimaryFileFacts::default(),
        &ProviderRegistry::builtin(),
    );
    assert!(runnable(&matches).contains(&RuntimeProviderId::TrellisCpp));
    assert_eq!(
        refusal_code(&matches, RuntimeProviderId::OnnxRuntime),
        ModelServeErrorCode::InvalidFormat
    );
}

#[test]
fn a_category_no_engine_serves_is_refused_by_every_engine_with_the_reason() {
    let task = ModelServingTask::resolve("vision", [Some("image-segmentation")]);
    assert_eq!(task.state, ModelTaskState::Unserved);
    assert_eq!(
        task.reason,
        "no engine serves vision models (image-segmentation)"
    );
    let matches = match_providers(
        ModelArtifacts::Primary(Some(ExecutableArtifactFormat::Safetensors)),
        &task,
        &PrimaryFileFacts::default(),
        &ProviderRegistry::builtin(),
    );
    assert!(runnable(&matches).is_empty());
    assert_eq!(
        refusal_code(&matches, RuntimeProviderId::Torch),
        ModelServeErrorCode::UnsupportedTask
    );
}

#[test]
fn a_text_gguf_search_result_names_only_the_chat_engines() {
    // #357: format alone named trellis.cpp and sd.cpp for every GGUF.
    let (task, matches) = search_result_engines(
        "text-generation",
        &["gguf".to_string()],
        &ProviderRegistry::builtin(),
    );
    assert_eq!(task.state, ModelTaskState::Known);
    assert_eq!(
        runnable(&matches),
        [
            RuntimeProviderId::Ollama,
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderId::Strata
        ]
    );
    let trellis = matches
        .iter()
        .find(|entry| entry.provider == RuntimeProviderId::TrellisCpp)
        .unwrap();
    assert_eq!(trellis.display_name, "trellis.cpp");
    assert_eq!(
        trellis.refusal.as_ref().unwrap().message,
        // A repository has no category to change, so no such advice.
        "trellis.cpp serves 3D generation, not llm models (text-generation)"
    );
}

#[test]
fn a_tag_no_category_covers_is_named_in_the_format_only_reason() {
    let library = ModelServingTask::resolve("unknown", [Some("any-to-any")]);
    assert_eq!(library.state, ModelTaskState::Unknown);
    assert_eq!(
        library.reason,
        "the model has no category and no category covers its task (any-to-any), so engines \
         are matched on artifact format only; set its category to match them on its task"
    );
    let repository = ModelServingTask::for_repository("any-to-any");
    assert_eq!(
        repository.reason,
        "no category covers the repository's task (any-to-any), so engines are matched on \
         artifact format only"
    );
    assert_eq!(
        ModelServingTask::for_repository("").reason,
        "the repository declares no task, so engines are matched on artifact format only"
    );
}

#[test]
fn audio_that_is_not_speech_is_served_by_no_engine() {
    for tag in [
        "audio-classification",
        "audio-to-audio",
        "voice-activity-detection",
    ] {
        let task = ModelServingTask::resolve("audio", [Some(tag)]);
        assert_eq!(task.state, ModelTaskState::Unserved, "{tag}");
    }
    let untagged = ModelServingTask::resolve("audio", [None]);
    assert_eq!(
        untagged.tasks,
        [
            ServingTask::SpeechGeneration,
            ServingTask::SpeechRecognition
        ]
    );
}

#[test]
fn a_vision_image_embedder_needs_an_embedding_engine() {
    let task = ModelServingTask::resolve("vision", [Some("image-feature-extraction")]);
    assert_eq!(task.state, ModelTaskState::Known);
    assert_eq!(task.tasks, [ServingTask::Embedding]);
}

#[test]
fn a_search_result_fits_a_provider_that_loads_any_listed_format() {
    let (_, matches) = search_result_engines(
        "text-to-image",
        &[
            "safetensors".to_string(),
            "gguf".to_string(),
            "pytorch".to_string(),
        ],
        &ProviderRegistry::builtin(),
    );
    assert_eq!(
        runnable(&matches),
        [RuntimeProviderId::Torch, RuntimeProviderId::SdCpp]
    );
}

#[test]
fn a_search_result_without_an_engine_format_is_refused_with_that_reason() {
    let (_, matches) = search_result_engines(
        "text-generation",
        &["pytorch".to_string()],
        &ProviderRegistry::builtin(),
    );
    assert!(matches.iter().all(|entry| {
        entry
            .refusal
            .as_ref()
            .map(|refusal| refusal.message.as_str())
            == Some("the repository lists no artifact format an engine loads")
    }));
}

#[test]
fn a_gguf_that_is_not_a_language_model_is_refused_with_the_engine_that_runs_it() {
    use crate::model_library::part_files::tests::gguf;
    let folder = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: Vec<u8>| {
        let path = folder.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let flux = write(
        "flux.gguf",
        gguf(
            &[("general.architecture", "flux")],
            &[],
            &[("double_blocks.0.img_attn.qkv.weight", &[8, 8])],
        ),
    );
    let registry = ProviderRegistry::builtin();
    let refusals = |category: &str| {
        let task = ModelServingTask::resolve(category, [None]);
        let file = PrimaryFileFacts {
            not_a_language_model: gguf_not_a_language_model(&flux, &task, &registry),
            ..Default::default()
        };
        match_providers(
            ModelArtifacts::Primary(Some(ExecutableArtifactFormat::Gguf)),
            &task,
            &file,
            &registry,
        )
    };
    // No category: the task cannot refuse it, so the file's header does.
    let unknown = refusals("unknown");
    let reason = |matches: &[RuntimeProviderMatch], id| {
        matches
            .iter()
            .find(|entry| entry.provider == id)
            .and_then(|entry| entry.refusal.as_ref())
            .map(|refusal| refusal.message.clone())
            .expect("refused provider")
    };
    let message = reason(&unknown, RuntimeProviderId::LlamaCpp);
    assert!(message.starts_with("llama.cpp cannot run"), "{message}");
    assert!(message.contains("`flux`"), "{message}");
    assert!(
        message.contains("Run it on stable-diffusion.cpp."),
        "{message}"
    );
    assert!(runnable(&unknown).contains(&RuntimeProviderId::SdCpp));

    // A wrong category would refuse the right engine, so the reason says so.
    let message = reason(&refusals("llm"), RuntimeProviderId::LlamaCpp);
    assert!(
        message.contains("after setting the model's category"),
        "{message}"
    );

    // Its tensors show what it is, also when its header names no architecture.
    let unnamed = write(
        "unnamed.gguf",
        gguf(
            &[],
            &[],
            &[("double_blocks.0.img_attn.qkv.weight", &[8, 8])],
        ),
    );
    let task = ModelServingTask::resolve("unknown", [None]);
    let reason = gguf_not_a_language_model(&unnamed, &task, &registry).unwrap();
    assert!(
        reason.starts_with("its file holds another kind of model (image or video model), not a"),
        "{reason}"
    );

    // A language model, a header that says too little to tell and a file that
    // cannot be read are left to the engine.
    let thin = write(
        "thin.gguf",
        gguf(&[("general.architecture", "llama")], &[], &[]),
    );
    let language = write(
        "llama.gguf",
        gguf(
            &[("general.architecture", "llama")],
            &[("llama.context_length", 4096)],
            &[],
        ),
    );
    let unreadable = write("broken.gguf", b"GGUF".to_vec());
    let task = ModelServingTask::resolve("llm", [None]);
    let untold = write(
        "untold.gguf",
        gguf(
            &[("general.architecture", "llama")],
            &[],
            &[("embed_tokens.weight", &[8, 8])],
        ),
    );
    for path in [language, thin, untold, unreadable] {
        assert_eq!(gguf_not_a_language_model(&path, &task, &registry), None);
    }
}
