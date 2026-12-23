//! Inference settings Pumas applies when it serves a model.
//!
//! A *surface* is the set of saved settings Pumas owns for one kind of
//! served model. This module is the single owner of each surface's schema,
//! of how each runtime receives a saved value, and of the merge into an
//! outgoing request. The schema a client shows and the merge a request gets
//! come from the same table, so the editor can only offer what a runtime
//! applies.
//!
//! The merge rule is the same for every runtime: a value the request states
//! explicitly wins; a saved null leaves the runtime's or model's own default.
//!
//! Models without a surface keep their stored settings as metadata for other
//! apps; Pumas does not apply those.

use serde_json::{json, Map, Value};

use super::{
    InferenceParamSchema, InferenceSettingRefusal, InferenceSettingRuntime, ParamConstraints,
    ParamType, RuntimeProviderId,
};

/// Revision of stored settings on a Pumas-applied surface. Every non-null
/// stored value at this revision is a choice the user saved.
pub const INFERENCE_SETTINGS_REVISION: u32 = 2;

/// A model's inference settings and who uses them.
#[derive(Debug, Clone)]
pub struct InferenceSettingsView {
    pub settings: Vec<InferenceParamSchema>,
    /// True when Pumas applies these settings to the runtimes serving the
    /// model; their schema is fixed. False when Pumas stores them for other
    /// apps without applying them; their schema may be extended.
    pub applied_by_pumas: bool,
}

/// What leaving an applied setting blank means.
const BLANK_MEANS_DEFAULT: &str = "Model default";
const THINKING_KEY: &str = "reasoning_effort";
/// The largest integer a desktop JSON consumer represents exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Thinking controls a chat template reads, found by the variables it uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChatTemplateThinking {
    /// The template reads `enable_thinking`: thinking turns on or off.
    toggle: bool,
    /// The template reads `reasoning_effort`: it takes an effort level.
    effort: bool,
    /// No particular template: every control is assumed. Used only to look
    /// up how a runtime receives a setting, never to offer or apply a level.
    unread: bool,
}

impl ChatTemplateThinking {
    /// A template without thinking controls.
    pub const NONE: Self = Self {
        toggle: false,
        effort: false,
        unread: false,
    };
    /// The template was not read; every control is assumed.
    pub(crate) const UNREAD: Self = Self {
        toggle: true,
        effort: true,
        unread: true,
    };

    /// The thinking controls a Jinja chat template declares.
    pub fn from_template(template: &str) -> Self {
        Self {
            toggle: template.contains("enable_thinking"),
            effort: template.contains("reasoning_effort"),
            unread: false,
        }
    }

    /// Thinking levels the template can honour, as `(value, label)`. A
    /// template that only toggles thinking offers Off and On; one that takes
    /// an effort level offers the levels, and Off when it also toggles.
    fn levels(self) -> Vec<(&'static str, &'static str)> {
        let mut levels = Vec::new();
        if self.toggle {
            levels.push(("none", "Off"));
        }
        if self.effort {
            levels.extend([("low", "Low"), ("medium", "Medium"), ("high", "High")]);
        }
        if self.toggle && (!self.effort || self.unread) {
            levels.push(("on", "On"));
        }
        levels
    }
}

/// Model facts that select a surface.
#[derive(Debug, Clone, Copy, Default)]
pub struct InferenceSurfaceFacts<'a> {
    /// Lower-case extension of the primary file (`gguf`, `basalt`, ...).
    pub file_format: &'a str,
    pub model_type: &'a str,
    pub subtype: Option<&'a str>,
    /// The model's primary task (`text-to-image`, ...), when classified.
    pub task: Option<&'a str>,
    /// Thinking controls of the model's chat template (in a GGUF, or in a
    /// Transformers package's own files), when read.
    pub thinking: ChatTemplateThinking,
}

/// The settings Pumas applies for one kind of served model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceSurface {
    /// A Basalt pack served by Basalt.
    Basalt,
    /// A GGUF text or vision-language model chat-served by llama.cpp,
    /// Ollama or Strata.
    GgufText { thinking: ChatTemplateThinking },
    /// A GGUF model served for embeddings, reranking or decisions: no
    /// generation settings apply.
    GgufWithoutSampling,
    /// A Transformers (safetensors) text or vision-language model
    /// chat-served by vLLM or SGLang.
    TransformersText { thinking: ChatTemplateThinking },
    /// A diffusers text-to-image pipeline served by Torch.
    TorchImage,
    /// A diffusers video pipeline served by Torch.
    TorchVideo,
}

impl InferenceSurface {
    /// The surface Pumas owns for a model, or `None` when its settings are
    /// metadata Pumas stores for other apps without applying.
    pub fn for_model(facts: &InferenceSurfaceFacts<'_>) -> Option<Self> {
        let task = facts.task.map(str::to_ascii_lowercase);
        let task = task.as_deref();
        match (facts.file_format, facts.model_type) {
            ("basalt", _) => Some(Self::Basalt),
            ("gguf", "llm" | "vlm") if facts.subtype != Some("dllm") => Some(Self::GgufText {
                thinking: facts.thinking,
            }),
            ("gguf", "embedding" | "reranker" | "decision") => Some(Self::GgufWithoutSampling),
            // Torch serves diffusers packages; GGUF diffusion belongs to
            // other runtimes, which apply no saved settings.
            ("gguf", _) => None,
            ("safetensors", "llm" | "vlm") if facts.subtype != Some("dllm") => {
                Some(Self::TransformersText {
                    thinking: facts.thinking,
                })
            }
            (_, "diffusion") if task == Some("text-to-image") => Some(Self::TorchImage),
            (_, "video") if matches!(task, Some("text-to-video" | "image-to-video")) => {
                Some(Self::TorchVideo)
            }
            _ => None,
        }
    }

    /// The runtimes that serve this surface.
    fn providers(self) -> &'static [RuntimeProviderId] {
        match self {
            Self::Basalt => &[RuntimeProviderId::Basalt],
            Self::GgufText { .. } => &[
                RuntimeProviderId::LlamaCpp,
                RuntimeProviderId::Ollama,
                RuntimeProviderId::Strata,
            ],
            Self::GgufWithoutSampling => &[],
            Self::TransformersText { .. } => &[RuntimeProviderId::Vllm, RuntimeProviderId::Sglang],
            Self::TorchImage | Self::TorchVideo => &[RuntimeProviderId::Torch],
        }
    }

    fn keys(self) -> Vec<&'static str> {
        match self {
            Self::Basalt => vec![
                THINKING_KEY,
                "temperature",
                "top_p",
                "top_k",
                "min_p",
                "repetition_penalty",
                "presence_penalty",
                "frequency_penalty",
                "seed",
                "max_tokens",
            ],
            Self::GgufText { thinking } => {
                let mut keys = Vec::new();
                if !thinking.levels().is_empty() {
                    keys.push(THINKING_KEY);
                }
                keys.extend([
                    "temperature",
                    "top_p",
                    "top_k",
                    "min_p",
                    "repeat_penalty",
                    "presence_penalty",
                    "frequency_penalty",
                    "seed",
                    "max_tokens",
                ]);
                keys
            }
            Self::GgufWithoutSampling => Vec::new(),
            Self::TransformersText { thinking } => {
                let mut keys = Vec::new();
                if !thinking.levels().is_empty() {
                    keys.push(THINKING_KEY);
                }
                keys.extend([
                    "temperature",
                    "top_p",
                    "top_k",
                    "min_p",
                    "repetition_penalty",
                    "presence_penalty",
                    "frequency_penalty",
                    "seed",
                    "max_tokens",
                ]);
                keys
            }
            Self::TorchImage => vec!["num_inference_steps", "guidance_scale", "seed"],
            Self::TorchVideo => vec!["num_inference_steps", "guidance_scale", "seed", "fps"],
        }
    }

    /// The surface's settings, each blank (null), with how every runtime
    /// that serves it receives a saved value.
    pub fn settings(self) -> Vec<InferenceParamSchema> {
        self.keys()
            .into_iter()
            .map(|key| {
                let spec = spec(self, key);
                InferenceParamSchema {
                    key: key.into(),
                    label: spec.label.into(),
                    param_type: spec.param_type.clone(),
                    default: Value::Null,
                    description: Some(spec.description.into()),
                    constraints: Some(ParamConstraints {
                        min: spec.min,
                        max: spec.max,
                        allowed_values: spec.allowed.clone(),
                    }),
                    blank_means: Some(BLANK_MEANS_DEFAULT.into()),
                    runtimes: Some(
                        self.providers()
                            .iter()
                            .map(|provider| projection(self, key, *provider).declaration(*provider))
                            .collect(),
                    ),
                }
            })
            .collect()
    }

    /// Read stored settings as this surface's values.
    ///
    /// Settings stored before Pumas applied them (no revision) carry
    /// import-time placeholders that were shown but never sent; a stored
    /// value equal to that placeholder is read as blank so applying saved
    /// settings does not change what those models already do. Values the
    /// surface cannot take are read as blank; keys outside it are dropped.
    pub fn read_stored(
        self,
        stored: Option<&[InferenceParamSchema]>,
        revision: Option<u32>,
    ) -> Vec<InferenceParamSchema> {
        let mut settings = self.settings();
        let Some(stored) = stored else {
            return settings;
        };
        for entry in &mut settings {
            let Some(value) = stored
                .iter()
                .find(|stored| stored.key == entry.key)
                .map(|stored| &stored.default)
                .filter(|value| !value.is_null())
            else {
                continue;
            };
            if self.is_import_placeholder(revision, &entry.key, value) {
                continue;
            }
            match check_value(self, entry, value) {
                Ok(value) => entry.default = value,
                // The value stays stored; it is neither shown nor applied
                // until the user saves a value this surface takes.
                // Every request reads this; the editor shows it blank.
                Err(err) => tracing::debug!("Reading a stored setting as blank: {err}"),
            }
        }
        settings
    }

    /// Check submitted settings against this surface and return its
    /// settings carrying the submitted values. Every refusal names the
    /// setting and why.
    pub fn validate(
        self,
        submitted: Vec<InferenceParamSchema>,
    ) -> crate::Result<Vec<InferenceParamSchema>> {
        let mut settings = self.settings();
        let mut seen = std::collections::BTreeSet::new();
        for setting in submitted {
            if !seen.insert(setting.key.clone()) {
                return Err(refusal(&setting.key, "it appears more than once"));
            }
            let Some(entry) = settings.iter_mut().find(|entry| entry.key == setting.key) else {
                return Err(refusal(
                    &setting.key,
                    "this model's runtimes do not take it; Pumas applies only the settings it lists",
                ));
            };
            if !setting.default.is_null() {
                entry.default = check_value(self, entry, &setting.default)?;
            }
        }
        Ok(settings)
    }

    /// Whether a stored value is a placeholder the importer wrote before
    /// Pumas applied settings: shown as a default, never chosen or sent.
    /// Only records below the current revision on surfaces the importer
    /// filled carry them. Basalt settings were blank until chosen; video
    /// models imported as diffusion before reclassification carry them.
    pub fn is_import_placeholder(self, revision: Option<u32>, key: &str, value: &Value) -> bool {
        matches!(
            self,
            Self::GgufText { .. }
                | Self::TransformersText { .. }
                | Self::TorchImage
                | Self::TorchVideo
        ) && revision.is_none_or(|revision| revision < INFERENCE_SETTINGS_REVISION)
            && is_legacy_placeholder(key, value)
    }

    /// Stored entries this surface does not list, kept for other apps: each
    /// declares that no runtime receives it, and has no blank meaning.
    ///
    /// An import placeholder (`revision` below the current one) for a
    /// setting this surface names differently, such as the Repeat Penalty
    /// the importer wrote on every text model, was never anyone's choice and
    /// is not listed.
    pub fn stored_for_other_apps(
        self,
        stored: Option<&[InferenceParamSchema]>,
        revision: Option<u32>,
    ) -> Vec<InferenceParamSchema> {
        let keys = self.keys();
        let mut seen = std::collections::BTreeSet::new();
        stored
            .unwrap_or_default()
            .iter()
            .filter(|entry| {
                !keys.contains(&entry.key.as_str())
                    && !self.is_import_placeholder(revision, &entry.key, &entry.default)
                    && seen.insert(entry.key.clone())
            })
            .map(|entry| InferenceParamSchema {
                blank_means: None,
                runtimes: Some(
                    self.providers()
                        .iter()
                        .map(|provider| InferenceSettingRuntime {
                            provider: *provider,
                            applied: false,
                            refusal: Some(InferenceSettingRefusal::NotAcceptedByRuntime),
                            note: Some(OTHER_APPS_NOTE.into()),
                        })
                        .collect(),
                ),
                ..entry.clone()
            })
            .collect()
    }

    /// Why this surface refuses a setting it does not offer for this model,
    /// when the setting is one Pumas applies elsewhere: a Thinking Level on
    /// a model whose chat template has no thinking controls.
    pub fn withheld(self, key: &str) -> Option<&'static str> {
        match self {
            Self::GgufText { thinking } | Self::TransformersText { thinking }
                if key == THINKING_KEY && thinking.levels().is_empty() =>
            {
                Some("this model's chat template has no thinking controls")
            }
            _ => None,
        }
    }

    /// Whether this surface takes `value` for the setting `key`.
    pub fn takes_value(self, key: &str, value: &Value) -> bool {
        self.settings()
            .iter()
            .find(|entry| entry.key == key)
            .is_some_and(|entry| check_value(self, entry, value).is_ok())
    }

    /// Check request options against this surface's constraints, for
    /// typed operations that carry the same settings per request.
    pub fn validate_request_options(self, options: &Map<String, Value>) -> crate::Result<()> {
        for entry in self.settings() {
            if let Some(value) = options.get(&entry.key).filter(|value| !value.is_null()) {
                check_value(self, &entry, value)?;
            }
        }
        Ok(())
    }
}

/// The form settings are persisted in: what blank means and how each
/// runtime receives a value are derived from the surface on every read, so
/// metadata does not keep them.
pub fn persisted_form(settings: Vec<InferenceParamSchema>) -> Vec<InferenceParamSchema> {
    settings
        .into_iter()
        .map(|setting| InferenceParamSchema {
            blank_means: None,
            runtimes: None,
            ..setting
        })
        .collect()
}

/// A saved whole-number setting that fits `u32`, when set.
pub fn saved_u32(settings: &[InferenceParamSchema], key: &str) -> Option<u32> {
    saved_value(settings, key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
}

/// A saved numeric setting, when set.
pub fn saved_f64(settings: &[InferenceParamSchema], key: &str) -> Option<f64> {
    saved_value(settings, key).and_then(Value::as_f64)
}

/// Whether Ollama would receive a saved thinking effort for this request: a
/// saved Low, Medium or High the request does not state itself. Only then
/// does Ollama's own view of the model's thinking matter.
pub fn ollama_thinking_effort_pending(
    settings: &[InferenceParamSchema],
    body: &Map<String, Value>,
) -> bool {
    saved_value(settings, THINKING_KEY)
        .and_then(Value::as_str)
        .is_some_and(|level| !matches!(level, "none" | "on"))
        && !is_explicit(
            GenerationDialect::Ollama { thinks: true },
            body,
            THINKING_KEY,
        )
}

fn saved_value<'a>(settings: &'a [InferenceParamSchema], key: &str) -> Option<&'a Value> {
    settings
        .iter()
        .find(|setting| setting.key == key)
        .map(|setting| &setting.default)
        .filter(|value| !value.is_null())
}

/// How a generation request reaches its runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationDialect {
    Basalt,
    LlamaCpp,
    /// `thinks`: Ollama reports the model can think. Ollama refuses a
    /// thinking request for a model it does not report as thinking, so only
    /// Off is sent then.
    Ollama {
        thinks: bool,
    },
    Vllm,
    Sglang,
    /// Strata's OpenAI-compatible server, which reads the llama.cpp and
    /// vLLM `chat_template_kwargs` convention for thinking.
    Strata,
}

/// The OpenAI-compatible route a generation request uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationRoute {
    Chat,
    Completion,
}

impl GenerationDialect {
    fn provider(self) -> RuntimeProviderId {
        match self {
            Self::Basalt => RuntimeProviderId::Basalt,
            Self::LlamaCpp => RuntimeProviderId::LlamaCpp,
            Self::Ollama { .. } => RuntimeProviderId::Ollama,
            Self::Vllm => RuntimeProviderId::Vllm,
            Self::Sglang => RuntimeProviderId::Sglang,
            Self::Strata => RuntimeProviderId::Strata,
        }
    }

    fn surface(self) -> InferenceSurface {
        match self {
            Self::Basalt => InferenceSurface::Basalt,
            Self::LlamaCpp | Self::Ollama { .. } | Self::Strata => InferenceSurface::GgufText {
                thinking: ChatTemplateThinking::UNREAD,
            },
            Self::Vllm | Self::Sglang => InferenceSurface::TransformersText {
                thinking: ChatTemplateThinking::UNREAD,
            },
        }
    }
}

/// Merge saved settings into an OpenAI-compatible generation request.
///
/// A setting the request states explicitly (under any name the runtime
/// reads for it) is left alone; a saved null adds nothing. Settings the
/// runtime's API cannot take are not sent; their schema says so.
pub fn apply_saved_generation_settings(
    dialect: GenerationDialect,
    route: GenerationRoute,
    saved: &[InferenceParamSchema],
    body: &mut Map<String, Value>,
) {
    let surface = dialect.surface();
    let provider = dialect.provider();
    for entry in saved {
        if entry.default.is_null() || is_explicit(dialect, body, &entry.key) {
            continue;
        }
        match projection(surface, &entry.key, provider) {
            Projection::Field => {
                body.insert(entry.key.clone(), entry.default.clone());
            }
            Projection::TopKAllAsMinusOne => {
                let value = match entry.default.as_i64() {
                    Some(0) => json!(-1),
                    _ => entry.default.clone(),
                };
                body.insert(entry.key.clone(), value);
            }
            Projection::ChatTemplateKwargs if route == GenerationRoute::Chat => {
                insert_template_thinking(body, &entry.default);
            }
            Projection::OllamaReasoningEffort if route == GenerationRoute::Chat => {
                let level = match entry.default.as_str() {
                    Some("none") => json!("none"),
                    // Ollama has no plain "on", and some versions refuse an
                    // effort string for models without effort levels: the
                    // model's own default applies.
                    Some("on") => continue,
                    _ if dialect == (GenerationDialect::Ollama { thinks: false }) => continue,
                    _ => entry.default.clone(),
                };
                body.insert(THINKING_KEY.into(), level);
            }
            _ => {}
        }
    }
}

/// How one runtime receives a saved value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Projection {
    /// A top-level request field with the setting's own name.
    Field,
    /// The chat template variables `enable_thinking`/`reasoning_effort`,
    /// passed in `chat_template_kwargs` (llama.cpp, Strata, vLLM, SGLang).
    ChatTemplateKwargs,
    /// Ollama's OpenAI-compatible `reasoning_effort`.
    OllamaReasoningEffort,
    /// A top-level `top_k` for a runtime that takes -1, not 0, for every
    /// token.
    TopKAllAsMinusOne,
    /// A typed field of the runtime's own request.
    Typed,
    /// The runtime's API has no field for it.
    NotAccepted(&'static str),
    /// The surface does not have this setting.
    Absent,
}

impl Projection {
    fn declaration(self, provider: RuntimeProviderId) -> InferenceSettingRuntime {
        let applied = |note: Option<&str>| InferenceSettingRuntime {
            provider,
            applied: true,
            refusal: None,
            note: note.map(str::to_string),
        };
        match self {
            Self::Field | Self::Typed => applied(None),
            Self::ChatTemplateKwargs => applied(Some(
                "Chat requests only, through the chat template's thinking variables",
            )),
            Self::TopKAllAsMinusOne => applied(Some(
                "0 is sent as -1, this runtime's value for every token",
            )),
            Self::OllamaReasoningEffort => applied(Some(
                "Chat requests only, as reasoning_effort. On is not sent, since Ollama has no plain on value; the model's own default applies. Low, Medium and High are sent only when Ollama reports the model can think",
            )),
            Self::NotAccepted(reason) => InferenceSettingRuntime {
                provider,
                applied: false,
                refusal: Some(InferenceSettingRefusal::NotAcceptedByRuntime),
                note: Some(reason.into()),
            },
            Self::Absent => InferenceSettingRuntime {
                provider,
                applied: false,
                refusal: Some(InferenceSettingRefusal::NotAcceptedByRuntime),
                note: Some("This runtime does not take the setting".into()),
            },
        }
    }
}

const OTHER_APPS_NOTE: &str = "Stored for other apps; Pumas does not send it";

const OLLAMA_NO_FIELD: &str =
    "Ollama's OpenAI-compatible endpoint, which Pumas uses, has no field for this setting";

fn projection(surface: InferenceSurface, key: &str, provider: RuntimeProviderId) -> Projection {
    use RuntimeProviderId::{Basalt, LlamaCpp, Ollama, Sglang, Strata, Torch, Vllm};
    if !surface.keys().contains(&key) {
        return Projection::Absent;
    }
    match (surface, provider, key) {
        (InferenceSurface::Basalt, Basalt, _) => Projection::Field,
        (InferenceSurface::GgufText { .. }, LlamaCpp | Strata, THINKING_KEY) => {
            Projection::ChatTemplateKwargs
        }
        (InferenceSurface::GgufText { .. }, Ollama, THINKING_KEY) => {
            Projection::OllamaReasoningEffort
        }
        (InferenceSurface::GgufText { .. }, Ollama, "top_k" | "min_p" | "repeat_penalty") => {
            Projection::NotAccepted(OLLAMA_NO_FIELD)
        }
        (InferenceSurface::GgufText { .. }, LlamaCpp | Ollama | Strata, _) => Projection::Field,
        // Both pass `chat_template_kwargs` to the model's chat template.
        (InferenceSurface::TransformersText { .. }, Vllm | Sglang, THINKING_KEY) => {
            Projection::ChatTemplateKwargs
        }
        (InferenceSurface::TransformersText { .. }, Sglang, "top_k") => {
            Projection::TopKAllAsMinusOne
        }
        (InferenceSurface::TransformersText { .. }, Vllm | Sglang, _) => Projection::Field,
        (InferenceSurface::TorchImage | InferenceSurface::TorchVideo, Torch, _) => {
            Projection::Typed
        }
        _ => Projection::Absent,
    }
}

/// Request fields that mean the caller chose a setting itself: the
/// setting's own name and the other names the dialect's runtime reads for
/// it, top-level or as `parent.field`. A null value states nothing.
fn is_explicit(dialect: GenerationDialect, body: &Map<String, Value>, key: &str) -> bool {
    let stated = |name: &str| {
        let value = match name.split_once('.') {
            Some((parent, field)) => body.get(parent).and_then(|value| value.get(field)),
            None => body.get(name),
        };
        value.is_some_and(|value| !value.is_null())
    };
    stated(key)
        || explicit_aliases(dialect, key)
            .iter()
            .any(|name| stated(name))
}

/// Other request names a dialect's runtime reads for a setting.
fn explicit_aliases(dialect: GenerationDialect, key: &str) -> &'static [&'static str] {
    use GenerationDialect::{Basalt, LlamaCpp, Ollama, Sglang, Strata, Vllm};
    match (dialect, key) {
        (Basalt, "max_tokens") => &["max_completion_tokens"],
        (Basalt, THINKING_KEY) => &[
            "reasoning_budget",
            "reasoning_budget_tokens",
            "thinking_budget_tokens",
            "reasoning.effort",
            "reasoning.enabled",
            "thinking.budget_tokens",
            "chat_template_kwargs.reasoning_effort",
            "chat_template_kwargs.enable_thinking",
        ],
        (LlamaCpp, "max_tokens") => &["max_completion_tokens", "n_predict"],
        (LlamaCpp, "repeat_penalty") => &["repetition_penalty"],
        (LlamaCpp, THINKING_KEY) => &[
            "reasoning_budget_tokens",
            "thinking_budget_tokens",
            "reasoning_control",
            "chat_template_kwargs.reasoning_effort",
            "chat_template_kwargs.enable_thinking",
        ],
        (Ollama { .. }, THINKING_KEY) => &["reasoning.effort"],
        (Vllm | Sglang, "max_tokens") => &["max_completion_tokens"],
        (Vllm, THINKING_KEY) => &[
            "thinking_token_budget",
            "chat_template_kwargs.reasoning_effort",
            "chat_template_kwargs.enable_thinking",
            "chat_template_kwargs.thinking",
        ],
        // SGLang also takes a top-level `thinking` toggle and a `reasoning`
        // object (`effort` or `reasoning_effort`, `enabled` or `enable`).
        (Sglang, THINKING_KEY) => &[
            "thinking",
            "reasoning.effort",
            "reasoning.reasoning_effort",
            "reasoning.enabled",
            "reasoning.enable",
            "chat_template_kwargs.reasoning_effort",
            "chat_template_kwargs.enable_thinking",
            "chat_template_kwargs.thinking",
        ],
        (Strata, "max_tokens") => &["max_completion_tokens"],
        (Strata, "repeat_penalty") => &["repetition_penalty"],
        (Strata, THINKING_KEY) => &[
            "reasoning.effort",
            "reasoning_budget_tokens",
            "thinking_token_budget",
            "thinking_budget",
            "thinking_budget_tokens",
            "chat_template_kwargs.enable_thinking",
            "chat_template_kwargs.reasoning_effort",
            "chat_template_kwargs.thinking_mode",
        ],
        _ => &[],
    }
}

/// Add a saved thinking level to the chat template variables a runtime
/// passes to the model's template (llama.cpp, Strata, vLLM, SGLang),
/// keeping any variables the request already sets.
fn insert_template_thinking(body: &mut Map<String, Value>, level: &Value) {
    let kwargs = body
        .entry("chat_template_kwargs")
        .or_insert_with(|| Value::Object(Map::new()));
    // A null states no variables.
    if kwargs.is_null() {
        *kwargs = Value::Object(Map::new());
    }
    // A request whose template variables are not an object is malformed;
    // the runtime refuses it with its own reason.
    let Some(kwargs) = kwargs.as_object_mut() else {
        return;
    };
    match level.as_str() {
        Some("none") => {
            kwargs.insert("enable_thinking".into(), json!(false));
        }
        Some("on") => {
            kwargs.insert("enable_thinking".into(), json!(true));
        }
        Some(level) => {
            kwargs.insert("enable_thinking".into(), json!(true));
            kwargs.insert(THINKING_KEY.into(), json!(level));
        }
        None => {}
    }
}

/// One setting's schema.
struct Spec {
    label: &'static str,
    param_type: ParamType,
    description: &'static str,
    min: Option<f64>,
    max: Option<f64>,
    /// The value must be greater than `min`, not equal to it.
    exclusive_min: bool,
    allowed: Option<Vec<Value>>,
}

fn spec(surface: InferenceSurface, key: &str) -> Spec {
    let number = |label, description, min: Option<f64>, max: Option<f64>| Spec {
        label,
        param_type: ParamType::Number,
        description,
        min,
        max,
        exclusive_min: false,
        allowed: None,
    };
    let integer = |label, description, min: f64, max: f64| Spec {
        label,
        param_type: ParamType::Integer,
        description,
        min: Some(min),
        max: Some(max),
        exclusive_min: false,
        allowed: None,
    };
    let basalt = surface == InferenceSurface::Basalt;
    let transformers = matches!(surface, InferenceSurface::TransformersText { .. });
    match key {
        THINKING_KEY => {
            let levels: Vec<Value> = match surface {
                InferenceSurface::GgufText { thinking }
                | InferenceSurface::TransformersText { thinking } => thinking
                    .levels()
                    .into_iter()
                    .map(|(value, label)| json!({"value": value, "label": label}))
                    .collect(),
                _ => ["none", "minimal", "low", "medium", "high", "max"]
                    .map(|level| json!(level))
                    .into(),
            };
            Spec {
                label: "Thinking Level",
                param_type: ParamType::String,
                description: "How much the model thinks before it answers",
                min: None,
                max: None,
                exclusive_min: false,
                allowed: Some(levels),
            }
        }
        // vLLM refuses a temperature above 2, as Basalt does.
        "temperature" => number(
            "Temperature",
            "Sampling temperature; higher is more varied",
            Some(0.0),
            (basalt || transformers).then_some(2.0),
        ),
        "top_p" => Spec {
            exclusive_min: true,
            ..number(
                "Top P",
                "Nucleus sampling threshold, above 0 and at most 1",
                Some(0.0),
                Some(1.0),
            )
        },
        "top_k" => integer(
            "Top K",
            "Sample from the K most likely tokens",
            // -1 considers every token on Basalt, vLLM and SGLang.
            if basalt || transformers { -1.0 } else { 0.0 },
            f64::from(i32::MAX),
        ),
        "min_p" => number(
            "Min P",
            "Drop tokens below this share of the most likely token's probability",
            Some(0.0),
            Some(1.0),
        ),
        "repeat_penalty" => number(
            "Repeat Penalty",
            "Penalty for repeating recent tokens; 1 is none",
            Some(0.0),
            None,
        ),
        // SGLang refuses a repetition penalty above 2.
        "repetition_penalty" => Spec {
            exclusive_min: true,
            ..number(
                "Repetition Penalty",
                "Penalty for repeating tokens, above 0; 1 is none",
                Some(0.0),
                transformers.then_some(2.0),
            )
        },
        "presence_penalty" => number(
            "Presence Penalty",
            "Penalty for tokens that already appeared",
            Some(-2.0),
            Some(2.0),
        ),
        "frequency_penalty" => number(
            "Frequency Penalty",
            "Penalty that grows with how often a token appeared",
            Some(-2.0),
            Some(2.0),
        ),
        "seed" => match surface {
            InferenceSurface::Basalt => integer(
                "Seed",
                "Random seed for repeatable sampling",
                -MAX_SAFE_INTEGER,
                MAX_SAFE_INTEGER,
            ),
            _ => integer(
                "Seed",
                "Random seed for repeatable results",
                0.0,
                f64::from(u32::MAX),
            ),
        },
        "max_tokens" => integer(
            "Maximum Output Tokens",
            "The most tokens one answer may generate",
            1.0,
            MAX_SAFE_INTEGER,
        ),
        "num_inference_steps" => integer(
            "Inference Steps",
            "Denoising steps",
            1.0,
            f64::from(u32::MAX),
        ),
        "guidance_scale" => number(
            "Guidance Scale",
            "Classifier-free guidance, passed to the pipeline's guidance_scale",
            Some(0.0),
            None,
        ),
        "fps" => integer(
            "Frame Rate",
            "Playback frames per second",
            1.0,
            f64::from(u32::MAX),
        ),
        _ => unreachable!("every surface key has a spec"),
    }
}

/// Check one value against its setting and return the stored form.
fn check_value(
    surface: InferenceSurface,
    entry: &InferenceParamSchema,
    value: &Value,
) -> crate::Result<Value> {
    let spec = spec(surface, &entry.key);
    if let Some(allowed) = &spec.allowed {
        // Basalt also accepts `xhigh` as its dialect's name for `max`.
        if surface == InferenceSurface::Basalt && value.as_str() == Some("xhigh") {
            return Ok(json!("max"));
        }
        // A labelled choice offers its `value`; a plain choice offers itself.
        let offered = allowed.iter().any(|choice| match choice.get("value") {
            Some(offered) => offered == value,
            None => choice == value,
        });
        return if offered {
            Ok(value.clone())
        } else {
            Err(refusal(
                &entry.key,
                "the value is not one of the levels this model offers",
            ))
        };
    }
    if matches!(spec.param_type, ParamType::Integer) && !(value.is_i64() || value.is_u64()) {
        return Err(refusal(&entry.key, "the value must be a whole number"));
    }
    let Some(number) = value.as_f64().filter(|number| number.is_finite()) else {
        return Err(refusal(&entry.key, "the value must be a finite number"));
    };
    let above_min = spec.min.is_none_or(|min| {
        if spec.exclusive_min {
            number > min
        } else {
            number >= min
        }
    });
    if !above_min || spec.max.is_some_and(|max| number > max) {
        let lower = spec.min.map(|min| {
            if spec.exclusive_min {
                format!("above {min}")
            } else {
                format!("at least {min}")
            }
        });
        let upper = spec.max.map(|max| format!("at most {max}"));
        let bounds: Vec<_> = lower.into_iter().chain(upper).collect();
        return Err(refusal(
            &entry.key,
            &format!(
                "the value is outside the allowed range; it must be {}",
                bounds.join(" and ")
            ),
        ));
    }
    Ok(value.clone())
}

fn refusal(key: &str, reason: &str) -> crate::PumasError {
    crate::PumasError::InvalidParams {
        message: format!("Inference setting {key} was refused: {reason}"),
    }
}

/// Values the importer wrote into every model's settings before Pumas
/// applied them. They were shown as defaults, never sent to a runtime.
fn is_legacy_placeholder(key: &str, value: &Value) -> bool {
    let placeholder = match key {
        "temperature" => 0.7,
        "top_p" => 0.9,
        "top_k" => 40.0,
        "repeat_penalty" => 1.1,
        "seed" => -1.0,
        "num_inference_steps" => 20.0,
        "guidance_scale" => 7.0,
        _ => return false,
    };
    value.as_f64() == Some(placeholder)
}

#[cfg(test)]
#[path = "inference_surfaces_tests.rs"]
mod tests;
