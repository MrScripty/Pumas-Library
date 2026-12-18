use super::*;
use pumas_library::models::{RuntimePort, RuntimeProviderId, RuntimeProviderMode};
use std::collections::HashMap;

fn profile(id: &str, provider: RuntimeProviderId, endpoint: Option<&str>) -> RuntimeProfileConfig {
    let mut profile = RuntimeProfileConfig::default_ollama();
    profile.profile_id = RuntimeProfileId::parse(id).unwrap();
    profile.provider = provider;
    profile.provider_mode = match provider {
        RuntimeProviderId::LlamaCpp => RuntimeProviderMode::LlamaCppRouter,
        _ => RuntimeProviderMode::OllamaServe,
    };
    profile.endpoint_url = endpoint.map(|url| RuntimeEndpointUrl::parse(url).unwrap());
    profile.port = None;
    profile
}

fn running(generation: u64, endpoint: &str) -> OwnedRuntimeProfileObservation {
    OwnedRuntimeProfileObservation {
        generation,
        pid: Some(4242),
        state: RuntimeLifecycleState::Running,
        endpoint_url: RuntimeEndpointUrl::parse(endpoint).unwrap(),
        model_path: None,
        context_size: None,
    }
}

fn id(value: &str) -> RuntimeProfileId {
    RuntimeProfileId::parse(value).unwrap()
}

fn resolve(
    provider: RuntimeProviderId,
    profiles: &[RuntimeProfileConfig],
    default: Option<&str>,
    owned: HashMap<&str, OwnedRuntimeProfileObservation>,
) -> Result<PluginTarget, String> {
    let default = default.map(id);
    resolve_plugin_target(
        "Test",
        &PluginId::from(provider),
        profiles,
        default.as_ref(),
        |profile| owned.get(profile.as_str()).cloned(),
    )
}

#[test]
fn the_default_profiles_running_worker_wins_over_a_newer_one() {
    let profiles = [
        profile("a", RuntimeProviderId::LlamaCpp, None),
        profile("b", RuntimeProviderId::LlamaCpp, None),
    ];
    let owned = HashMap::from([
        ("a", running(1, "http://127.0.0.1:18080")),
        ("b", running(9, "http://127.0.0.1:18081/v1")),
    ]);
    let target = resolve(
        RuntimeProviderId::LlamaCpp,
        &profiles,
        Some("a"),
        owned.clone(),
    )
    .unwrap();
    assert_eq!(target.base_url, "http://127.0.0.1:18080");
    // Without a default among them, the most recently started worker, with
    // its path dropped.
    let target = resolve(RuntimeProviderId::LlamaCpp, &profiles, None, owned).unwrap();
    assert_eq!(target.profile_id, id("b"));
    assert_eq!(target.base_url, "http://127.0.0.1:18081");
}

#[test]
fn a_stopped_worker_falls_back_to_the_default_profiles_saved_address() {
    let mut ollama = profile("ollama-default", RuntimeProviderId::Ollama, None);
    ollama.port = Some(RuntimePort::parse(11434).unwrap());
    let profiles = [ollama, profile("llama", RuntimeProviderId::LlamaCpp, None)];
    let mut stopped = running(3, "http://127.0.0.1:11434");
    stopped.state = RuntimeLifecycleState::Stopped;
    let owned = HashMap::from([("ollama-default", stopped)]);
    // The default runtime profile is llama.cpp's; Ollama's only profile is
    // the plugin's default.
    let target = resolve(RuntimeProviderId::Ollama, &profiles, Some("llama"), owned).unwrap();
    assert_eq!(target.base_url, "http://127.0.0.1:11434");
}

#[test]
fn every_refusal_says_why() {
    let none = resolve(RuntimeProviderId::Ollama, &[], None, HashMap::new()).unwrap_err();
    assert!(none.contains("has no runtime profile"), "{none}");

    let several = [
        profile("a", RuntimeProviderId::Ollama, Some("http://127.0.0.1:1")),
        profile("b", RuntimeProviderId::Ollama, Some("http://127.0.0.1:2")),
    ];
    let reason = resolve(RuntimeProviderId::Ollama, &several, None, HashMap::new()).unwrap_err();
    assert!(reason.contains("none of them is the default"), "{reason}");

    let unsaved = [profile("a", RuntimeProviderId::Ollama, None)];
    let reason = resolve(RuntimeProviderId::Ollama, &unsaved, None, HashMap::new()).unwrap_err();
    assert!(reason.contains("saves no address"), "{reason}");

    let remote = [profile(
        "a",
        RuntimeProviderId::Ollama,
        Some("http://192.0.2.7:11434"),
    )];
    let reason = resolve(RuntimeProviderId::Ollama, &remote, None, HashMap::new()).unwrap_err();
    assert!(reason.contains("not a local address"), "{reason}");
}
