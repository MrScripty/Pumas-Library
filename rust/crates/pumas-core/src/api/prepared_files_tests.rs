//! Prepared files through the API, with fake Strata prepared folders in a
//! scratch launcher root: listing, removal, and refusal while an instance
//! serves the model from them or a serve holds them.

use super::*;
use crate::api::hf::tests::recovery_api_fixture;
use crate::models::{ModelMetadata, RuntimeDeviceMode, RuntimeProfileId};
use crate::strata_distribution::{StrataHome, MODEL_SOURCE_FILE};
use std::path::{Path, PathBuf};

const MODEL: &str = "llm/acme/qwen";

async fn seed(api: &PumasApi, model_id: &str) -> PathBuf {
    let library = &api.primary().model_library;
    let model_dir = library.library_root().join(model_id);
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.gguf"), b"weights").unwrap();
    let metadata = ModelMetadata {
        model_id: Some(model_id.into()),
        family: Some("acme".into()),
        model_type: Some("llm".into()),
        cleaned_name: Some(model_id.rsplit('/').next().unwrap().into()),
        official_name: Some("Model".into()),
        ..Default::default()
    };
    library.save_metadata(&model_dir, &metadata).await.unwrap();
    library.index_model_dir(&model_dir).await.unwrap();
    model_dir
}

fn home(root: &Path) -> StrataHome {
    StrataHome::new(root.join("launcher-data/cache/strata"))
}

/// A prepared folder as a finished Strata preparation leaves it.
fn prepared(root: &Path, package: &Path, device: Option<&str>, bytes: usize) -> PathBuf {
    let dir = home(root).model_data_dir(package, device);
    std::fs::create_dir_all(dir.join("build")).unwrap();
    std::fs::write(dir.join("build/experts.bin"), vec![0u8; bytes]).unwrap();
    let record = serde_json::json!({
        "package": package,
        "device": device,
        "source": "digest",
        "prepared": {
            "plan": "plan",
            "shard1": package.join("model.gguf"),
            "files": [],
            "args": ["--model", "qwen4-q4", "--context", "16384"],
        },
    });
    std::fs::write(
        dir.join(MODEL_SOURCE_FILE),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    dir
}

fn instance(state: ServedModelLoadState, device: Option<&str>) -> ServedModelStatus {
    ServedModelStatus {
        model_id: MODEL.into(),
        model_alias: None,
        provider: RuntimeProviderId::Strata,
        profile_id: RuntimeProfileId::parse("strata-gpu").unwrap(),
        load_state: state,
        device_mode: if device.is_some() {
            RuntimeDeviceMode::SpecificDevice
        } else {
            RuntimeDeviceMode::Gpu
        },
        device_id: device.map(str::to_owned),
        gpu_layers: None,
        tensor_split: None,
        context_size: None,
        keep_loaded: true,
        endpoint_url: None,
        memory_bytes: None,
        loaded_at: None,
        last_error: None,
        tool_calls: None,
        reasoning: None,
    }
}

fn set_id(dir: &Path) -> String {
    dir.file_name().unwrap().to_str().unwrap().to_owned()
}

#[tokio::test]
async fn lists_a_models_prepared_files_with_runtime_device_plan_and_size() {
    let root = tempfile::tempdir().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let package = seed(&api, MODEL).await;
    let other = seed(&api, "llm/acme/other").await;
    let on_gpu1 = prepared(root.path(), &package, Some("1"), 2048);
    prepared(root.path(), &other, None, 10);

    let listing = api.get_model_prepared_files(MODEL).await.unwrap();
    assert_eq!(listing.model_id, MODEL);
    assert_eq!(listing.sets.len(), 1);
    let set = &listing.sets[0];
    assert_eq!(set.set_id, set_id(&on_gpu1));
    assert_eq!(set.provider, RuntimeProviderId::Strata);
    assert_eq!(set.runtime_name, "Strata");
    assert_eq!(set.device.as_deref(), Some("1"));
    assert!(set.finished);
    assert!(set.size_bytes > 2048);
    assert_eq!(listing.total_bytes, set.size_bytes);
    let plan = set.plan.as_ref().unwrap();
    assert_eq!(plan.build.as_deref(), Some("qwen4-q4"));
    assert_eq!(plan.context_size, Some(16384));
    assert_eq!(set.in_use_reason, None);
}

#[tokio::test]
async fn a_model_not_in_the_library_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    assert!(matches!(
        api.get_model_prepared_files("llm/acme/missing").await,
        Err(PumasError::ModelNotFound { .. })
    ));
    assert!(matches!(
        api.remove_model_prepared_files("llm/acme/missing", RuntimeProviderId::Strata, "x")
            .await,
        Err(PumasError::ModelNotFound { .. })
    ));
}

#[tokio::test]
async fn removes_a_set_and_reports_the_bytes_freed() {
    let root = tempfile::tempdir().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let package = seed(&api, MODEL).await;
    let dir = prepared(root.path(), &package, None, 4096);
    let size = api
        .get_model_prepared_files(MODEL)
        .await
        .unwrap()
        .total_bytes;

    let removed = api
        .remove_model_prepared_files(MODEL, RuntimeProviderId::Strata, &set_id(&dir))
        .await
        .unwrap();
    assert!(removed.removed, "{removed:?}");
    assert_eq!(removed.freed_bytes, size);
    assert_eq!(removed.refusal, None);
    assert!(!dir.exists());
    // The model's own files are untouched.
    assert!(package.join("model.gguf").is_file());
    assert!(api
        .get_model_prepared_files(MODEL)
        .await
        .unwrap()
        .sets
        .is_empty());
}

#[tokio::test]
async fn refuses_while_an_instance_serves_the_model_from_the_set() {
    let root = tempfile::tempdir().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let package = seed(&api, MODEL).await;
    let on_gpu0 = prepared(root.path(), &package, Some("0"), 10);
    let on_gpu1 = prepared(root.path(), &package, Some("1"), 10);
    api.record_served_model(instance(ServedModelLoadState::Loading, Some("1")))
        .await
        .unwrap();

    let listing = api.get_model_prepared_files(MODEL).await.unwrap();
    let reason = |dir: &Path| {
        listing
            .sets
            .iter()
            .find(|set| set.set_id == set_id(dir))
            .unwrap()
            .in_use_reason
            .clone()
    };
    assert!(reason(&on_gpu1).unwrap().contains("loading"));
    // Without a profile to read, the instance's own placement decides; its
    // profile is not there, so every set of the model counts as in use.
    assert!(reason(&on_gpu0).is_some());

    let refusal = api
        .remove_model_prepared_files(MODEL, RuntimeProviderId::Strata, &set_id(&on_gpu1))
        .await
        .unwrap();
    assert!(!refusal.removed);
    assert_eq!(
        refusal.refusal.as_ref().unwrap().code,
        PreparedFilesRefusalCode::InUse
    );
    assert!(on_gpu1.exists());
}

#[tokio::test]
async fn refuses_while_a_serve_prepares_the_set() {
    let root = tempfile::tempdir().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let package = seed(&api, MODEL).await;
    let dir = prepared(root.path(), &package, None, 10);
    let lock = crate::strata_distribution::prepare_lock_for_test(&dir);
    let preparing = lock.clone().try_lock_owned().unwrap();

    let listing = api.get_model_prepared_files(MODEL).await.unwrap();
    assert!(listing.sets[0]
        .in_use_reason
        .as_deref()
        .unwrap()
        .contains("preparing"));
    let refusal = api
        .remove_model_prepared_files(MODEL, RuntimeProviderId::Strata, &set_id(&dir))
        .await
        .unwrap();
    assert_eq!(
        refusal.refusal.unwrap().code,
        PreparedFilesRefusalCode::Preparing
    );
    assert!(dir.exists());
    drop(preparing);
}

#[tokio::test]
async fn refuses_unknown_sets_and_runtimes_that_keep_none() {
    let root = tempfile::tempdir().unwrap();
    let api = recovery_api_fixture(root.path(), None).await;
    let package = seed(&api, MODEL).await;
    let dir = prepared(root.path(), &package, None, 10);
    for (provider, id) in [
        (RuntimeProviderId::Strata, "../../../etc".to_owned()),
        (RuntimeProviderId::Strata, "f".repeat(32)),
        (RuntimeProviderId::LlamaCpp, set_id(&dir)),
    ] {
        let refusal = api
            .remove_model_prepared_files(MODEL, provider, &id)
            .await
            .unwrap();
        assert_eq!(
            refusal.refusal.unwrap().code,
            PreparedFilesRefusalCode::NotFound,
            "{provider:?} {id}"
        );
    }
    assert!(dir.exists());
}

#[test]
fn an_instance_on_another_gpu_does_not_hold_the_set() {
    let store = PreparedStore::Strata(StrataHome::new("/unused"));
    let mut profile = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse("strata-gpu").unwrap(),
        RuntimeProviderId::Strata,
        crate::models::RuntimeProviderMode::StrataServe,
        "Strata",
    );
    profile.device = RuntimeDeviceSettings {
        mode: RuntimeDeviceMode::SpecificDevice,
        device_id: Some("1".into()),
        ..RuntimeDeviceSettings::default()
    };
    let profiles = [(profile.clone(), false)];
    let served = [instance(ServedModelLoadState::Loaded, Some("1"))];
    let reason = |device| {
        instance_in_use_reason(
            &store,
            &served,
            &profiles,
            RuntimeProviderId::Strata,
            MODEL,
            device,
        )
    };
    assert!(reason(Some("1")).unwrap().contains("running"));
    assert_eq!(reason(Some("0")), None);
    assert_eq!(reason(None), None);
    // A stopped or failed instance holds nothing.
    for state in [ServedModelLoadState::Unloaded, ServedModelLoadState::Failed] {
        let served = [instance(state, Some("1"))];
        assert_eq!(
            instance_in_use_reason(
                &store,
                &served,
                &profiles,
                RuntimeProviderId::Strata,
                MODEL,
                Some("1"),
            ),
            None
        );
    }
}

#[test]
fn a_profile_process_launched_without_a_serve_holds_its_devices_sets() {
    let store = PreparedStore::Strata(StrataHome::new("/unused"));
    let mut profile = RuntimeProfileConfig::managed(
        RuntimeProfileId::parse("strata-direct").unwrap(),
        RuntimeProviderId::Strata,
        crate::models::RuntimeProviderMode::StrataServe,
        "Strata",
    );
    profile.device = RuntimeDeviceSettings {
        mode: RuntimeDeviceMode::SpecificDevice,
        device_id: Some("1".into()),
        ..RuntimeDeviceSettings::default()
    };
    let reason = |running, device| {
        instance_in_use_reason(
            &store,
            &[],
            &[(profile.clone(), running)],
            RuntimeProviderId::Strata,
            MODEL,
            device,
        )
    };
    assert!(reason(true, Some("1")).unwrap().contains("strata-direct"));
    assert_eq!(reason(true, Some("0")), None);
    assert_eq!(reason(false, Some("1")), None);
}
