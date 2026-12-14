//! The memory facts a run's slots are planned and checked against: the
//! model's weight bytes, the KV cache one token adds, and the free memory
//! sampled now. Run options, serving validation and the dedicated llama.cpp
//! launch read them the same way, so the slots the GUI shows are the slots
//! a launch picks for the same sample.

use std::path::Path;

use super::state::PrimaryState;
use crate::models::RuntimeDeviceMode;
use crate::providers::ExecutableArtifactFormat;
use crate::serving::parallel_requests::{
    plan_slots, SlotMemoryFacts, SlotRequest, SlotRuntime, KV_CACHE_ELEMENT_BYTES,
};
use crate::serving::FreeMemoryObservation;

/// The free memory sampled now. A failed sample leaves every reading unknown
/// rather than failing the caller.
pub(super) async fn sample_free_memory(primary: &PrimaryState) -> FreeMemoryObservation {
    let tracker = primary.resource_tracker.clone();
    match tokio::task::spawn_blocking(move || tracker.get_system_resources()).await {
        // The GPU monitor reports zeros both for "no GPU" and for a failed
        // measurement, so zero total GPU memory is unknown, not absent.
        Ok(Ok(sample)) => {
            let gpu_measured = sample.gpu_memory_total > 0;
            FreeMemoryObservation {
                ram_free_bytes: (sample.ram_total > 0)
                    .then(|| sample.ram_total.saturating_sub(sample.ram_used)),
                ram_total_bytes: (sample.ram_total > 0).then_some(sample.ram_total),
                vram_free_bytes: gpu_measured.then(|| {
                    sample
                        .gpu_memory_total
                        .saturating_sub(sample.gpu_memory_used)
                }),
                vram_total_bytes: gpu_measured.then_some(sample.gpu_memory_total),
            }
        }
        _ => FreeMemoryObservation {
            ram_free_bytes: None,
            ram_total_bytes: None,
            vram_free_bytes: None,
            vram_total_bytes: None,
        },
    }
}

/// The weight bytes the library recorded for a model.
pub(super) async fn package_bytes(primary: &PrimaryState, model_id: &str) -> Option<u64> {
    primary
        .model_library
        .get_model(model_id)
        .await
        .ok()
        .flatten()
        .and_then(|model| {
            model
                .metadata
                .get("size_bytes")
                .and_then(serde_json::Value::as_u64)
        })
        .filter(|bytes| *bytes > 0)
}

/// KV cache bytes one token of context adds, from a GGUF's attention shape at
/// llama.cpp's default F16 cache, and whether that is only an upper bound.
/// `None` for other formats or an unreadable header, which leaves context
/// memory out of the estimate.
pub(super) async fn kv_bytes_per_token(model_path: Option<&Path>) -> Option<(u64, bool)> {
    let path = model_path?.to_path_buf();
    if ExecutableArtifactFormat::from_path(&path) != Some(ExecutableArtifactFormat::Gguf) {
        return None;
    }
    tokio::task::spawn_blocking(move || crate::model_library::gguf_tensor_placement(&path).ok())
        .await
        .ok()
        .flatten()
        .map(|facts| {
            (
                facts
                    .kv_elements_per_token
                    .saturating_mul(KV_CACHE_ELEMENT_BYTES),
                // A sliding-window model keeps only the window in most
                // blocks, so the full-context count overstates its cache.
                facts.sliding_window.is_some(),
            )
        })
        .filter(|(bytes, _)| *bytes > 0)
}

/// The memory facts of one model, sampled now.
pub(super) async fn slot_memory_facts(
    primary: &PrimaryState,
    model_id: &str,
    model_path: Option<&Path>,
) -> SlotMemoryFacts {
    let kv = kv_bytes_per_token(model_path).await;
    SlotMemoryFacts {
        weights_bytes: package_bytes(primary, model_id).await,
        kv_bytes_per_token: kv.map(|(bytes, _)| bytes),
        kv_overstated: kv.is_some_and(|(_, overstated)| overstated),
        memory: sample_free_memory(primary).await,
    }
}

/// The slots a dedicated llama.cpp run that sets none gets: the same
/// memory-aware default run options show for the same sample.
pub(super) async fn dedicated_default_slots(
    primary: &PrimaryState,
    model_id: &str,
    model_path: &Path,
    context: Option<u32>,
    device_mode: RuntimeDeviceMode,
) -> u32 {
    // Without a context the slots share the engine's cache and the default
    // needs no memory facts.
    let memory = if context.is_some() {
        slot_memory_facts(primary, model_id, Some(model_path)).await
    } else {
        SlotMemoryFacts {
            weights_bytes: None,
            kv_bytes_per_token: None,
            kv_overstated: false,
            memory: FreeMemoryObservation {
                ram_free_bytes: None,
                ram_total_bytes: None,
                vram_free_bytes: None,
                vram_total_bytes: None,
            },
        }
    };
    plan_slots(
        SlotRuntime::LlamaCppDedicated,
        SlotRequest {
            requested: None,
            preset: None,
            context,
            device_mode,
            inherited: None,
        },
        &memory,
    )
    .default_slots
}
