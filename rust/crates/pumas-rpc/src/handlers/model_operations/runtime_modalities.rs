//! What a served model accepts and produces, as its runtime declares it
//! (ADR 0005). Read-only and bounded; this is a runtime declaration, not
//! model-byte or semantic attestation.
//!
//! llama.cpp reports a model's declared modalities in `/v1/models`
//! (`architecture.input_modalities`/`output_modalities`, from the GGUF and its
//! projector, for loaded and unloaded router models alike) and the loaded
//! session's live ones in `/props` (`modalities.vision`/`audio`/`video`).
//! Other providers declare a fixed set.
use super::super::openai_gateway;
use super::types::{Modality, ModalitySet, UnavailableModality};
use crate::server::AppState;
use pumas_library::models::{RuntimeProviderId, ServedModelStatus};
use serde_json::Value;
use std::{collections::BTreeSet, sync::OnceLock, time::Duration};

const MAX_MODELS_BYTES: usize = 256 * 1024;
const MAX_PROPS_BYTES: usize = 64 * 1024;
/// Bounds on the voice names a runtime reports; they are labels, not data.
const MAX_VOICES: usize = 256;
const MAX_VOICE_BYTES: usize = 128;

/// One observation of a served model's modalities.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Observation {
    /// What the model accepts and produces.
    pub declared: ModalitySet,
    /// Non-text inputs the loaded session reports ready now.
    pub live: BTreeSet<Modality>,
    /// The runtime reports the model as a native decision model.
    pub decisions: bool,
    /// The runtime answered; `false` means its declaration is unknown.
    pub observed: bool,
    /// The runtime published the model's own declaration (llama.cpp
    /// `/v1/models` architecture), not a fixed provider default.
    pub runtime_declared: bool,
    /// The loaded session can speak now (llama.cpp `/props` lists voices).
    pub speech_live: bool,
    /// Voices the loaded session offers for speech output.
    pub voices: Vec<String>,
}

impl Observation {
    pub fn declares_input(&self, modality: Modality) -> bool {
        self.declared.input.contains(&modality)
    }
    /// Declared and usable now: not reported unavailable with a reason.
    pub fn usable_input(&self, modality: Modality) -> bool {
        self.declares_input(modality)
            && !self
                .declared
                .unavailable
                .iter()
                .any(|entry| entry.modality == modality)
    }
    pub fn live(&self, modality: Modality) -> bool {
        modality == Modality::Text || self.live.contains(&modality)
    }
}

/// What the library knows about a served model before asking its runtime.
/// llama.cpp derives non-text modalities from the GGUF and its projector, so a
/// text-only model with no projector is never probed.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Hints<'a> {
    /// Library category; refines llama.cpp's generic `text` output for
    /// embedders and rerankers.
    pub model_type: Option<&'a str>,
    /// A projector sits beside the weights.
    pub projector: bool,
    /// The recorded task implies non-text input (vision, audio, multimodal
    /// embedding).
    pub media_task: bool,
    /// The recorded task or category may be a native decision model.
    pub decision: bool,
    /// A Torch audio model speaks (text in, audio out) rather than
    /// transcribes; its slot or record says which.
    pub speech_output: bool,
    /// A Torch image slot's pipelines take an image to edit.
    pub image_input: bool,
}

/// Observe a served model.
pub(super) async fn observe(
    state: &AppState,
    served: &ServedModelStatus,
    hints: Hints<'_>,
) -> Observation {
    let model_type = hints.model_type;
    match served.provider {
        RuntimeProviderId::LlamaCpp => llama_cpp(state, served, hints).await,
        RuntimeProviderId::Basalt => {
            let Some(health) = super::super::serving_basalt::model_health(state, served).await
            else {
                return Observation::default();
            };
            let mut result = fixed([Modality::Text], [Modality::Text]);
            result.runtime_declared = true;
            if health.images {
                result.declared.input.push(Modality::Image);
                result.live.insert(Modality::Image);
            }
            result
        }
        RuntimeProviderId::OnnxRuntime => fixed(
            [Modality::Text],
            [pooled_output(model_type, Modality::Vector)],
        ),
        RuntimeProviderId::Torch if model_type == Some("audio") && hints.speech_output => {
            let mut observation = fixed([Modality::Text], [Modality::Audio]);
            observation.speech_live = true;
            observation
        }
        RuntimeProviderId::Torch if model_type == Some("audio") => {
            fixed([Modality::Audio], [Modality::Text])
        }
        // The generic video adapter takes a prompt and, when its pipeline
        // declares one, a conditioning image (narrowed per slot).
        RuntimeProviderId::Torch if model_type == Some("video") => {
            fixed([Modality::Text, Modality::Image], [Modality::Video])
        }
        RuntimeProviderId::Torch if matches!(model_type, Some("embedding" | "reranker")) => fixed(
            [Modality::Text],
            [pooled_output(model_type, Modality::Vector)],
        ),
        RuntimeProviderId::Torch if hints.image_input => {
            fixed([Modality::Text, Modality::Image], [Modality::Image])
        }
        RuntimeProviderId::Torch => fixed([Modality::Text], [Modality::Image]),
        // trellis.cpp generates a mesh from one image.
        RuntimeProviderId::TrellisCpp => fixed([Modality::Image], [Modality::Mesh]),
        // stable-diffusion.cpp declares the model's modes and image inputs
        // through its recipe and the loaded model (ADR 0011).
        RuntimeProviderId::SdCpp => match super::sd_cpp::facts(state, served).await {
            Some(facts) => {
                let (input, output) = super::sd_cpp::modalities(&facts);
                Observation {
                    live: input
                        .iter()
                        .copied()
                        .filter(|m| *m != Modality::Text)
                        .collect(),
                    declared: ModalitySet {
                        unavailable: Vec::new(),
                        input,
                        output,
                    },
                    decisions: false,
                    observed: true,
                    runtime_declared: true,
                    speech_live: false,
                    voices: Vec::new(),
                }
            }
            None => Observation::default(),
        },
        _ => fixed(
            [Modality::Text],
            [pooled_output(model_type, Modality::Text)],
        ),
    }
}

fn fixed<const I: usize, const O: usize>(
    input: [Modality; I],
    output: [Modality; O],
) -> Observation {
    Observation {
        declared: ModalitySet {
            unavailable: Vec::new(),
            input: input.to_vec(),
            output: output.to_vec(),
        },
        live: input.into_iter().filter(|m| *m != Modality::Text).collect(),
        decisions: false,
        observed: true,
        runtime_declared: false,
        speech_live: false,
        voices: Vec::new(),
    }
}

/// Embedders produce vectors and rerankers produce scored rankings, although
/// llama.cpp declares both as `text`.
fn pooled_output(model_type: Option<&str>, otherwise: Modality) -> Modality {
    match model_type {
        Some("embedding" | "embeddings") => Modality::Vector,
        Some("reranker") => Modality::Json,
        _ => otherwise,
    }
}

fn content_modality(name: &str) -> Option<Modality> {
    Some(match name {
        "text" => Modality::Text,
        "image" | "vision" => Modality::Image,
        "audio" => Modality::Audio,
        "video" => Modality::Video,
        _ => return None,
    })
}

async fn llama_cpp(state: &AppState, served: &ServedModelStatus, hints: Hints<'_>) -> Observation {
    let model_type = hints.model_type;
    let read_props = hints.projector || hints.media_task;
    let read_models = hints.projector || hints.decision;
    if !read_props && !read_models {
        // No projector and no decision head: text in, text (or vector) out.
        return fixed(
            [Modality::Text],
            [pooled_output(model_type, Modality::Text)],
        );
    }
    let Some(base) = endpoint_base(served) else {
        return Observation::default();
    };
    let provider_id = openai_gateway::provider_request_model_id(served, &state.provider_registry);
    let models_url = format!("{base}/v1/models");
    let props_url = format!("{base}/props");
    let props_query = [
        ("model", served.model_id.as_str()),
        // Never load a model to answer a read-only query.
        ("autoload", "false"),
    ];
    let (models, props) = tokio::join!(
        async {
            if read_models {
                bounded_json(state, served, &models_url, &[], MAX_MODELS_BYTES).await
            } else {
                None
            }
        },
        async {
            if read_props {
                bounded_json(state, served, &props_url, &props_query, MAX_PROPS_BYTES).await
            } else {
                None
            }
        },
    );
    let props = props.filter(|props| {
        props["is_sleeping"].as_bool() == Some(false)
            && props["build_info"]
                .as_str()
                .is_some_and(|v| !v.is_empty() && v.len() <= 256)
    });
    // A session that can speak lists its voices; names over the bounds are
    // not offered rather than truncated.
    let voices = props.as_ref().and_then(|props| props["voices"].as_array());
    let speech_live = voices.is_some();
    let voices: Vec<String> = voices
        .map(|voices| {
            voices
                .iter()
                .filter_map(Value::as_str)
                .filter(|voice| {
                    !voice.is_empty()
                        && voice.len() <= MAX_VOICE_BYTES
                        && !voice.chars().any(char::is_control)
                })
                .take(MAX_VOICES)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let live: BTreeSet<Modality> = props
        .map(|props| {
            props["modalities"]
                .as_object()
                .map(|flags| {
                    flags
                        .iter()
                        .filter(|(_, on)| on.as_bool() == Some(true))
                        .filter_map(|(name, _)| content_modality(name))
                        .collect()
                })
                .unwrap_or_default()
        })
        .unwrap_or_default();
    // A router lists every model; a dedicated server lists its one model.
    let entry = models
        .as_ref()
        .and_then(|models| {
            let entries = models["data"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            entries
                .iter()
                .find(|entry| entry["id"].as_str() == Some(provider_id.as_str()))
                .or(match entries {
                    [only] => Some(only),
                    _ => None,
                })
                .cloned()
        })
        // An entry without modality fields (older llama.cpp) declares nothing; the
        // live session stands in for it, exactly as for a missing entry.
        .filter(|entry| {
            ["input_modalities", "output_modalities"]
                .iter()
                .any(|key| entry["architecture"][key].is_array())
        });
    let Some(entry) = entry else {
        // Without a declaration the loaded session's live inputs stand in for
        // it; with neither, the declaration is unknown.
        let observed = !live.is_empty();
        let mut input = live.clone();
        input.insert(Modality::Text);
        return Observation {
            declared: ModalitySet {
                unavailable: Vec::new(),
                input: input.into_iter().collect(),
                output: vec![pooled_output(model_type, Modality::Text)],
            },
            live,
            decisions: false,
            observed,
            runtime_declared: false,
            // Without the model's declaration speech output is not offered.
            speech_live: false,
            voices: Vec::new(),
        };
    };
    let names = |key: &str| -> Vec<String> {
        entry["architecture"][key]
            .as_array()
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut input: BTreeSet<Modality> = names("input_modalities")
        .iter()
        .filter_map(|name| content_modality(name))
        .collect();
    input.insert(Modality::Text);
    let outputs = names("output_modalities");
    let decisions = outputs.iter().any(|name| name == "decisions");
    let mut output = BTreeSet::new();
    if decisions {
        output.insert(Modality::Json);
    } else {
        output.insert(pooled_output(model_type, Modality::Text));
        // Speech output is declared by the runtime; `/tts` serves it when
        // the loaded session reports voices.
        output.extend(
            outputs
                .iter()
                .filter_map(|name| content_modality(name))
                .filter(|m| *m != Modality::Text),
        );
    }
    let mut live: BTreeSet<Modality> = live.into_iter().filter(|m| input.contains(m)).collect();
    let speech_live = speech_live && output.contains(&Modality::Audio) && !decisions;
    // llama.cpp reports video for a model whose projector supports it, but
    // decodes clips by running ffmpeg and ffprobe; without them every clip
    // fails with a generic load error. Report the reason instead.
    let mut unavailable = Vec::new();
    if input.contains(&Modality::Video) {
        if let Some(reason) = missing_video_tools() {
            live.remove(&Modality::Video);
            unavailable.push(UnavailableModality {
                modality: Modality::Video,
                reason,
            });
        }
    }
    Observation {
        declared: ModalitySet {
            unavailable,
            input: input.into_iter().collect(),
            output: output.into_iter().collect(),
        },
        live,
        decisions,
        observed: true,
        runtime_declared: true,
        speech_live,
        voices,
    }
}

/// The host tools llama.cpp runs to decode video, when any is missing from the
/// `PATH` Pumas passes to the runtimes it launches. They are host-owned:
/// Pumas reports their absence and never installs them.
fn missing_video_tools() -> Option<String> {
    missing_tools(std::env::var_os("PATH").as_deref(), &["ffmpeg", "ffprobe"])
}

fn missing_tools(path: Option<&std::ffi::OsStr>, tools: &[&str]) -> Option<String> {
    super::ffmpeg::missing_tools(path, tools, "video input")
}

/// The provider endpoint base, when it can carry appended API paths.
fn endpoint_base(served: &ServedModelStatus) -> Option<String> {
    let endpoint = served.endpoint_url.as_ref()?;
    let base = reqwest::Url::parse(endpoint.as_str()).ok()?;
    // The provider transport appends API paths to the endpoint base, so a
    // query or fragment cannot safely take part in that path contract.
    if base.query().is_some() || base.fragment().is_some() {
        return None;
    }
    Some(endpoint.as_str().trim_end_matches('/').to_owned())
}

/// How long one declaration read may take.
const PROBE_BUDGET: Duration = Duration::from_secs(5);

/// A declaration document from the served model's runtime. For an owned
/// session, a read that goes unanswered (the runtime is busy or slow) yields
/// the session's last answer rather than an unknown declaration; a refusal or
/// unreadable document is an answer and is not replaced.
async fn bounded_json(
    state: &AppState,
    served: &ServedModelStatus,
    url: &str,
    query: &[(&str, &str)],
    max_bytes: usize,
) -> Option<Value> {
    let read = read_json(url, query, max_bytes);
    let session = state
        .api
        .observe_owned_runtime_profile(&served.profile_id)
        .ok()
        .flatten()
        .filter(|session| served.endpoint_url.as_ref() == Some(&session.endpoint_url));
    let Some(session) = session else {
        return tokio::time::timeout(PROBE_BUDGET, read)
            .await
            .ok()
            .flatten()
            .flatten();
    };
    // A cache key only: the exact URL and query pairs this read sends.
    // An answer describes the model as served with these settings; a reload
    // with other settings is asked again.
    let question = format!(
        "{url}?{query:?}@{}",
        crate::handlers::runtime_probes::served_settings(served)
    );
    let key =
        crate::handlers::runtime_probes::ProbeKey::new(&served.profile_id, &session, question);
    let (document, provenance) = state
        .runtime_probes
        .llama_cpp
        .answer(key, PROBE_BUDGET, read)
        .await?;
    // An answer this call did not get stands only while the session still
    // owns its listener.
    if provenance != crate::handlers::runtime_probes::Provenance::Answered
        && !state
            .api
            .owned_runtime_profile_has_listener(&served.profile_id, &session)
            .unwrap_or(false)
    {
        return None;
    }
    document
}

/// `None`: no answer arrived. `Some(None)`: the runtime answered with a
/// refusal or a document that is not a bounded JSON value.
async fn read_json(url: &str, query: &[(&str, &str)], max_bytes: usize) -> Option<Option<Value>> {
    static CLIENT: OnceLock<crate::provider_clients::ProviderHttp> = OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            crate::provider_clients::ProviderHttp::build(|builder| {
                builder
                    .connect_timeout(Duration::from_secs(2))
                    .retry(reqwest::retry::never())
            })
            .expect("modality declaration client")
        })
        .for_url(url);
    let mut response = match client.get(url).query(query).send().await {
        Ok(response) => response,
        // Nothing listens there: an answer, not a busy runtime.
        Err(error) if error.is_connect() && !error.is_timeout() => return Some(None),
        Err(_) => return None,
    };
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|n| n > max_bytes as u64)
    {
        return Some(None);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Some(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(serde_json::from_slice::<Value>(&bytes).ok())
}

#[cfg(test)]
mod video_tool_tests {
    #[test]
    fn missing_video_tools_are_named() {
        let directory = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = directory
                .path()
                .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            std::fs::write(&path, b"").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        // A file without an execute bit does not count as the tool.
        #[cfg(unix)]
        {
            std::fs::write(directory.path().join("ffmpeg"), b"").unwrap();
            let path = std::env::join_paths([directory.path()]).unwrap();
            let reason = super::missing_tools(Some(&path), &["ffmpeg"]).unwrap();
            assert!(reason.contains("needs ffmpeg"), "{reason}");
        }
        let path = std::env::join_paths([directory.path()]).unwrap();
        let reason = super::missing_tools(Some(&path), &["ffmpeg", "ffprobe"]).unwrap();
        assert!(reason.contains("ffmpeg and ffprobe"), "{reason}");
        file("ffmpeg");
        let reason = super::missing_tools(Some(&path), &["ffmpeg", "ffprobe"]).unwrap();
        assert!(reason.contains("needs ffprobe on"), "{reason}");
        file("ffprobe");
        assert_eq!(
            super::missing_tools(Some(&path), &["ffmpeg", "ffprobe"]),
            None
        );
        assert!(super::missing_tools(None, &["ffmpeg"]).is_some());
    }
}
