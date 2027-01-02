//! Which runtime providers can run a model.
//!
//! One answer for library models and search results alike: the model's task
//! (its library category, narrowed by the task it declares) against the
//! serving tasks each registered provider declares in its plugin manifest,
//! and the model's artifact formats against the formats each provider loads.
//! Run options, serving validation and Hugging Face search results all use
//! [`provider_model_refusal`], so the run panel offers what serving accepts
//! and a search result names the engines its library copy would get.
//!
//! The model side is the library's own vocabulary: a category
//! ([`ModelType`]) and an optional Hugging Face task tag. A tag narrows a
//! category only when it belongs to it ([`ModelType::from_pipeline_tag`]), so
//! a reranker whose repository is tagged `text-classification` stays a
//! reranker. The provider side is discovered: each provider's
//! `serving_tasks` and `local_artifact_formats` come from its manifest.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::model_library::components::{PartKind, RUNTIME_SLOTS};
use crate::model_library::ModelType;
use crate::models::{ModelServeError, ModelServeErrorCode, RuntimeProviderId};
use crate::providers::{ExecutableArtifactFormat, ProviderBehavior, ProviderRegistry, ServingTask};

/// Whether the model's task is known well enough to match providers on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ModelTaskState {
    /// The model's task maps to the serving tasks in `tasks`.
    Known,
    /// The model's category is one no serving task covers (for example
    /// image segmentation), so every provider is refused with that reason.
    Unserved,
    /// The model has no category and declares no task a category covers,
    /// so providers are matched on artifact format only: a `runnable`
    /// provider then only loads the format, and `reason` says so.
    Unknown,
}

/// What the answer is about, which decides the advice its reasons give.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum TaskSubject {
    /// A library model, whose category the user can change.
    #[default]
    LibraryModel,
    /// A Hugging Face repository, whose task is its pipeline tag.
    Repository,
}

/// The model's task, as the provider match reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct ModelServingTask {
    pub state: ModelTaskState,
    /// The serving tasks a provider must offer one of; empty unless `known`.
    pub tasks: Vec<ServingTask>,
    /// The library category the answer used (`llm`, `diffusion`, ...).
    pub category: String,
    /// The task tag that narrowed the category, when the model declares one
    /// that belongs to it (`image-to-3d`).
    pub declared_task: Option<String>,
    /// How the tasks were derived, or why they could not be.
    pub reason: String,
    #[serde(skip)]
    #[cfg_attr(feature = "contract-schema", schemars(skip))]
    subject: TaskSubject,
}

impl ModelServingTask {
    /// The serving tasks of a model with this library category and declared
    /// task tags, the first tag that belongs to the category winning. A
    /// category of `unknown` takes the first tag's category instead.
    pub fn resolve<'a>(
        category: &str,
        declared_tasks: impl IntoIterator<Item = Option<&'a str>>,
    ) -> Self {
        Self::resolve_for(TaskSubject::LibraryModel, category, declared_tasks)
    }

    /// The serving tasks of a Hugging Face repository with this pipeline tag.
    pub fn for_repository(pipeline_tag: &str) -> Self {
        Self::resolve_for(TaskSubject::Repository, "unknown", [Some(pipeline_tag)])
    }

    fn resolve_for<'a>(
        subject: TaskSubject,
        category: &str,
        declared_tasks: impl IntoIterator<Item = Option<&'a str>>,
    ) -> Self {
        let tags: Vec<&str> = declared_tasks
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|tag| !tag.is_empty() && !tag.eq_ignore_ascii_case("unknown"))
            .collect();
        let mut category = ModelType::from_canonical(&category.trim().to_ascii_lowercase())
            .unwrap_or(ModelType::Unknown);
        if category == ModelType::Unknown {
            category = tags
                .iter()
                .map(|tag| ModelType::from_pipeline_tag(tag))
                .find(|tagged| *tagged != ModelType::Unknown)
                .unwrap_or(ModelType::Unknown);
        }
        let declared_task = tags
            .iter()
            .find(|tag| {
                category != ModelType::Unknown && ModelType::from_pipeline_tag(tag) == category
            })
            .map(|tag| tag.to_ascii_lowercase());
        let tasks = category_serving_tasks(category, declared_task.as_deref());
        let described = describe_category(category, declared_task.as_deref());
        let (state, reason) = match category {
            ModelType::Unknown => (
                ModelTaskState::Unknown,
                unknown_task_reason(subject, tags.first().copied()),
            ),
            _ if tasks.is_empty() => (
                ModelTaskState::Unserved,
                format!("no engine serves {described}"),
            ),
            _ => (
                ModelTaskState::Known,
                format!(
                    "{described} need an engine that serves {}",
                    task_list(&tasks, "or")
                ),
            ),
        };
        Self {
            state,
            tasks,
            category: category.as_str().to_string(),
            declared_task,
            reason,
            subject,
        }
    }
}

fn unknown_task_reason(subject: TaskSubject, tag: Option<&str>) -> String {
    const FORMAT_ONLY: &str = "so engines are matched on artifact format only";
    match (subject, tag) {
        (TaskSubject::LibraryModel, None) => format!(
            "the model has no category and declares no task, {FORMAT_ONLY}; set its category \
             to match them on its task"
        ),
        (TaskSubject::LibraryModel, Some(tag)) => format!(
            "the model has no category and no category covers its task ({tag}), \
             {FORMAT_ONLY}; set its category to match them on its task"
        ),
        (TaskSubject::Repository, None) => {
            format!("the repository declares no task, {FORMAT_ONLY}")
        }
        (TaskSubject::Repository, Some(tag)) => {
            format!("no category covers the repository's task ({tag}), {FORMAT_ONLY}")
        }
    }
}

/// The serving tasks a task tag names, or `None` for a tag that names none.
///
/// The one reading of a task tag: engine matching narrows a model's category
/// with it, and a served model's operations are offered from it, so an
/// operation offered has an engine that serving accepts. Takes Hugging Face
/// tags and the library's own normalized names (`text->image`).
pub fn task_tag_serving_tasks(tag: &str) -> Option<&'static [ServingTask]> {
    use ServingTask::*;
    let tag = tag.trim().to_ascii_lowercase().replace('_', "-");
    Some(match tag.as_str() {
        "text-generation"
        | "text2text-generation"
        | "text-to-text"
        | "conversational"
        | "question-answering"
        | "translation"
        | "summarization" => &[Chat, Completion],
        // Audio-language models chat in text and take audio parts.
        "audio-text-to-text" => &[Chat],
        // Vision-language and omni models chat, with or without images.
        "image-text-to-text"
        | "text+image->text"
        | "any-to-any"
        | "visual-question-answering"
        | "document-question-answering"
        | "video-text-to-text"
        | "text+video->text" => &[Chat, ImageToText],
        // Plain image captioners are not chat models.
        "image-to-text" | "image->text" => &[ImageToText],
        "feature-extraction"
        | "sentence-similarity"
        | "text-embedding"
        | "text->embedding"
        | "image-feature-extraction"
        | "image->embedding" => &[Embedding],
        "text-ranking" | "text->ranking" => &[Reranking],
        "text-classification" | "zero-shot-classification" => &[Decision],
        "text-to-image"
        | "text->image"
        | "image-to-image"
        | "image->image"
        | "text-image-to-image"
        | "text+image->image"
        | "image-inpainting"
        | "unconditional-image-generation" => &[ImageGeneration],
        "image-to-3d" | "image->3d" | "text-to-3d" | "text->3d" => &[MeshGeneration],
        "text-to-video" | "image-to-video" | "video-to-video" | "image-text-to-video" => {
            &[VideoGeneration]
        }
        "automatic-speech-recognition" => &[SpeechRecognition],
        "text-to-speech" | "text-to-audio" => &[SpeechGeneration],
        _ => return None,
    })
}

/// The serving tasks a category covers, narrowed by a declared task tag that
/// belongs to it. Categories that span several tasks without a narrowing tag
/// cover all of them; the answer's reason says which category it read.
fn category_serving_tasks(category: ModelType, declared_task: Option<&str>) -> Vec<ServingTask> {
    use ServingTask::*;
    match category {
        ModelType::Llm => vec![Chat, Completion],
        ModelType::Vlm => vec![Chat, ImageToText],
        ModelType::Reranker => vec![Reranking],
        ModelType::Decision => vec![Decision],
        ModelType::Embedding => vec![Embedding],
        ModelType::Video => vec![VideoGeneration],
        // These span different kinds of work: the tag says which, and one no
        // serving task covers (audio classification, segmentation) has none.
        ModelType::Diffusion | ModelType::Audio | ModelType::Vision => {
            match (declared_task, category) {
                (Some(tag), _) => task_tag_serving_tasks(tag).unwrap_or_default().to_vec(),
                (None, ModelType::Diffusion) => vec![ImageGeneration, MeshGeneration],
                (None, ModelType::Audio) => vec![SpeechGeneration, SpeechRecognition],
                (None, _) => Vec::new(),
            }
        }
        ModelType::Unknown => Vec::new(),
    }
}

fn describe_category(category: ModelType, declared_task: Option<&str>) -> String {
    match declared_task {
        Some(task) => format!("{} models ({task})", category.as_str()),
        None => format!("{} models", category.as_str()),
    }
}

/// A serving task as people read it.
pub fn serving_task_label(task: ServingTask) -> &'static str {
    match task {
        ServingTask::ImageGeneration => "image generation",
        ServingTask::ImageToText => "image to text",
        ServingTask::Chat => "chat",
        ServingTask::Completion => "completion",
        ServingTask::Embedding => "embedding",
        ServingTask::Reranking => "reranking",
        ServingTask::Decision => "decisions",
        ServingTask::MeshGeneration => "3D generation",
        ServingTask::VideoGeneration => "video generation",
        ServingTask::SpeechGeneration => "speech generation",
        ServingTask::SpeechRecognition => "speech recognition",
    }
}

fn task_list(tasks: &[ServingTask], conjunction: &str) -> String {
    let labels: Vec<&str> = tasks.iter().copied().map(serving_task_label).collect();
    match labels.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_string(),
        Some((last, rest)) => format!("{} {conjunction} {last}", rest.join(", ")),
    }
}

/// The artifacts a model offers a provider.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ModelArtifacts<'a> {
    /// A library model's primary file, absent when it has no executable one.
    Primary(Option<ExecutableArtifactFormat>),
    /// The formats a repository lists; a provider that loads any one fits.
    Listed(&'a [ExecutableArtifactFormat]),
}

/// Why a provider cannot run a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderRefusal {
    pub code: ModelServeErrorCode,
    pub message: Cow<'static, str>,
}

/// What a library model's primary file shows about running it, beyond its
/// format and the model's task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrimaryFileFacts {
    /// A reranker GGUF without the head its scores come from.
    pub reranker_without_ranking_head: bool,
    /// Why a language-model engine cannot load the file, when its header
    /// shows that it holds another kind of model.
    pub not_a_language_model: Option<String>,
}

/// Why the GGUF at `path` is not a language model, from its header, naming
/// the engines of `registry` that take it. `None` for a language model, for a
/// file of no known kind and for a header that cannot be read, which the
/// engine reports itself.
/// Blocking.
pub(crate) fn gguf_not_a_language_model(
    path: &std::path::Path,
    task: &ModelServingTask,
    registry: &ProviderRegistry,
) -> Option<String> {
    let facts = crate::model_library::part_files::part_file_facts(path);
    // llama.cpp's loader needs a context length and a vocabulary; a vision
    // projector is loaded beside a language model, never as one.
    if facts.unreadable.is_some()
        || (facts.language_header && facts.kind != Some(PartKind::VisionProjector))
    {
        return None;
    }
    // A header that says too little is no evidence: the engine decides.
    let kind = facts.kind.filter(|kind| *kind != PartKind::LanguageModel)?;
    let what = match facts.architecture.as_deref() {
        Some(architecture) => format!("is a `{architecture}` {}", kind.label()),
        None => format!("holds another kind of model ({})", kind.label()),
    };
    let engines: Vec<&ProviderBehavior> = RUNTIME_SLOTS
        .iter()
        .filter(|runtime| runtime.loads_as_model(kind))
        .filter_map(|runtime| registry.get(runtime.provider))
        .collect();
    let advice = match engines.as_slice() {
        [] => "Use it as a part of the model it belongs to.".to_string(),
        engines => {
            let names: Vec<&str> = engines
                .iter()
                .map(|engine| engine.display_name.as_str())
                .collect();
            let category = if engines
                .iter()
                .any(|engine| task_refusal(task, engine).is_none())
            {
                ""
            } else {
                " after setting the model's category to image or video generation"
            };
            format!("Run it on {}{category}.", names.join(" or "))
        }
    };
    Some(format!("its file {what}, not a language model. {advice}"))
}

pub(crate) const MISSING_ARTIFACT: ProviderRefusal = ProviderRefusal {
    code: ModelServeErrorCode::ModelNotExecutable,
    message: Cow::Borrowed("model has no executable primary artifact"),
};

/// Whether `behavior` can run a model with these artifacts and this task.
/// The artifact is checked first, then the task, then what the
/// file's own header shows.
pub(crate) fn provider_model_refusal(
    artifacts: ModelArtifacts<'_>,
    task: &ModelServingTask,
    file: &PrimaryFileFacts,
    behavior: &ProviderBehavior,
) -> Option<ProviderRefusal> {
    let loads_artifact = match artifacts {
        ModelArtifacts::Primary(None) => return Some(MISSING_ARTIFACT),
        ModelArtifacts::Listed([]) => {
            return Some(ProviderRefusal {
                code: ModelServeErrorCode::ModelNotExecutable,
                message: Cow::Borrowed("the repository lists no artifact format an engine loads"),
            })
        }
        ModelArtifacts::Primary(Some(format)) => behavior.supports_artifact_format(format),
        ModelArtifacts::Listed(formats) => formats
            .iter()
            .any(|format| behavior.supports_artifact_format(*format)),
    };
    if !loads_artifact {
        return Some(ProviderRefusal {
            code: ModelServeErrorCode::InvalidFormat,
            message: Cow::Borrowed("selected provider does not support this model artifact format"),
        });
    }
    if let Some(refusal) = task_refusal(task, behavior) {
        return Some(refusal);
    }
    if let Some(reason) = &file.not_a_language_model {
        if !generates_media(behavior) {
            let engine = &behavior.display_name;
            return Some(ProviderRefusal {
                code: ModelServeErrorCode::InvalidFormat,
                message: Cow::Owned(format!("{engine} cannot run this model: {reason}")),
            });
        }
    }
    if file.reranker_without_ranking_head && behavior.supports_serving_task(ServingTask::Reranking)
    {
        return Some(ProviderRefusal {
            code: ModelServeErrorCode::InvalidFormat,
            message: Cow::Borrowed(
                "this reranker GGUF has no ranking head (cls.output.weight), so llama.cpp \
                 would return meaningless relevance scores; derive one with the \
                 gguf_to_ranking_gguf conversion, use a GGUF converted for reranking, such as \
                 ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF, or change the model's category if it \
                 is a generative model",
            ),
        });
    }
    None
}

/// Whether the engine generates images, video or 3D models, so its models
/// need not be language models.
fn generates_media(behavior: &ProviderBehavior) -> bool {
    [
        ServingTask::ImageGeneration,
        ServingTask::VideoGeneration,
        ServingTask::MeshGeneration,
    ]
    .iter()
    .any(|task| behavior.supports_serving_task(*task))
}

fn task_refusal(task: &ModelServingTask, behavior: &ProviderBehavior) -> Option<ProviderRefusal> {
    let serves = match task.state {
        ModelTaskState::Unknown => return None,
        ModelTaskState::Unserved => false,
        ModelTaskState::Known => task
            .tasks
            .iter()
            .any(|needed| behavior.supports_serving_task(*needed)),
    };
    if serves {
        return None;
    }
    let engine = if behavior.display_name.is_empty() {
        format!("{:?}", behavior.provider)
    } else {
        behavior.display_name.clone()
    };
    let described = describe_category(
        ModelType::from_canonical(&task.category).unwrap_or(ModelType::Unknown),
        task.declared_task.as_deref(),
    );
    let advice = match task.subject {
        TaskSubject::LibraryModel => "; change the model's category if it is wrong",
        TaskSubject::Repository => "",
    };
    Some(ProviderRefusal {
        code: ModelServeErrorCode::UnsupportedTask,
        message: Cow::Owned(format!(
            "{engine} serves {}, not {described}{advice}",
            task_list(&behavior.serving_tasks, "and"),
        )),
    })
}

/// One provider's answer for a model: whether it can run it, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct RuntimeProviderMatch {
    pub provider: RuntimeProviderId,
    /// The engine's own name (`llama.cpp`), from its manifest.
    pub display_name: String,
    pub runnable: bool,
    /// Why the provider cannot run the model; absent when `runnable`.
    pub refusal: Option<ModelServeError>,
}

/// Every registered provider's answer for a model, in registry order.
pub(crate) fn match_providers(
    artifacts: ModelArtifacts<'_>,
    task: &ModelServingTask,
    file: &PrimaryFileFacts,
    registry: &ProviderRegistry,
) -> Vec<RuntimeProviderMatch> {
    registry
        .providers()
        .into_iter()
        .map(|behavior| {
            let refusal = provider_model_refusal(artifacts, task, file, behavior).map(|refusal| {
                ModelServeError::non_critical(refusal.code, refusal.message)
                    .for_provider(behavior.provider)
            });
            RuntimeProviderMatch {
                provider: behavior.provider,
                display_name: behavior.display_name.clone(),
                runnable: refusal.is_none(),
                refusal,
            }
        })
        .collect()
}

/// The task and engines of a Hugging Face search result: its `kind` (the
/// repository's pipeline tag) as both category and declared task, and the
/// formats its tags list. Refusals give no advice to change a category: a
/// repository has none.
pub fn search_result_engines(
    kind: &str,
    formats: &[String],
    registry: &ProviderRegistry,
) -> (ModelServingTask, Vec<RuntimeProviderMatch>) {
    let task = ModelServingTask::for_repository(kind);
    let listed: Vec<ExecutableArtifactFormat> = formats
        .iter()
        .filter_map(|format| ExecutableArtifactFormat::from_extension(format))
        .fold(Vec::new(), |mut listed, format| {
            if !listed.contains(&format) {
                listed.push(format);
            }
            listed
        });
    let providers = match_providers(
        ModelArtifacts::Listed(&listed),
        &task,
        &PrimaryFileFacts::default(),
        registry,
    );
    (task, providers)
}

#[cfg(test)]
#[path = "engine_match_tests.rs"]
mod tests;
