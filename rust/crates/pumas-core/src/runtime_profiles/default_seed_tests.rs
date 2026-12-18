use super::*;
use crate::models::{RuntimeDeviceMode, RuntimeProviderId};
use crate::providers::ProviderRegistry;
use crate::runtime_profiles::RuntimeProviderAdapters;

fn service(root: &std::path::Path) -> RuntimeProfileService {
    RuntimeProfileService::with_provider_registry_and_adapters(
        root,
        ProviderRegistry::builtin(),
        RuntimeProviderAdapters::builtin(),
    )
}

fn app_ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

async fn provider_profiles(
    service: &RuntimeProfileService,
    provider: RuntimeProviderId,
) -> Vec<RuntimeProfileConfig> {
    service
        .snapshot()
        .await
        .unwrap()
        .snapshot
        .profiles
        .into_iter()
        .filter(|profile| profile.provider == provider)
        .collect()
}

#[tokio::test]
async fn installing_a_runtime_creates_its_declared_default_profile() {
    let temp = tempfile::TempDir::new().unwrap();
    let service = service(temp.path());

    let created = service
        .seed_default_profiles(&app_ids(&["llama-cpp", "torch"]))
        .await
        .unwrap();

    assert_eq!(created.len(), 2);
    let llama = provider_profiles(&service, RuntimeProviderId::LlamaCpp).await;
    assert_eq!(llama.len(), 1);
    assert_eq!(llama[0].management_mode, RuntimeManagementMode::Managed);
    let behavior = ProviderBehavior::llama_cpp();
    assert_eq!(llama[0].provider_mode, behavior.provider_modes[0]);
    assert_eq!(llama[0].device.mode, behavior.device_modes[0]);
    // Torch declares the GPU as its default device mode.
    let torch = provider_profiles(&service, RuntimeProviderId::Torch).await;
    assert_eq!(torch.len(), 1);
    assert_eq!(torch[0].device.mode, RuntimeDeviceMode::Gpu);
    // A runtime that is not installed gets nothing.
    assert!(provider_profiles(&service, RuntimeProviderId::OnnxRuntime)
        .await
        .is_empty());
}

#[tokio::test]
async fn seeding_never_duplicates_or_recreates_a_deleted_default() {
    let temp = tempfile::TempDir::new().unwrap();
    let service = service(temp.path());
    let installed = app_ids(&["llama-cpp"]);

    let created = service.seed_default_profiles(&installed).await.unwrap();
    assert_eq!(created.len(), 1);
    assert!(service
        .seed_default_profiles(&installed)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        provider_profiles(&service, RuntimeProviderId::LlamaCpp)
            .await
            .len(),
        1
    );

    service.delete_profile(created[0].clone()).await.unwrap();
    assert!(service
        .seed_default_profiles(&installed)
        .await
        .unwrap()
        .is_empty());
    assert!(provider_profiles(&service, RuntimeProviderId::LlamaCpp)
        .await
        .is_empty());
}

#[tokio::test]
async fn a_provider_with_a_user_profile_keeps_it_and_gets_no_default() {
    let temp = tempfile::TempDir::new().unwrap();
    let service = service(temp.path());
    let mut user_profile = default_profile_for(&ProviderBehavior::llama_cpp()).unwrap();
    user_profile.profile_id = RuntimeProfileId::parse("my-llama").unwrap();
    user_profile.name = "Mine".to_string();
    service.upsert_profile(user_profile.clone()).await.unwrap();

    let created = service
        .seed_default_profiles(&app_ids(&["llama-cpp", "ollama"]))
        .await
        .unwrap();

    assert!(created.is_empty());
    assert_eq!(
        provider_profiles(&service, RuntimeProviderId::LlamaCpp).await,
        vec![user_profile]
    );
    // Ollama keeps its one seeded profile.
    assert_eq!(
        provider_profiles(&service, RuntimeProviderId::Ollama)
            .await
            .len(),
        1
    );
}
