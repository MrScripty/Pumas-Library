//! An install that used local Ollama under v0.9.0 opens in this version.

use pumas_library::local_ollama::{OllamaProposalState, REMOVED_REASON};
use pumas_library::models::{
    ModelRuntimeRoute, RuntimeDeviceMode, RuntimeLifecycleState, RuntimeProfileId,
    RuntimeProviderId,
};
use pumas_library::PumasApi;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use tempfile::TempDir;

use crate::support::RegistryOverride;

const QWEN: &str = "llm/qwen/qwen-3";
const TENSORS: &str = "llm/qwen/qwen-safetensors";
const GONE: &str = "llm/gone/model";

fn write_model(root: &Path, model_id: &str, name: &str, file: &str) {
    let dir = root.join("shared-resources/models").join(model_id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), b"weights").unwrap();
    std::fs::write(
        dir.join("metadata.json"),
        serde_json::to_vec_pretty(&json!({
            "model_id": model_id,
            "family": "qwen",
            "model_type": "llm",
            "pipeline_tag": "text-generation",
            "official_name": name,
            "cleaned_name": name,
            "files": [{"name": file}]
        }))
        .unwrap(),
    )
    .unwrap();
}

/// A launcher root as v0.9.0 left it: two installed Ollama versions, the
/// default Ollama profile, one with settings of its own, an external one, and
/// three models served through them. The profile file is written as v0.9.0
/// wrote it.
fn v0_9_0_install() -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for dir in [
        "launcher-data/metadata",
        "launcher-data/cache",
        "launcher-data/logs",
        "ollama-versions/v0.12.0/lib/ollama",
        "ollama-versions/v0.13.0",
        "shared-resources/models",
    ] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(root.join("ollama-versions/v0.12.0/ollama"), [0u8; 1000]).unwrap();
    std::fs::write(
        root.join("ollama-versions/v0.12.0/lib/ollama/libggml.so"),
        [0u8; 24],
    )
    .unwrap();
    std::fs::write(root.join("ollama-versions/v0.13.0/ollama"), [0u8; 2000]).unwrap();
    std::fs::write(root.join(".active-version"), "v0.13.0").unwrap();
    write_model(root, QWEN, "Qwen 3 (Q4_K_M)", "qwen.gguf");
    write_model(root, TENSORS, "Qwen Tensors", "model.safetensors");
    let profile = |id: &str, name: &str, mode: &str, port: u16, device: Value| {
        json!({
            "profile_id": id,
            "provider": "ollama",
            "provider_mode": "ollama_serve",
            "management_mode": mode,
            "name": name,
            "enabled": true,
            "endpoint_url": format!("http://127.0.0.1:{port}/"),
            "port": port,
            "device": device,
            "scheduler": {"auto_load": true, "parallel_requests": if id == "ollama-gpu" { json!(3) } else { Value::Null }}
        })
    };
    std::fs::write(
        root.join("launcher-data/metadata/runtime-profiles.json"),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 2,
            "cursor": "runtime-profiles:9",
            "profiles": [
                profile("ollama-default", "Ollama Default", "managed", 11434, json!({"mode": "auto"})),
                profile("ollama-gpu", "Big GPU", "managed", 11500, json!({"mode": "gpu", "device_id": "1"})),
                profile("my-ollama", "My own", "external", 11600, json!({"mode": "auto"})),
            ],
            "routes": [
                {"provider": "ollama", "model_id": QWEN, "profile_id": "ollama-gpu", "auto_load": true},
                {"provider": "ollama", "model_id": TENSORS, "profile_id": "ollama-default", "auto_load": false},
                {"provider": "ollama", "model_id": GONE, "profile_id": "ollama-default", "auto_load": false},
            ],
            "default_profile_id": "ollama-default",
        }))
        .unwrap(),
    )
    .unwrap();
    temp
}

/// Every file the person owns, with its bytes.
fn owned_files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    ["ollama-versions", "shared-resources/models"]
        .into_iter()
        .map(|dir| root.join(dir))
        .filter(|dir| dir.exists())
        .flat_map(walkdir::WalkDir::new)
        .map(|entry| entry.unwrap().into_path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            path.is_file()
                && (name.ends_with(".gguf")
                    || name.ends_with(".safetensors")
                    || name.starts_with("ollama")
                    || name.ends_with(".so"))
        })
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path.to_string_lossy().into_owned(), bytes)
        })
        .collect()
}

fn profile_id(id: &str) -> RuntimeProfileId {
    RuntimeProfileId::parse(id).unwrap()
}

#[tokio::test]
async fn an_install_that_used_ollama_opens_with_a_proposal_per_model_and_loses_nothing() {
    let temp = v0_9_0_install();
    let root = temp.path();
    let _registry = RegistryOverride::set(root.join("registry.db"));
    let before = owned_files(root);
    assert_eq!(before.len(), 5);

    let api = PumasApi::builder(root).build().await.unwrap();
    api.rebuild_model_index().await.unwrap();

    // The models are listed as before and the old profiles are kept, stopped,
    // each with the reason.
    let mut models: Vec<_> = api
        .list_models()
        .await
        .unwrap()
        .into_iter()
        .map(|model| model.id)
        .collect();
    models.sort();
    assert_eq!(models, [QWEN, TENSORS]);
    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap().snapshot;
    assert_eq!(snapshot.profiles.len(), 3);
    assert_eq!(snapshot.routes.len(), 3);
    assert_eq!(snapshot.default_profile_id, None);
    for status in &snapshot.statuses {
        assert_eq!(status.state, RuntimeLifecycleState::Stopped);
        assert_eq!(status.last_error.as_deref(), Some(REMOVED_REASON));
    }
    assert!(!api.get_status().await.unwrap().ollama_running);

    let removal = api.local_ollama_removal(true).await.unwrap();
    assert!(removal.was_used);
    assert!(!removal.acknowledged);
    assert_eq!(removal.profiles.len(), 3);
    let versions = removal.installed_versions.unwrap();
    assert_eq!(versions.versions, ["v0.12.0", "v0.13.0"]);
    assert_eq!(versions.bytes, 3024);

    let proposal = |id: &str| {
        removal
            .proposals
            .iter()
            .find(|proposal| proposal.model_id == id)
            .unwrap()
    };
    let qwen = proposal(QWEN);
    assert_eq!(qwen.state, OllamaProposalState::Ready);
    assert_eq!(qwen.model_alias, "qwen-3-q4_k_m");
    assert!(qwen.creates_profile);
    assert!(qwen.runnable_engines.contains(&"llama.cpp".to_string()));
    let preset = qwen.llama_cpp_profile.as_ref().unwrap();
    assert_eq!(preset.provider, RuntimeProviderId::LlamaCpp);
    assert_eq!(preset.device.mode, RuntimeDeviceMode::Gpu);
    assert_eq!(preset.device.device_id.as_deref(), Some("1"));
    assert_eq!(preset.scheduler.parallel_requests, Some(3));
    for id in [TENSORS, GONE] {
        let refused = proposal(id);
        assert_eq!(refused.state, OllamaProposalState::Unavailable);
        assert!(refused.reason.is_some());
        assert!(api.accept_local_ollama_proposal(id).await.is_err());
    }

    // Without llama.cpp the proposal says what is missing.
    let waiting = api.local_ollama_removal(false).await.unwrap();
    let waiting = &waiting.proposals[0];
    assert_eq!(waiting.state, OllamaProposalState::NeedsLlamaCpp);
    assert!(waiting.reason.as_ref().unwrap().contains("not installed"));

    // Starting or routing to an old profile is refused with the reason.
    let refused = [
        api.launch_runtime_profile(
            profile_id("ollama-default"),
            "v0.13.0",
            &root.join("ollama-versions/v0.13.0"),
        )
        .await
        .map(|_| ()),
        api.set_model_runtime_route(ModelRuntimeRoute {
            provider: RuntimeProviderId::Ollama,
            model_id: QWEN.into(),
            profile_id: Some(profile_id("ollama-default")),
            auto_load: true,
            model_alias: None,
        })
        .await
        .map(|_| ()),
        api.resolve_model_runtime_profile_endpoint(
            RuntimeProviderId::Ollama,
            QWEN,
            Some(profile_id("my-ollama")),
        )
        .await
        .map(|_| ()),
    ];
    for refusal in refused {
        let message = refusal.unwrap_err().to_string();
        assert!(message.contains(REMOVED_REASON), "{message}");
    }

    // Accepting moves this model alone, with its settings and name.
    api.accept_local_ollama_proposal(QWEN).await.unwrap();
    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap().snapshot;
    assert_eq!(snapshot.profiles.len(), 4);
    let route = snapshot
        .routes
        .iter()
        .find(|route| route.model_id == QWEN)
        .unwrap();
    assert_eq!(route.provider, RuntimeProviderId::LlamaCpp);
    assert!(route.auto_load);
    let new_profile = route.profile_id.clone().unwrap();
    assert_eq!(snapshot.default_profile_id.as_ref(), Some(&new_profile));
    assert_eq!(
        api.model_runtime_route_alias(RuntimeProviderId::LlamaCpp, QWEN, &new_profile)
            .await
            .unwrap()
            .as_deref(),
        Some("qwen-3-q4_k_m")
    );
    assert_eq!(snapshot.routes.len(), 3);

    // The person deletes an old profile and dismisses the notice.
    api.delete_runtime_profile(profile_id("my-ollama"))
        .await
        .unwrap();
    api.acknowledge_local_ollama_removal().await.unwrap();
    let removal = api.local_ollama_removal(true).await.unwrap();
    assert!(removal.acknowledged);
    assert_eq!(removal.profiles.len(), 2);
    assert_eq!(removal.proposals.len(), 2);

    // Nothing was deleted until the person asks for it.
    assert_eq!(owned_files(root), before);
    assert_eq!(api.remove_local_ollama_versions().await.unwrap(), 3024);
    assert!(!root.join("ollama-versions").exists());
    assert_eq!(owned_files(root).len(), 2);
}

#[tokio::test]
async fn an_install_that_only_had_the_seeded_profile_is_told_nothing() {
    let temp = v0_9_0_install();
    let root = temp.path();
    let _registry = RegistryOverride::set(root.join("registry.db"));
    std::fs::remove_dir_all(root.join("ollama-versions")).unwrap();
    let path = root.join("launcher-data/metadata/runtime-profiles.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["profiles"].as_array_mut().unwrap().truncate(1);
    config["routes"] = json!([]);
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();

    let api = PumasApi::builder(root).build().await.unwrap();

    let removal = api.local_ollama_removal(true).await.unwrap();
    assert!(!removal.was_used, "{removal:?}");
}

/// A refusal is the person's answer. It must not fail the next quit.
#[tokio::test]
async fn a_refused_removal_does_not_fail_the_shutdown() {
    let temp = v0_9_0_install();
    let versions = temp.path().join("ollama-versions");
    let _registry = RegistryOverride::set(temp.path().join("registry.db"));
    std::fs::remove_dir_all(&versions).unwrap();
    std::fs::write(&versions, "not a folder").unwrap();
    let api = PumasApi::builder(temp.path()).build().await.unwrap();

    let refused = api.remove_local_ollama_versions().await.unwrap_err();
    assert!(refused.to_string().contains("did not remove it"));
    api.shutdown_instance().await.unwrap();
}

/// Two models cannot share a client name on llama.cpp, and a name the model
/// already has there is kept.
#[tokio::test]
async fn a_proposal_never_takes_another_models_name() {
    let temp = v0_9_0_install();
    let _registry = RegistryOverride::set(temp.path().join("registry.db"));
    let api = PumasApi::builder(temp.path()).build().await.unwrap();
    api.rebuild_model_index().await.unwrap();
    let route = |model_id: &str, alias: &str| ModelRuntimeRoute {
        provider: RuntimeProviderId::LlamaCpp,
        model_id: model_id.into(),
        profile_id: None,
        auto_load: false,
        model_alias: Some(alias.into()),
    };

    for (routed, alias, expected) in [
        ("llm/other/model", "qwen-3-q4_k_m", QWEN),
        (QWEN, "my-qwen", "my-qwen"),
        // A route without a name, as v0.9.0 saved it; the empty one clears it.
        (QWEN, "", QWEN),
    ] {
        api.set_model_runtime_route(route(routed, alias))
            .await
            .unwrap();
        let removal = api.local_ollama_removal(true).await.unwrap();
        let qwen = removal
            .proposals
            .iter()
            .find(|proposal| proposal.model_id == QWEN)
            .unwrap();
        assert_eq!(qwen.model_alias, expected);
    }

    api.accept_local_ollama_proposal(QWEN).await.unwrap();
    let snapshot = api.get_runtime_profiles_snapshot().await.unwrap().snapshot;
    let kept = snapshot
        .routes
        .iter()
        .find(|route| route.model_id == QWEN)
        .unwrap();
    assert_eq!(kept.provider, RuntimeProviderId::LlamaCpp);
    assert_eq!(kept.model_alias, None);
}
