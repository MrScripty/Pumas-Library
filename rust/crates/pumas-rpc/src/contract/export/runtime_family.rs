//! Declarations and producer fixtures for system status, runtime profiles,
//! serving, model operations, generated artifacts, Ollama, plugins and
//! runtime versions.

use super::super::generated_artifacts::{
    ArtifactDeleted, ArtifactListing, ArtifactRecord, ArtifactRefusal, ArtifactRefusalCode,
    DeleteGeneratedArtifactReply, Eviction, EvictionReason, GeneratedArtifactsReply, LimitSource,
    RetentionView,
};
use super::super::model_operations::{
    ArtifactRef, Availability, AvailabilityReason, CapabilitiesResponse, Capability,
    CapabilityDescriptor, ChoiceOptionName, DecisionAnswer, ErrorCode, ErrorResponse, FinishReason,
    ImageRole, InputFormat, KeptArea, KeptAreaState, Modality, ModalitySet, ModelCapabilitiesReply,
    ModelLicense, ModelOperationReply, OperationError, OperationResponse, OperationResult,
    OptionBound, OptionChoices, OptionName, OutputFormat, Rejection, RelevanceScore,
    RemoteModelStatus, SemanticTask, UnavailableModality, CONTRACT_VERSION, MAX_BYTES,
    MAX_EVENT_BYTES,
};
use super::super::{
    AccessGrant, AccessGrantOutcome, AccessPolicyOutcome, AccessPrincipal, AccessSettingsOutcome,
    BudgetsOutcome, CertificateSource, CheckAccessOutcome, ClearUsageOutcome, Encryption,
    EndpointKeyOutcome, LauncherVersionOutcome, LoadedModel, LoadingModel,
    LocalOllamaRemovalOutcome, LocalOllamaVersionsRemovedOutcome, ModelChange, ModelChangeKind,
    ModelLease, ModelRun, NetworkAddress, NetworkCertificate, NetworkEndpointOutcome,
    NetworkEndpointSettings, NetworkEndpointStatus, NetworkExample, NetworkFirewallAdvice,
    OperationStatusOutcome, PluginsOutcome, Protection, ProviderQueue, Reach, RemoteCatalogOutcome,
    RemoteProviderOutcome, RemoteProvidersOutcome, RequestPriority, RequestSchedulerOutcome,
    RequestSchedulerSettings, RequestSchedulerState, RuntimeProfileStopOutcome, SchedulerQueue,
    UnloadingModel, UsageReportOutcome, UsageSettingsOutcome, WaitingRequest,
};
use pumas_library::access::{
    DenialCode, EndpointKeyRecord, ExecutionLocation, ModelRef, ModelSelector, OperationName,
    Principal, OWNER_LOCAL_GRANT,
};
use pumas_library::launcher::{LauncherUpdater, UpdateCheckResult};
use pumas_library::models::{
    CommitInfo, DiskSpaceResponse, FailedUnload, LaunchResponse, ModelServeError,
    ModelServeErrorCode, ModelServeValidationResponse, ModelServingConfig, ParserChoiceSource,
    ParserUnavailableReason, ReleaseSize, RuntimeDeviceMode, RuntimeEndpointUrl,
    RuntimeManagementMode, RuntimePort, RuntimeProfileConfig, RuntimeProfileId,
    RuntimeProfileMutationResponse, RuntimeProviderId, RuntimeProviderMode, ServeModelRequest,
    ServeModelResponse, ServedModelStatus, ServedOutputParsing, ServingStatusSnapshot,
    UnloadInProgress, UnserveModelResponse,
};
use pumas_library::plugins::{ApiEndpoint, PanelSection};
use pumas_library::remote_providers::pricing::PriceOrigin;
use pumas_library::remote_providers::{ProviderState, RemoteCatalogView, RemoteProviderView};
use pumas_library::usage::{
    AskedFor, Budget, BudgetLimit, BudgetPeriod, BudgetStatus, CostSource, CostTotal, Outcome,
    OverrunTotal, ReservedTotal, UsageReport, UsageReportRow, UsageSettings, UsageTotals,
    UsageUnit,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Declarations with a free-form JSON value, which carry `DesktopJsonValue`.
pub(super) fn uses_desktop_json_value(name: &str) -> bool {
    matches!(
        name,
        "PluginsOutcome" | "GeneratedArtifactsReply" | "RunModelOperationParams"
    )
}

/// Wire refinements of these declarations: free-form JSON is JSON (bounded
/// numbers), and envelopes whose producer always succeeds say so.
pub(super) fn refine(name: &str, schema: &mut Value) {
    let json = || serde_json::json!({"$ref": "#/definitions/DesktopJsonValue"});
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if name == "OperationStatusOutcome" {
        object.insert("pumasMutation".into(), true.into());
    }
    if name == "ModalityInput" {
        for variant in object
            .get_mut("oneOf")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(state) = variant.pointer_mut("/properties/state") {
                *state = json();
            }
        }
    }
    let Some(properties) = object.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let free_form: &[&str] = match name {
        "ApiEndpoint" => &["bodyTemplate"],
        "PanelSection" => &["config"],
        "ArtifactRecord" => &["facts"],
        "DecisionQuestion" => &["instructions", "criteria"],
        _ => &[],
    };
    for field in free_form {
        if let Some(property) = properties.get_mut(*field) {
            *property = json();
        }
    }
    if matches!(
        name,
        "LocalOllamaRemovalOutcome" | "LocalOllamaVersionsRemovedOutcome" | "PluginsOutcome"
    ) {
        properties["success"]["const"] = true.into();
    }
    if name == "ArtifactDeleted" {
        properties["deleted"]["const"] = true.into();
    }
}

/// A request declaration describes what Rust deserializes: a field with a
/// default is optional. A reply declaration describes what Rust serializes:
/// the same field is always present. The generated TypeScript has one
/// namespace, so a request-side definition whose shape differs from the
/// reply-side definition of the same name is renamed `<Name>Input`.
pub(super) fn separate_request_definitions(schemas: &mut serde_json::Map<String, Value>) {
    let mut replies = BTreeMap::new();
    for (name, schema) in schemas.iter() {
        if name.ends_with("Params") {
            continue;
        }
        for (definition, value) in schema
            .get("definitions")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            replies.insert(definition.clone(), value.clone());
        }
        let mut root = schema.clone();
        if let Some(root) = root.as_object_mut() {
            for key in ["$schema", "title", "definitions"] {
                root.remove(key);
            }
        }
        replies.insert(name.clone(), root);
    }
    for (name, schema) in schemas.iter_mut() {
        if !name.ends_with("Params") {
            continue;
        }
        // Renaming one definition changes the references of those that
        // contain it, so repeat until no request definition differs.
        let mut renamed = BTreeSet::new();
        loop {
            let differing: Vec<String> = schema
                .get("definitions")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter(|(definition, value)| {
                    !renamed.contains(*definition)
                        && replies
                            .get(*definition)
                            .is_some_and(|reply| reply != *value)
                })
                .map(|(definition, _)| definition.clone())
                .collect();
            if differing.is_empty() {
                break;
            }
            let definitions = schema["definitions"]
                .as_object_mut()
                .expect("request definitions");
            for definition in &differing {
                let value = definitions.remove(definition).expect("listed definition");
                definitions.insert(format!("{definition}Input"), value);
            }
            rename_references(schema, &differing);
            renamed.extend(
                differing
                    .iter()
                    .map(|definition| format!("{definition}Input")),
            );
        }
    }
}

fn rename_references(value: &mut Value, renamed: &[String]) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref") {
                if let Some(name) = reference.strip_prefix("#/definitions/") {
                    if renamed.iter().any(|definition| definition == name) {
                        *reference = format!("#/definitions/{name}Input");
                    }
                }
            }
            for child in object.values_mut() {
                rename_references(child, renamed);
            }
        }
        Value::Array(values) => {
            for child in values {
                rename_references(child, renamed);
            }
        }
        _ => {}
    }
}

/// A managed llama.cpp profile with its address.
pub(super) fn profile_fixture(id: &str) -> anyhow::Result<RuntimeProfileConfig> {
    let mut profile = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse(id).map_err(anyhow::Error::msg)?,
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        "llama.cpp",
    );
    profile.endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:18080").ok();
    profile.port = RuntimePort::parse(18080).ok();
    Ok(profile)
}

/// What an install that used local Ollama is told, from the core's types.
fn local_ollama_removal_fixture() -> anyhow::Result<LocalOllamaRemovalOutcome> {
    use pumas_library::local_ollama::{
        LocalOllamaFiles, LocalOllamaProcess, LocalOllamaRemoval, OllamaProposalState,
        OllamaServingProposal, RetiredOllamaProfile, REMOVED_REASON,
    };
    let profile_id = RuntimeProfileId::parse("ollama-default").map_err(anyhow::Error::msg)?;
    let proposal = |model: &str, state, reason: Option<&str>, profile| OllamaServingProposal {
        model_id: format!("llm/example/{model}"),
        model_name: model.into(),
        ollama_profile_id: Some(profile_id.clone()),
        model_alias: model.into(),
        state,
        reason: reason.map(str::to_string),
        creates_profile: Option::is_some(&profile),
        llama_cpp_profile: profile,
        runnable_engines: vec!["llama.cpp".into()],
    };
    Ok(LocalOllamaRemovalOutcome::new(LocalOllamaRemoval {
        was_used: true,
        acknowledged: false,
        reason: REMOVED_REASON.into(),
        profiles: vec![RetiredOllamaProfile {
            profile_id: profile_id.clone(),
            name: "Ollama Default".into(),
            management_mode: RuntimeManagementMode::Managed,
            endpoint_url: RuntimeEndpointUrl::parse("http://127.0.0.1:11434").ok(),
        }],
        proposals: vec![
            proposal(
                "model",
                OllamaProposalState::Ready,
                None,
                Some(profile_fixture("llama-cpp-from-ollama-default")?),
            ),
            proposal(
                "refused",
                OllamaProposalState::Unavailable,
                Some("This model is not in the library now."),
                None,
            ),
        ],
        installed_versions: Some(LocalOllamaFiles {
            path: "/fixture/ollama-versions".into(),
            bytes: 4_000_000_000,
            versions: vec!["v0.13.0".into()],
        }),
        model_store: Some(LocalOllamaFiles {
            path: "/fixture/.ollama/models".into(),
            bytes: 9_000_000_000,
            versions: Vec::new(),
        }),
        processes: vec![LocalOllamaProcess {
            pid: Some(4242),
            stopped: true,
            reason: None,
        }],
    }))
}

/// One reply of each method that says or changes what local Ollama left.
fn local_ollama_fixtures() -> anyhow::Result<Value> {
    Ok(serde_json::json!({
        "removal": local_ollama_removal_fixture()?,
        "versions_removed": LocalOllamaVersionsRemovedOutcome::new(4_000_000_000),
    }))
}

/// A price with every field.
fn pricing_fixture() -> Value {
    let at = "2026-12-01T00:00:00Z";
    let price = serde_json::json!({
        "unit": "input_token", "per": 1_000_000, "amount": "0.25",
        "condition": {
            "description": "fixture", "tier": "batch", "modalities": ["text"],
            "cache_ttl_seconds": 300, "prompt_tokens_up_to": 2000, "prompt_tokens_over": 1000,
            "valid_from": "2026-12-01", "valid_through": "2026-12-31",
            "utc_window": {"start": "01:00", "end": "02:00", "days": ["1"]},
        },
        "old": {"observed_at": at, "reason": "fixture"},
    });
    serde_json::json!({
        "source": "price_list", "source_url": "https://example.com/pricing", "currency": "USD",
        "observed_at": at, "prices": [price], "unread": ["fixture"], "stale_reason": "fixture",
    })
}

/// A cloud provider and its catalog with every field present. The names and
/// amounts are invented.
fn remote_provider_fixtures() -> anyhow::Result<Value> {
    let at = "2026-12-01T00:00:00Z";
    let status = serde_json::json!({
        "state": "rate_limited", "reason": "fixture", "retry_at": at, "observed_at": at,
    });
    let failure = serde_json::json!({"reason": "fixture", "at": at});
    let provider: RemoteProviderView = serde_json::from_value(serde_json::json!({
        "id": "fixture", "display_name": "Fixture", "description": "A fixture",
        "image": "fixture.svg", "image_dark": "fixture-dark.svg", "image_credit": "fixture",
        "enabled": true,
        "notice": {
            "version": "1", "lines": ["fixture"], "terms_url": "https://example.com/terms",
            "privacy_policy_url": "https://example.com/privacy", "accepted": true,
            "accepted_at": at,
        },
        "credential": {
            "source": "saved", "reason": "fixture", "env": "FIXTURE_API_KEY",
            "saved_for": "https://example.com",
            "store_unavailable_reason": "fixture",
        },
        "keys_url": "https://example.com/keys",
        "base_url": "https://gateway.example.com", "default_base_url": "https://example.com",
        "base_url_editable": true, "status": status, "refreshing": true, "model_count": 1,
        "priced_model_count": 1, "catalog_observed_at": at, "catalog_failure": failure,
        "currency": "USD", "price_source": "price_list",
        "price_source_url": "https://example.com/pricing", "pricing_failure": failure, "refresh_interval_seconds": 60,
        "default_refresh_interval_seconds": 3600,
        "data_controls": [{
            "id": "fixture", "label": "Fixture", "help": "fixture",
            "options": [{"id": "on", "label": "On"}], "selected": "on",
        }],
        "unavailable_reason": "fixture",
    }))?;
    let pricing = pricing_fixture();
    let price = &pricing["prices"][0];
    let catalog: RemoteCatalogView = serde_json::from_value(serde_json::json!({
        "provider": "fixture", "status": status, "observed_at": at,
        "source": "https://example.com/v1/models",
        "models": [{
            "id": "fixture:one", "provider_model_id": "one", "name": "One", "created": 1,
            "context_length": 1000, "max_output_tokens": 100, "input_modalities": ["text"],
            "output_modalities": ["text"], "category": "text",
            "capabilities": ["chat_generation"], "lifecycle": "active",
            "expires_at": at, "model_family": "example/one", "weights_repo": "example/one",
            "alias_target": "one-1", "thinking_optional": true, "absent": ["name"], "unread": ["file"], "pricing": pricing,
            "pricing_reason": "fixture",
            "headline_price": {"input": price, "output": price, "other": price, "varies": true},
            "free": true,
            "owner_price": {"mode": "fallback", "prices": [price], "entered_at": at},
            "provider_pricing": pricing,
        }],
    }))?;
    let refused = || String::from("fixture");
    Ok(serde_json::json!({
        "providers": RemoteProvidersOutcome::new(vec![provider.clone()]),
        "provider": RemoteProviderOutcome::from(Ok(provider)),
        "provider_refused": RemoteProviderOutcome::from(Err(refused())),
        "catalog": RemoteCatalogOutcome::from(Ok(catalog)),
        "catalog_refused": RemoteCatalogOutcome::from(Err(refused())),
    }))
}

/// Replies built by the production types and constructors, with optional
/// fields populated, and requests serialized from the types Rust reads.
pub(super) fn fixtures() -> anyhow::Result<Value> {
    let root = tempfile::TempDir::new()?;
    let profile = profile_fixture("llama-cpp-default")?;
    let profile_id = profile.profile_id.clone();
    let mut serving: ServingStatusSnapshot = serde_json::from_value(
        super::pull_snapshot_fixtures()?["serving_status"]["snapshot"].take(),
    )?;
    serving.unloads = vec![UnloadInProgress {
        model_id: "llm/example/model".into(),
        profile_id: profile_id.clone(),
        started_at: "2026-12-31T00:00:00Z".into(),
        waits_for: 1,
        also_stops: vec!["llm/example/other".into()],
        forced: false,
    }];
    serving.failed_unloads = vec![FailedUnload {
        model_id: "llm/example/stayed".into(),
        profile_id: profile_id.clone(),
        failed_at: "2026-12-31T00:00:00Z".into(),
        reason: "the runtime does not react".into(),
        force_also_stops: vec!["llm/example/other".into()],
    }];
    let served: ServedModelStatus = serving
        .served_models
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("the serving fixture has a served model"))?;
    let serve_error =
        ModelServeError::non_critical(ModelServeErrorCode::InsufficientMemory, "fixture")
            .for_model("llm/example/model")
            .for_profile(profile_id.clone())
            .for_provider(RuntimeProviderId::LlamaCpp);
    let serve_request = ServeModelRequest {
        model_id: "llm/example/model".into(),
        config: ModelServingConfig {
            provider: RuntimeProviderId::LlamaCpp,
            profile_id: profile_id.clone(),
            device_mode: RuntimeDeviceMode::Gpu,
            device_id: Some("cuda:0".into()),
            gpu_layers: Some(-1),
            tensor_split: Some(vec![0.5, 0.5]),
            cpu_moe_layers: Some(12),
            context_size: Some(8192),
            parallel_requests: None,
            keep_loaded: true,
            model_alias: Some("example".into()),
        },
    };
    let mut validation = ModelServeValidationResponse::from_errors(vec![serve_error.clone()]);
    validation.warnings.push(serve_error.clone());
    let mut serve_failed = ServeModelResponse::non_critical_failure(serve_error.clone());
    serve_failed.snapshot = Some(serving.clone());

    let shipped_plugins = crate::plugins::registry().enabled_plugin_configs();
    if shipped_plugins.is_empty() {
        anyhow::bail!("The shipped plugin manifests did not load");
    }
    let mut every_field = shipped_plugins[0].clone();
    every_field.api.insert(
        "listModels".into(),
        ApiEndpoint {
            method: "POST".into(),
            endpoint: "/api/tags".into(),
            body_template: Some(serde_json::json!({"name": "{{model}}", "stream": false})),
            response_mapping: [("models".to_string(), "$.models".to_string())].into(),
            polling_interval_ms: Some(5000),
        },
    );
    every_field.panel_layout.push(PanelSection {
        section_type: "connection_info".into(),
        config: Some(serde_json::json!({"columns": 2, "labels": ["a", null]})),
    });

    let record = ArtifactRecord {
        id: "0123456789abcdef0123456789abcdef".into(),
        media_type: "model/gltf-binary".into(),
        bytes: 2048,
        sha256: "a".repeat(64),
        file: "mesh.glb".into(),
        created_unix: 1_764_000_000,
        facts: serde_json::json!({"capability": "mesh_generation", "seed": 7, "nested": [1.5, null]}),
        principal: None,
    };
    let artifact = ArtifactRef {
        id: record.id.clone(),
        media_type: record.media_type.clone(),
        bytes: record.bytes,
        sha256: record.sha256.clone(),
    };
    let not_found = ArtifactRefusal::new(
        ArtifactRefusalCode::ArtifactNotFound,
        "no generated artifact has id 0123456789abcdef0123456789abcdef",
    );

    let completed = |result| {
        serde_json::to_value(ModelOperationReply::Completed(OperationResponse {
            contract_version: CONTRACT_VERSION,
            request_id: "fixture-request".into(),
            result,
        }))
    };
    let failed = |request_id: Option<String>, rejection: Rejection, admitted| ErrorResponse {
        contract_version: CONTRACT_VERSION,
        request_id,
        error: OperationError::new(rejection, admitted),
    };
    let descriptor = CapabilityDescriptor {
        capability: Capability::MeshGeneration,
        semantic_task: SemanticTask::ImageTo3d,
        input_formats: vec![InputFormat::PngBase64, InputFormat::Prompt],
        output_formats: vec![OutputFormat::MeshArtifact],
        input_modalities: vec![Modality::Image],
        output_modalities: vec![Modality::Mesh],
        streaming: true,
        availability: Availability::unavailable(AvailabilityReason::RuntimeUnavailable),
        option_bounds: vec![OptionBound {
            option: OptionName::Resolution,
            minimum: 512.0,
            maximum: 1536.0,
            multiple_of: Some(512.0),
            offset: Some(0.0),
            default: Some(1024.0),
        }],
        voices: vec!["narrator".into()],
        option_choices: vec![OptionChoices {
            option: ChoiceOptionName::TextureFormat,
            values: vec!["webp".into(), "png".into()],
            default: Some("webp".into()),
        }],
        image_roles: vec![ImageRole::Mask],
    };
    let capabilities = CapabilitiesResponse {
        supported_contract_versions: vec![CONTRACT_VERSION],
        model: "example".into(),
        profile: profile_id.as_str().into(),
        max_request_bytes: MAX_BYTES,
        max_response_bytes: MAX_BYTES,
        max_stream_event_bytes: MAX_EVENT_BYTES,
        context_tokens: Some(8192),
        license: Some(ModelLicense {
            declared: "other".into(),
            license_file: Some("LICENSE".into()),
            model_card_file: Some("README.md".into()),
        }),
        modalities: ModalitySet {
            input: vec![Modality::Image, Modality::Text],
            output: vec![Modality::Mesh],
            unavailable: vec![UnavailableModality {
                modality: Modality::Audio,
                reason: "the runtime has no audio encoder".into(),
            }],
        },
        capabilities: vec![descriptor],
        tool_calls: Some(ServedOutputParsing::selected(
            "hermes",
            ParserChoiceSource::Model,
        )),
        reasoning: Some(ServedOutputParsing::unavailable(
            ParserUnavailableReason::NoMatchingRule,
            "the model's chat template (tokenizer_config.json) and config.json (model_type \"example\") match none of the plugin's reasoning parser rules",
        )),
        execution_location: ExecutionLocation::Remote,
        remote: Some(RemoteModelStatus {
            provider_name: "Fixture".into(),
            provider_model_id: "one".into(),
            state: ProviderState::RateLimited,
            state_reason: Some("fixture".into()),
            retry_at: Some("2026-12-01T00:00:00Z".into()),
            lifecycle: Some("active".into()),
            model_family: Some("example/one".into()),
            weights_repo: Some("example/one".into()),
            capabilities_stated: true,
            observed_at: "2026-12-01T00:00:00Z".into(),
            source: "https://example.com/v1/models".into(),
        }),
        pricing: Some(serde_json::from_value(pricing_fixture())?),
        pricing_reason: Some("fixture".into()),
        data_controls: [("fixture".to_owned(), "on".to_owned())].into(),
    };

    let mut fixtures = serde_json::json!({
        "disk_space": DiskSpaceResponse {
            success: true,
            error: Some("fixture".into()),
            total: 1_000_000_000_000,
            used: 400_000_000_000,
            free: 600_000_000_000,
            percent: 40.0,
        },
        "launcher_version": serde_json::to_value(LauncherVersionOutcome::decode(
            LauncherUpdater::new(root.path()).get_version_info(),
        )?)?,
        "launcher_update_check": UpdateCheckResult {
            has_update: true,
            current_commit: "abc1234".into(),
            latest_commit: "def5678".into(),
            commits_behind: 2,
            commits: vec![CommitInfo {
                hash: "def5678".into(),
                message: "fix: something".into(),
                author: "Fixture".into(),
                date: "2026-12-01T00:00:00Z".into(),
            }],
            branch: "main".into(),
            current_version: "0.8.2".into(),
            latest_version: Some("0.9.0".into()),
            release_name: Some("Pumas 0.9.0".into()),
            release_url: Some("https://github.com/example/releases/0.9.0".into()),
            download_url: Some("https://github.com/example/releases/0.9.0/pumas.AppImage".into()),
            published_at: Some("2026-12-01T00:00:00Z".into()),
            error: Some("fixture".into()),
        },
        "plugins": serde_json::to_value(PluginsOutcome::new(shipped_plugins))?,
        "plugins_every_field": serde_json::to_value(PluginsOutcome::new(vec![every_field]))?,
        "connectors": serde_json::to_value(super::super::ConnectorsOutcome::from_registry(
            &crate::plugins::registry()
        ))?,
        "operation_status_success": serde_json::to_value(OperationStatusOutcome::success())?,
        "operation_status_failed": serde_json::to_value(OperationStatusOutcome::failed())?,
        "operation_status_failed_because": serde_json::to_value(
            OperationStatusOutcome::failed_because("No active version set"),
        )?,
        "runtime_profile_mutation": RuntimeProfileMutationResponse::success(Some(profile_id.clone())),
        "runtime_profile_mutation_failed": RuntimeProfileMutationResponse {
            success: false,
            error: Some("fixture".into()),
            profile_id: Some(profile_id.clone()),
            snapshot_required: false,
        },
        "runtime_profile_launch": LaunchResponse {
            success: true,
            error: None,
            log_path: Some("/fixture/logs/llama-cpp.log".into()),
            ready: Some(true),
        },
        "runtime_profile_launch_refused": LaunchResponse {
            success: false,
            error: Some("Runtime profile not found: missing".into()),
            log_path: None,
            ready: Some(false),
        },
        "runtime_profile_stopped": serde_json::to_value(RuntimeProfileStopOutcome { success: true })?,
        "runtime_profile_not_stopped": serde_json::to_value(RuntimeProfileStopOutcome { success: false })?,
        "serving_validation": validation,
        "serving_validation_valid": ModelServeValidationResponse::from_errors(vec![]),
        "serve_model": ServeModelResponse {
            success: true,
            error: Some("fixture".into()),
            loaded: true,
            loaded_models_unchanged: false,
            status: Some(served),
            load_error: Some(serve_error),
            snapshot: Some(serving.clone()),
        },
        "serve_model_failed": serve_failed,
        "unserve_model": UnserveModelResponse {
            success: true,
            error: Some("The owned runtime profile could not be stopped".into()),
            unloaded: true,
            force_also_stops: vec!["llm/example/other".into()],
            snapshot: Some(serving),
        },
        "model_operation_replies": [
            completed(OperationResult::Text { text: "hello".into(), finish_reason: FinishReason::Stop })?,
            completed(OperationResult::Embeddings { vectors: vec![vec![0.25, -1.5]] })?,
            completed(OperationResult::Image {
                png_base64: "AA==".into(),
                seed: Some(7),
                kept_area: Some(KeptArea {
                    state: KeptAreaState::Scaled,
                    reason: Some("fixture".into()),
                }),
            })?,
            completed(OperationResult::Decisions {
                answers: [
                    ("choice".to_string(), DecisionAnswer::Choice {
                        choice: "yes".into(),
                        probabilities: [("yes".to_string(), 0.75), ("no".to_string(), 0.25)].into(),
                        confidence: 0.5,
                    }),
                    ("score".to_string(), DecisionAnswer::Score {
                        score: 1.5,
                        legend: [("0".to_string(), "low".to_string())].into(),
                        probabilities: [("0".to_string(), 1.0)].into(),
                        confidence: 1.0,
                    }),
                    ("noul".to_string(), DecisionAnswer::Noul { noul: 0.9 }),
                ].into(),
                input_tokens: Some(12),
            })?,
            completed(OperationResult::RelevanceScores {
                results: vec![RelevanceScore { index: 1, relevance_score: 3.5 }],
                input_tokens: Some(40),
            })?,
            completed(OperationResult::Video {
                artifact: ArtifactRef { media_type: "video/mp4".into(), ..artifact.clone() },
                width: 832, height: 480, frames: 33, fps: 16, seed: 1,
            })?,
            completed(OperationResult::Mesh { artifact, vertices: 1200, faces: 2400, seed: 3 })?,
            completed(OperationResult::Audio {
                encoding: super::super::model_operations::AudioEncoding::PcmS16le,
                sample_rate_hz: 24000, channels: 1, sample_count: 2, data_base64: "AAAA".into(),
            })?,
            serde_json::to_value(ModelOperationReply::Failed(failed(
                Some("fixture-request".into()),
                Rejection::new(ErrorCode::ProviderFailure, "provider returned HTTP 500"),
                true,
            )))?,
            serde_json::to_value(ModelOperationReply::Failed(failed(
                None,
                ErrorCode::InvalidRequest.into(),
                false,
            )))?,
        ],
        "model_capabilities_replies": [
            serde_json::to_value(ModelCapabilitiesReply::Described(Box::new(capabilities)))?,
            serde_json::to_value(ModelCapabilitiesReply::Failed(failed(
                None,
                Rejection::new(ErrorCode::ModelNotFound, "no served model \"example\""),
                false,
            )))?,
        ],
        "generated_artifacts": serde_json::to_value(GeneratedArtifactsReply::Listing(ArtifactListing {
            total_bytes: record.bytes,
            artifacts: vec![record],
            retention: RetentionView {
                max_bytes: Some(10_000_000_000),
                max_bytes_source: Some(LimitSource::Default),
                max_bytes_unavailable_reason: None,
                max_age_seconds: None,
                max_age_source: None,
                max_age_unavailable_reason: Some("PUMAS_GENERATED_ARTIFACTS_MAX_AGE_SECONDS is not a number".into()),
            },
            recent_evictions: vec![Eviction {
                id: "fedcba9876543210fedcba9876543210".into(),
                media_type: "video/webm".into(),
                bytes: 9,
                created_unix: 1_000,
                evicted_unix: 1_061,
                reason: EvictionReason::Age,
            }],
        }))?,
        "generated_artifacts_refused": serde_json::to_value(GeneratedArtifactsReply::Refused(
            ArtifactRefusal::new(
                ArtifactRefusalCode::ArtifactStoreUnavailable,
                "the generated-artifact store could not be read: permission denied",
            ),
        ))?,
        "generated_artifact_deleted": serde_json::to_value(DeleteGeneratedArtifactReply::Deleted(
            ArtifactDeleted { deleted: true },
        ))?,
        "generated_artifact_not_deleted": serde_json::to_value(DeleteGeneratedArtifactReply::Refused(not_found))?,
        "release_size": ReleaseSize {
            tag: "v2.7.0".into(),
            archive_size: 1_000_000,
            dependencies_size: Some(2_500_000_000),
            total_size: 2_501_000_000,
            is_estimated: true,
        },
        "release_size_archive_only": ReleaseSize {
            tag: "v2.7.0".into(),
            archive_size: 1_000_000,
            dependencies_size: None,
            total_size: 1_000_000,
            is_estimated: true,
        },
    });
    // Outside the macro, whose depth grows with every entry. First the requests,
    // serialized from the types the handlers deserialize.
    fixtures["upsert_runtime_profile_request"] = serde_json::json!({"profile": profile});
    fixtures["set_model_runtime_route_request"] = serde_json::json!({"route": {
        "provider": "llama_cpp", "model_id": "llm/example/model",
        "profile_id": "llama-cpp-default", "auto_load": true,
    }});
    fixtures["serve_model_request"] = serde_json::json!({"request": serve_request});
    fixtures["local_ollama"] = local_ollama_fixtures()?;
    fixtures["remote"] = remote_provider_fixtures()?;
    fixtures["access"] = access_fixtures()?;
    fixtures["usage"] = usage_fixtures();
    fixtures["network_endpoint"] = network_endpoint_fixtures();
    fixtures["request_scheduler"] = request_scheduler_fixtures();
    Ok(fixtures)
}

/// The reply of the network access methods, on with everything and refused
/// with nothing chosen.
fn network_endpoint_fixtures() -> Value {
    let status = NetworkEndpointStatus {
        enabled: true,
        listening: true,
        problem: Some("fixture".into()),
        set_by_flags: false,
        settings: Some(NetworkEndpointSettings {
            interface: "eth0".into(),
            address: "192.168.1.2".into(),
            port: 9400,
            encryption: Encryption::Tls,
            host_names: vec!["desk.local".into()],
        }),
        base_url: Some("https://192.168.1.2:9400/v1".into()),
        addresses: [
            Reach::ThisComputer,
            Reach::Containers,
            Reach::LocalNetwork,
            Reach::Vpn,
            Reach::Internet,
        ]
        .map(|reach| NetworkAddress {
            interface: "eth0".into(),
            address: "192.168.1.2".into(),
            reach,
            who_can_connect: "fixture".into(),
            plain_http_refusal: Some("fixture".into()),
        })
        .into(),
        certificate: Some(NetworkCertificate {
            source: CertificateSource::Pumas,
            fingerprint_sha256: "AB:CD".into(),
            pem: "fixture".into(),
            expires_at: "2028-12-24T00:00:00+00:00".into(),
            hosts: vec!["192.168.1.2".into()],
            problem: Some("fixture".into()),
        }),
        encryption_unavailable: Some("fixture".into()),
        firewall: Some(NetworkFirewallAdvice {
            note: "fixture".into(),
            check: "fixture".into(),
        }),
        examples: vec![NetworkExample {
            title: "fixture".into(),
            command: "fixture".into(),
        }],
    };
    serde_json::json!({
        "on": NetworkEndpointOutcome { success: true, reason: None, status },
        "refused": NetworkEndpointOutcome {
            success: false,
            reason: Some("fixture".into()),
            status: NetworkEndpointStatus {
                enabled: false,
                listening: false,
                problem: None,
                set_by_flags: false,
                settings: None,
                base_url: None,
                addresses: Vec::new(),
                certificate: None,
                encryption_unavailable: None,
                firewall: None,
                examples: Vec::new(),
            },
        },
    })
}

/// The reply of the request scheduler methods, busy and as it is at first.
fn request_scheduler_fixtures() -> Value {
    let settings = RequestSchedulerSettings {
        max_wait_seconds: 600,
        places: 47,
        keep_free_gpu_bytes: 0,
        keep_free_system_bytes: 1 << 30,
        unload_all: true,
        unload_idle_seconds: Some(1_800),
        longest_lease_seconds: 900,
        may_go_ahead: 8,
        provider_limits: [("openai".to_owned(), 4)].into(),
    };
    let caller = |caller, label: Option<&str>, priority| WaitingRequest {
        priority,
        id: 7,
        caller,
        app: label.map(str::to_owned),
        group: label.map(str::to_owned),
        model_id: "llm/example/model".into(),
        profile_id: "llama-cpp-default".into(),
        waited_ms: 1_200,
        left_ms: 598_800,
        reason: "fixture".into(),
    };
    let busy = RequestSchedulerState {
        enabled: true,
        problem: Some("fixture".into()),
        settings: settings.clone(),
        most_places: 47,
        keys_that_load: vec!["0123456789abcdef".into()],
        interactive_keys: vec!["0123456789abcdef".into()],
        pinned_models: vec!["llm/example/other".into()],
        queue: SchedulerQueue {
            waiting: vec![
                caller(Principal::Owner, None, RequestPriority::Interactive),
                caller(Principal::Owner, None, RequestPriority::Normal),
                caller(
                    Principal::EndpointKey("0123456789abcdef".into()),
                    Some("fixture"),
                    RequestPriority::Background,
                ),
            ],
            loading: Some(LoadingModel {
                model_id: "llm/example/model".into(),
                profile_id: "llama-cpp-default".into(),
                elapsed_ms: 1_000,
                usual_ms: Some(20_000),
                can_be_stopped: true,
            }),
            unloading: Some(UnloadingModel {
                model_id: "llm/example/other".into(),
                profile_id: "llama-cpp-default".into(),
                elapsed_ms: 1_000,
                reason: "fixture".into(),
            }),
            loaded: [
                None,
                Some(Protection::Pinned),
                Some(Protection::StartedByOwner),
                Some(Protection::InUse),
                Some(Protection::Leased),
            ]
            .map(|kept| LoadedModel {
                model_id: "llm/example/other".into(),
                profile_id: "llama-cpp-default".into(),
                by_scheduler: true,
                requests: 2,
                idle_ms: 0,
                kept,
            })
            .into(),
            leases: vec![ModelLease {
                id: 9,
                caller: Principal::Owner,
                app: Some("fixture".into()),
                model_id: "llm/example/other".into(),
                profile_id: "llama-cpp-default".into(),
                left_ms: 60_000,
            }],
            changes: [
                ModelChangeKind::Loaded,
                ModelChangeKind::LoadFailed,
                ModelChangeKind::Unloaded,
                ModelChangeKind::UnloadFailed,
            ]
            .map(|change| ModelChange {
                at: "2026-12-29T00:00:00+00:00".into(),
                change,
                model_id: "llm/example/other".into(),
                profile_id: "llama-cpp-default".into(),
                reason: "fixture".into(),
            })
            .into(),
            providers: vec![
                ProviderQueue {
                    provider_id: "openai".into(),
                    running: 4,
                    limit: Some(4),
                    closed_ms: None,
                },
                ProviderQueue {
                    provider_id: "anthropic".into(),
                    running: 0,
                    limit: None,
                    closed_ms: Some(40_000),
                },
            ],
        },
        model_runs: vec![ModelRun {
            model_id: "llm/example/model".into(),
            profile_id: "llama-cpp-default".into(),
            provider: RuntimeProviderId::LlamaCpp,
            model_alias: Some("model".into()),
            device_mode: RuntimeDeviceMode::Auto,
            context_size: Some(8_192),
            started_at: "2026-12-29T00:00:00+00:00".into(),
            load_ms: 20_000,
        }],
    };
    let at_first = RequestSchedulerState {
        enabled: false,
        problem: None,
        settings,
        most_places: 47,
        keys_that_load: Vec::new(),
        interactive_keys: Vec::new(),
        pinned_models: Vec::new(),
        queue: SchedulerQueue::default(),
        model_runs: Vec::new(),
    };
    serde_json::json!({
        "busy": RequestSchedulerOutcome { success: true, reason: None, scheduler: busy },
        "refused": RequestSchedulerOutcome {
            success: false,
            reason: Some("fixture".into()),
            scheduler: at_first,
        },
    })
}

/// One reply of each usage ledger method.
fn usage_fixtures() -> Value {
    let amounts = |amount: &str| BTreeMap::from([("USD".to_owned(), amount.to_owned())]);
    let reserved = ReservedTotal {
        requests: 1,
        amounts: amounts("0.10"),
    };
    let totals = UsageTotals {
        requests: 4,
        outcomes: Outcome::ALL.map(|outcome| (outcome, 1)).into(),
        refusals: [("access_denied".to_owned(), 1)].into(),
        asked_for: AskedFor::ALL.map(|asked_for| (asked_for, 1)).into(),
        usage: UsageUnit::ALL.map(|unit| (unit, 1.5)).into(),
        without_usage: 1,
        cost: vec![
            CostTotal {
                unit: "USD".into(),
                source: CostSource::ProviderReported,
                prices: None,
                amount: "1.25".into(),
                requests: 2,
            },
            CostTotal {
                unit: "USD".into(),
                source: CostSource::Computed,
                prices: Some(PriceOrigin::PriceList),
                amount: "0.0125".into(),
                requests: 1,
            },
        ],
        known_cost: amounts("1.2625"),
        unknown_cost: 1,
        unsettled: Some(reserved.clone()),
        held: Some(reserved),
        overruns: Some(OverrunTotal {
            requests: 1,
            reserved: amounts("0.10"),
            charged: amounts("0.20"),
        }),
    };
    let budget = |id: &str, period, limit| BudgetStatus {
        budget: Budget {
            id: id.into(),
            provider: Some("openrouter".into()),
            principal: Some("owner".into()),
            user: None,
            period,
            limit,
            created_at: "2026-12-25T00:00:00+00:00".into(),
        },
        spent: "1.25".into(),
        reserved: "0.10".into(),
        left: "3.65".into(),
        used_fraction: 0.27,
        period_start: "2026-12-01T00:00:00+01:00".into(),
        resets_at: Some("2027-01-01T00:00:00+01:00".into()),
        unknown_cost: 0,
    };
    let dollars = BudgetLimit::Usd { amount: "5".into() };
    let budgets = [
        (BudgetPeriod::Day, BudgetLimit::Tokens { amount: 1_000 }),
        (BudgetPeriod::Week, BudgetLimit::Images { amount: 10 }),
        (BudgetPeriod::Month, dollars.clone()),
        (BudgetPeriod::RollingDays { days: 30 }, dollars),
        (BudgetPeriod::None, BudgetLimit::Requests { amount: 100 }),
    ]
    .map(|(period, limit)| budget("fixture", period, limit));
    serde_json::json!({
        "report": UsageReportOutcome {
            success: true,
            report: Some(UsageReport {
                totals: totals.clone(),
                rows: vec![UsageReportRow {
                    key: [
                        ("principal".to_owned(), Some("owner".to_owned())),
                        ("app".to_owned(), None),
                    ]
                    .into(),
                    totals,
                }],
                oldest: Some("2026-12-25T00:00:00+00:00".into()),
            }),
            settings: Some(UsageSettings { retention_days: Some(90) }),
            reason: None,
            incomplete: Some("fixture".into()),
        },
        "report_refused": UsageReportOutcome {
            success: false,
            report: None,
            settings: None,
            reason: Some("fixture".into()),
            incomplete: None,
        },
        "settings": UsageSettingsOutcome {
            success: true,
            settings: Some(UsageSettings::default()),
            reason: None,
        },
        "cleared": ClearUsageOutcome { success: true, cleared: 4, reason: None },
        "budgets": BudgetsOutcome {
            success: true,
            budgets: Some(budgets.into()),
            reason: None,
        },
        "budget_refused": BudgetsOutcome {
            success: false,
            budgets: None,
            reason: Some("fixture".into()),
        },
    })
}

/// One reply of each access policy method.
fn access_fixtures() -> anyhow::Result<Value> {
    Ok(serde_json::json!({
        "policy": access_policy_fixture()?,
        "grant_refused": AccessGrantOutcome {
            success: false,
            grant: None,
            reason: Some("fixture".into()),
        },
        "allowed": CheckAccessOutcome {
            success: true,
            allowed: true,
            grant_id: Some(OWNER_LOCAL_GRANT.into()),
            code: None,
            reason: None,
        },
        "denied": CheckAccessOutcome {
            success: true,
            allowed: false,
            grant_id: None,
            code: Some(DenialCode::ModelNotGranted),
            reason: Some("fixture".into()),
        },
        "settings": AccessSettingsOutcome {
            success: true,
            require_endpoint_key: true,
            reason: None,
        },
        "key_issued": EndpointKeyOutcome {
            success: true,
            key: Some(endpoint_key_fixture()),
            value: Some("fixture".into()),
            reason: None,
        },
    }))
}

fn endpoint_key_fixture() -> EndpointKeyRecord {
    EndpointKeyRecord {
        id: "0123456789abcdef".into(),
        label: "Laptop".into(),
        user: Some("Sam".into()),
        created_at: "2026-12-25T00:00:00Z".into(),
        rotated_at: None,
        revoked_at: None,
    }
}

/// The default policy with one key and a grant of each kind of selector.
fn access_policy_fixture() -> anyhow::Result<AccessPolicyOutcome> {
    let key = endpoint_key_fixture();
    let principal = Principal::EndpointKey(key.id.clone());
    let selectors = [
        ModelSelector::Model {
            model: ModelRef::local("llm/example/model")?,
        },
        ModelSelector::Model {
            model: ModelRef::remote("ollama-cloud", "gemma4:31b")?,
        },
        ModelSelector::Provider {
            provider: "openrouter".into(),
        },
        ModelSelector::AllLocal {},
        ModelSelector::AllRemote {},
    ];
    let operations: BTreeSet<_> = [OperationName::parse("chat")?].into();
    Ok(AccessPolicyOutcome {
        success: true,
        principals: vec![AccessPrincipal {
            principal: principal.clone(),
            name: key.label.clone(),
            shares_by_name: false,
        }],
        grants: selectors
            .into_iter()
            .enumerate()
            .map(|(index, selector)| AccessGrant {
                id: format!("grant-{index}"),
                principal: principal.clone(),
                selector,
                operations: Some(operations.clone()),
                alias: Some("model".into()),
                created_at: Some("2026-12-25T00:00:00Z".into()),
                built_in: false,
            })
            .collect(),
        keys: vec![key],
        require_endpoint_key: false,
        operations,
        unavailable_reason: Some("fixture".into()),
    })
}
