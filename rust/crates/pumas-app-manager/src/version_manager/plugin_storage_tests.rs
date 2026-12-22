//! Round trip of persisted install state (ADR 0014 phase 1): the storage
//! names and acquisition consumer each plugin manifest declares are the ones
//! this crate already writes, so existing version directories, active-version
//! markers and acquisition records load unchanged.

use super::installer::{NativeRuntime, TORCH_WHEEL_CONSUMER};
use super::*;
use pumas_library::plugins::PluginManifest;

fn shipped(name: &str) -> PluginManifest {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../launcher-data/plugins")
        .join(name);
    let json = std::fs::read_to_string(&path).unwrap();
    PluginManifest::decode(name, &json).unwrap()
}

#[test]
fn manifests_name_the_install_state_pumas_already_persists() {
    let root = std::path::Path::new("/launcher");
    for app in AppId::ALL {
        let manifest = shipped(&format!("{}.json", app.as_str()));
        let backend = manifest.as_inference_backend().unwrap();
        let storage = backend.storage();
        assert_eq!(storage.versions_dir, app.versions_dir_name(), "{app}");
        assert_eq!(
            root.join(&storage.active_version_marker),
            active_version_path(root, app),
            "{app}"
        );
        let consumer = match app {
            AppId::Torch => Some(TORCH_WHEEL_CONSUMER),
            AppId::Ollama => None,
            // pip downloads a Tier 1 server's wheels against its hash lock,
            // not through the acquisition pipeline.
            AppId::Vllm | AppId::Sglang => None,
            // `NativeRuntime::for_app` refuses Basalt where it is not
            // distributed; the variant still names its consumer.
            AppId::Basalt => Some(NativeRuntime::Basalt.consumer_owner()),
            other => Some(NativeRuntime::for_app(other).unwrap().consumer_owner()),
        };
        assert_eq!(
            backend.release.acquisition_consumer.as_deref(),
            consumer,
            "{app}"
        );
    }
}
