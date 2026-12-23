//! How many requests each served model's runtime takes at once.

use crate::models::{
    RequestCapacitySource, RuntimeProfileConfig, ServedModelStatus, ServedRequestCapacity,
};
use crate::providers::ProviderServingAdapterKind;
use crate::serving::parallel_requests::SlotRuntime;
use crate::serving::request_capacity::read_live_slots;
use crate::{PumasApi, Result};

impl PumasApi {
    /// The request capacity of each served model: the slots its runtime
    /// reports at `/slots` (llama.cpp and Basalt processes Pumas runs), else
    /// the slots Pumas launched it with, else 1 for a runtime that serves one
    /// request at a time by design, else unknown. A runtime that does not
    /// answer is reported from its launch; nothing here marks it unavailable.
    pub async fn served_request_capacity(
        &self,
        served: &[ServedModelStatus],
    ) -> Result<Vec<ServedRequestCapacity>> {
        self.try_primary()?;
        let primary = self.primary();
        let profiles = self
            .get_runtime_profiles_snapshot()
            .await?
            .snapshot
            .profiles;
        let registry = primary.serving_service.provider_registry();
        let reads = served.iter().map(|model| {
            let profile = profiles
                .iter()
                .find(|profile| profile.profile_id == model.profile_id);
            let adapter = registry
                .get(model.provider)
                .map(|behavior| behavior.serving_adapter_kind);
            let launched = primary
                .runtime_profile_service
                .process_owner
                .launched_slots(&model.profile_id)
                .ok()
                .flatten();
            capacity_of(model, profile, adapter, launched)
        });
        Ok(futures::future::join_all(reads).await)
    }
}

async fn capacity_of(
    model: &ServedModelStatus,
    profile: Option<&RuntimeProfileConfig>,
    adapter: Option<ProviderServingAdapterKind>,
    launched: Option<(Option<u32>, crate::models::RuntimeEndpointUrl)>,
) -> ServedRequestCapacity {
    let mut capacity = ServedRequestCapacity {
        model_id: model.model_id.clone(),
        profile_id: model.profile_id.clone(),
        model_alias: model.model_alias.clone(),
        slots: None,
        busy: None,
        context_per_request: None,
        source: RequestCapacitySource::Unknown,
    };
    if adapter == Some(ProviderServingAdapterKind::TorchRuntime) {
        // The sidecar holds one lock per device for each generation.
        capacity.slots = Some(1);
        capacity.source = RequestCapacitySource::RuntimeDesign;
        return capacity;
    }
    let runtime = profile
        .zip(adapter)
        .and_then(|(profile, adapter)| SlotRuntime::of_profile(profile, adapter));
    let (Some(runtime), Some((slots, endpoint))) = (runtime, launched) else {
        return capacity;
    };
    if matches!(
        runtime,
        SlotRuntime::LlamaCppDedicated | SlotRuntime::Basalt
    ) {
        if let Some(live) = read_live_slots(&endpoint).await {
            capacity.slots = Some(live.slots);
            capacity.busy = Some(live.busy);
            capacity.source = RequestCapacitySource::Runtime;
            // Basalt's slots each keep the whole context Pumas gave them.
            if runtime == SlotRuntime::Basalt {
                capacity.context_per_request = live.context_per_request;
            }
        }
    }
    if capacity.source == RequestCapacitySource::Unknown {
        capacity.slots = slots;
        if slots.is_some() {
            capacity.source = RequestCapacitySource::Launch;
        }
    }
    // A dedicated llama.cpp run's set context is each request's own. Without
    // one its slots share a unified cache, and `/slots` lists that whole
    // cache as every slot's `n_ctx`, which no single request is promised;
    // the router and Ollama size a model's context themselves.
    if runtime == SlotRuntime::LlamaCppDedicated {
        capacity.context_per_request = model.context_size;
    }
    capacity
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        RuntimeDeviceMode, RuntimeEndpointUrl, RuntimeManagementMode, RuntimeProfileId,
        RuntimeProviderId, RuntimeProviderMode, ServedModelLoadState,
    };

    fn served(provider: RuntimeProviderId, context: Option<u32>) -> ServedModelStatus {
        ServedModelStatus {
            model_id: "llm/qwen".into(),
            model_alias: Some("qwen".into()),
            provider,
            profile_id: RuntimeProfileId::parse("p").unwrap(),
            load_state: ServedModelLoadState::Loaded,
            device_mode: RuntimeDeviceMode::Gpu,
            device_id: None,
            gpu_layers: None,
            tensor_split: None,
            context_size: context,
            keep_loaded: true,
            endpoint_url: None,
            memory_bytes: None,
            loaded_at: None,
            last_error: None,
            tool_calls: None,
            reasoning: None,
        }
    }

    fn profile(provider: RuntimeProviderId, mode: RuntimeProviderMode) -> RuntimeProfileConfig {
        let mut profile = RuntimeProfileConfig::default_ollama();
        profile.provider = provider;
        profile.provider_mode = mode;
        profile.management_mode = RuntimeManagementMode::Managed;
        profile
    }

    /// Nothing listens here, so a live read fails and the launch is reported.
    fn closed_endpoint() -> RuntimeEndpointUrl {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap()
    }

    #[tokio::test]
    async fn a_silent_runtime_is_reported_from_its_launch() {
        let profile = profile(
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderMode::LlamaCppDedicated,
        );
        let capacity = capacity_of(
            &served(RuntimeProviderId::LlamaCpp, Some(8192)),
            Some(&profile),
            Some(ProviderServingAdapterKind::LlamaCppRuntime),
            Some((Some(3), closed_endpoint())),
        )
        .await;
        assert_eq!(capacity.slots, Some(3));
        assert_eq!(capacity.busy, None);
        assert_eq!(capacity.context_per_request, Some(8192));
        assert_eq!(capacity.source, RequestCapacitySource::Launch);
    }

    /// A fake runtime answering `/slots` once with `body`.
    async fn fake_slots(body: &'static str) -> RuntimeEndpointUrl {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 1024];
            let _ = socket.read(&mut request).await.unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap()
    }

    /// Slots sharing a unified cache each list the whole cache as `n_ctx`;
    /// that is not reported as a per-request context.
    #[tokio::test]
    async fn shared_slots_report_live_counts_but_no_per_request_context() {
        let profile = profile(
            RuntimeProviderId::LlamaCpp,
            RuntimeProviderMode::LlamaCppDedicated,
        );
        let endpoint = fake_slots(
            r#"[{"id":0,"n_ctx":32768,"is_processing":true},{"id":1,"n_ctx":32768,"is_processing":true},{"id":2,"n_ctx":32768,"is_processing":false},{"id":3,"n_ctx":32768,"is_processing":false}]"#,
        )
        .await;
        let capacity = capacity_of(
            &served(RuntimeProviderId::LlamaCpp, None),
            Some(&profile),
            Some(ProviderServingAdapterKind::LlamaCppRuntime),
            Some((Some(4), endpoint)),
        )
        .await;
        assert_eq!(
            (capacity.slots, capacity.busy, capacity.source),
            (Some(4), Some(2), RequestCapacitySource::Runtime)
        );
        assert_eq!(capacity.context_per_request, None);
    }

    #[tokio::test]
    async fn torch_serves_one_at_a_time_and_external_runtimes_are_unknown() {
        let torch = capacity_of(
            &served(RuntimeProviderId::Torch, None),
            None,
            Some(ProviderServingAdapterKind::TorchRuntime),
            None,
        )
        .await;
        assert_eq!(
            (torch.slots, torch.source),
            (Some(1), RequestCapacitySource::RuntimeDesign)
        );
        let mut external = profile(RuntimeProviderId::Ollama, RuntimeProviderMode::OllamaServe);
        external.management_mode = RuntimeManagementMode::External;
        let ollama = capacity_of(
            &served(RuntimeProviderId::Ollama, None),
            Some(&external),
            Some(ProviderServingAdapterKind::OllamaProviderApi),
            None,
        )
        .await;
        assert_eq!(
            (ollama.slots, ollama.source),
            (None, RequestCapacitySource::Unknown)
        );
    }

    #[tokio::test]
    async fn managed_ollama_reports_the_slots_it_was_started_with() {
        let ollama = capacity_of(
            &served(RuntimeProviderId::Ollama, Some(4096)),
            Some(&profile(
                RuntimeProviderId::Ollama,
                RuntimeProviderMode::OllamaServe,
            )),
            Some(ProviderServingAdapterKind::OllamaProviderApi),
            Some((Some(2), closed_endpoint())),
        )
        .await;
        assert_eq!(
            (ollama.slots, ollama.source, ollama.context_per_request),
            (Some(2), RequestCapacitySource::Launch, None)
        );
    }
}
