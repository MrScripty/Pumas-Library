//! Launch arguments and environment that carry each runtime's slots.

use super::*;
use crate::models::{RuntimeProviderId, RuntimeProviderMode};

fn spec_for(
    provider: RuntimeProviderId,
    mode: RuntimeProviderMode,
    slots: Option<u32>,
) -> Option<RuntimeProfileLaunchSpec> {
    let registry = ProviderRegistry::builtin();
    registry.get(provider)?;
    let mut config = RuntimeProfilesConfigFile::default_seed();
    let profile = &mut config.profiles[0];
    profile.provider = provider;
    profile.provider_mode = mode;
    profile.endpoint_url = None;
    profile.port = None;
    profile.scheduler.parallel_requests = slots;
    let specs =
        derive_managed_profile_launch_specs(Path::new("/fixture"), &config, &registry).unwrap();
    specs.into_iter().next()
}

fn after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

#[test]
fn ollama_gets_its_slots_through_the_environment() {
    let spec = spec_for(
        RuntimeProviderId::Ollama,
        RuntimeProviderMode::OllamaServe,
        None,
    )
    .unwrap();
    // Unset, nothing is written: Ollama keeps its own default, or inherits
    // Pumas' own OLLAMA_NUM_PARALLEL, and status reports that count.
    assert_eq!(spec.env_vars.get(OLLAMA_NUM_PARALLEL_ENV), None);
    assert_eq!(
        spec.parallel_requests,
        Some(inherited_ollama_slots().unwrap_or(1))
    );
    let spec = spec_for(
        RuntimeProviderId::Ollama,
        RuntimeProviderMode::OllamaServe,
        Some(3),
    )
    .unwrap();
    assert_eq!(
        spec.env_vars
            .get(OLLAMA_NUM_PARALLEL_ENV)
            .map(String::as_str),
        Some("3")
    );
    assert!(!spec.extra_args.contains(&"--parallel".to_string()));
}

#[test]
fn the_router_shares_one_cache_among_its_slots() {
    let spec = spec_for(
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        None,
    )
    .unwrap();
    let default = AGENT_CLIENT_SLOTS.to_string();
    assert_eq!(
        after(&spec.extra_args, "--parallel"),
        Some(default.as_str())
    );
    assert!(spec.extra_args.contains(&"--kv-unified".to_string()));
    assert_eq!(spec.parallel_requests, Some(AGENT_CLIENT_SLOTS));
    let spec = spec_for(
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppRouter,
        Some(2),
    )
    .unwrap();
    assert_eq!(after(&spec.extra_args, "--parallel"), Some("2"));
}

#[test]
fn a_dedicated_launch_settles_its_slots_with_its_model() {
    let spec = spec_for(
        RuntimeProviderId::LlamaCpp,
        RuntimeProviderMode::LlamaCppDedicated,
        Some(2),
    )
    .unwrap();
    // The count is written when the model and its context are known.
    assert_eq!(after(&spec.extra_args, "--parallel"), None);
    assert_eq!(spec.parallel_requests, Some(2));
}

#[test]
fn basalt_carries_the_preset_slots_for_the_launch_to_pass_as_its_release_declares() {
    let Some(spec) = spec_for(
        RuntimeProviderId::Basalt,
        RuntimeProviderMode::BasaltServe,
        None,
    ) else {
        return; // Basalt is not built into this registry.
    };
    assert_eq!(spec.parallel_requests, Some(1));
    let spec = spec_for(
        RuntimeProviderId::Basalt,
        RuntimeProviderMode::BasaltServe,
        Some(3),
    )
    .unwrap();
    assert_eq!(spec.parallel_requests, Some(3));
    // The flag is added at launch in the installed release's form
    // (`basalt_distribution::DeclaredFlags::slot_args`), and no `--gpu`: the
    // profile's device visibility picks the card.
    for flag in [
        "--parallel",
        "--max-running",
        "--slot-full-context",
        "--gpu",
    ] {
        assert!(!spec.extra_args.contains(&flag.to_string()), "{flag}");
    }
}

#[test]
fn torch_launches_carry_no_slots() {
    let spec = spec_for(
        RuntimeProviderId::Torch,
        RuntimeProviderMode::TorchServe,
        None,
    )
    .unwrap();
    assert_eq!(spec.parallel_requests, None);
    assert!(!spec.extra_args.contains(&"--parallel".to_string()));
}

#[test]
fn ollama_inherits_pumas_own_setting_only_when_the_preset_sets_none() {
    let mut profile = RuntimeProfilesConfigFile::default_seed().profiles[0].clone();
    profile.provider = RuntimeProviderId::Ollama;
    profile.provider_mode = RuntimeProviderMode::OllamaServe;
    let ollama =
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::OllamaServe);
    assert_eq!(
        launched_parallel_requests_with(&profile, ollama, None),
        Some(1)
    );
    assert_eq!(
        launched_parallel_requests_with(&profile, ollama, Some(6)),
        Some(6)
    );
    profile.scheduler.parallel_requests = Some(2);
    assert_eq!(
        launched_parallel_requests_with(&profile, ollama, Some(6)),
        Some(2)
    );
}
