//! The plugins this build ships (ADR 0014 section 1, "Where the registry
//! lives").
//!
//! The manifests in `launcher-data/plugins/` are compiled in here, and this
//! module builds the registry from them once. Registry order is embedding
//! order, which matches `ProviderRegistry::builtin()`: Ollama, llama.cpp,
//! ONNX Runtime, Torch, trellis.cpp, stable-diffusion.cpp, Strata, then Basalt, then the
//! Tier 1 servers that have no builtin constructor (vLLM, SGLang), then the
//! connectors (Community Tokens), then the remote providers (OpenAI,
//! Anthropic, Gemini, OpenRouter, Ollama Cloud, Community Tokens' gateway).
//! `basalt.json` is
//! embedded only where Basalt is distributed (the `basalt` feature on a Linux
//! x86_64 build), so other builds list no Basalt plugin. The launcher root's
//! copy of these files is not read.

#[cfg(feature = "inference-plugins")]
pub(crate) mod anthropic_messages;
#[cfg(feature = "inference-plugins")]
pub(crate) mod gemini;
#[cfg(feature = "inference-plugins")]
pub(crate) mod remote;

use pumas_library::plugins::{ManifestSource, PluginRegistry};

macro_rules! manifest {
    ($name:literal) => {
        ManifestSource {
            name: $name,
            json: include_str!(concat!("../../../../../launcher-data/plugins/", $name)),
        }
    };
}

/// Every manifest this build embeds, in registry order.
pub(crate) fn embedded_manifests() -> Vec<ManifestSource<'static>> {
    #[allow(unused_mut)]
    let mut manifests = vec![
        manifest!("ollama.json"),
        manifest!("llama-cpp.json"),
        manifest!("onnx-runtime.json"),
        manifest!("torch.json"),
        manifest!("trellis-cpp.json"),
        manifest!("sd-cpp.json"),
        manifest!("strata.json"),
    ];
    #[cfg(feature = "basalt")]
    manifests.push(manifest!("basalt.json"));
    // Tier 1 servers (ADR 0014 section 4): the generic OpenAI-compatible
    // adapter, with no hand-written provider constructor.
    manifests.push(manifest!("vllm.json"));
    manifests.push(manifest!("sglang.json"));
    // Connectors (ADR 0017) follow the inference backends. They are never
    // engines: the registry's engine lookups and `get_plugins` leave them out.
    manifests.push(manifest!("community-tokens.json"));
    // Remote providers (ADR 0018). Peers, listed in no order of preference,
    // and never engines.
    manifests.push(manifest!("openai.json"));
    manifests.push(manifest!("anthropic.json"));
    manifests.push(manifest!("gemini.json"));
    manifests.push(manifest!("openrouter.json"));
    manifests.push(manifest!("ollama-cloud.json"));
    manifests.push(manifest!("community-tokens-gateway.json"));
    manifests
}

/// The registry of the embedded plugins.
pub(crate) fn registry() -> PluginRegistry {
    PluginRegistry::from_sources(embedded_manifests())
}

/// The Tier 1 Python server the embedded plugin `id` declares, for its
/// version manager to list and install.
#[cfg(feature = "inference-plugins")]
pub(crate) fn openai_server_spec(
    id: &str,
) -> Option<pumas_library::providers::openai_server::OpenAiServerSpec> {
    registry()
        .get(id)?
        .as_inference_backend()?
        .openai_server_spec()
}

#[cfg(test)]
mod tests;
