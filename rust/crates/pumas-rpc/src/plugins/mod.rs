//! The plugins this build ships (ADR 0014 section 1, "Where the registry
//! lives").
//!
//! The manifests in `launcher-data/plugins/` are compiled in here, and this
//! module builds the registry from them once. Registry order is embedding
//! order, which matches `ProviderRegistry::builtin()`: Ollama, llama.cpp,
//! ONNX Runtime, Torch, trellis.cpp, stable-diffusion.cpp, Strata, then Basalt, then the
//! connectors (Community Tokens). `basalt.json` is
//! embedded only where Basalt is distributed (the `basalt` feature on a Linux
//! x86_64 build), so other builds list no Basalt plugin. The launcher root's
//! copy of these files is not read.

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
    #[cfg(all(feature = "basalt", target_os = "linux", target_arch = "x86_64"))]
    manifests.push(manifest!("basalt.json"));
    // Connectors (ADR 0017) follow the inference backends. They are never
    // engines: the registry's engine lookups and `get_plugins` leave them out.
    manifests.push(manifest!("community-tokens.json"));
    manifests
}

/// The registry of the embedded plugins.
pub(crate) fn registry() -> PluginRegistry {
    PluginRegistry::from_sources(embedded_manifests())
}

#[cfg(test)]
mod tests;
