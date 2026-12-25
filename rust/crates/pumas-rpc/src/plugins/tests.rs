//! The registry test (ADR 0014 section 1): every shipped manifest decodes
//! strictly, the registry holds exactly the embedded plugins in order, and
//! what the registry projects equals what Pumas returned before manifests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use pumas_library::config::AppId;
use pumas_library::plugins::{PluginManifest, ProviderProjection};
use pumas_library::{ProviderBehavior, ProviderRegistry};

use super::{embedded_manifests, registry};

fn plugins_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../launcher-data/plugins")
}

fn fixture(name: &str) -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/adr-0014-phase-1")
        .join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap()
}

const BASALT_EMBEDDED: bool = cfg!(feature = "basalt");

#[test]
fn every_shipped_manifest_decodes_and_is_embedded_where_its_build_allows() {
    let mut on_disk = BTreeSet::new();
    for entry in std::fs::read_dir(plugins_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        let json = std::fs::read_to_string(&path).unwrap();
        if let Err(error) = PluginManifest::decode(&name, &json) {
            panic!("{error}");
        }
        on_disk.insert(name);
    }
    let embedded: BTreeSet<_> = embedded_manifests()
        .iter()
        .map(|source| source.name.to_string())
        .collect();
    let mut expected = on_disk.clone();
    if !BASALT_EMBEDDED {
        expected.remove("basalt.json");
    }
    assert_eq!(
        embedded, expected,
        "every manifest in launcher-data/plugins is embedded"
    );
}

#[test]
fn the_registry_holds_the_embedded_plugins_in_builtin_order() {
    let registry = registry();
    assert!(
        registry.unavailable().is_empty(),
        "{:?}",
        registry.unavailable()
    );
    let mut expected = vec![
        "ollama",
        "llama-cpp",
        "onnx-runtime",
        "torch",
        "trellis-cpp",
        "sd-cpp",
        "strata",
    ];
    if BASALT_EMBEDDED {
        expected.push("basalt");
    }
    // Tier 1 servers have no builtin constructor and follow them.
    expected.extend(["vllm", "sglang"]);
    let ids: Vec<_> = registry
        .inference_backends()
        .map(PluginManifest::id)
        .collect();
    assert_eq!(ids, expected);
    expected.push("community-tokens");
    expected.extend([
        "openai",
        "anthropic",
        "gemini",
        "openrouter",
        "ollama-cloud",
        "community-tokens-gateway",
    ]);
    let ids: Vec<_> = registry.plugins().map(PluginManifest::id).collect();
    assert_eq!(
        ids, expected,
        "connectors, then remote providers, follow the inference backends"
    );
    assert_eq!(
        registry.get("basalt").is_some(),
        BASALT_EMBEDDED,
        "basalt is registered exactly where it is distributed"
    );
}

#[test]
fn each_manifest_projects_the_provider_behavior_pumas_had_before_manifests() {
    // The hand-written constructors are the pre-manifest truth; every field
    // of every provider must match, so serving and launch are unchanged.
    #[allow(deprecated)]
    let constructors = [
        ("ollama.json", ProviderBehavior::ollama()),
        ("llama-cpp.json", ProviderBehavior::llama_cpp()),
        ("onnx-runtime.json", ProviderBehavior::onnx_runtime()),
        ("torch.json", ProviderBehavior::torch()),
        ("trellis-cpp.json", ProviderBehavior::trellis_cpp()),
        ("sd-cpp.json", ProviderBehavior::sd_cpp()),
        ("strata.json", ProviderBehavior::strata()),
        ("basalt.json", ProviderBehavior::basalt()),
    ];
    for (name, expected) in constructors {
        let json = std::fs::read_to_string(plugins_dir().join(name)).unwrap();
        let manifest = PluginManifest::decode(name, &json).unwrap();
        let mut projected =
            ProviderBehavior::from_manifest(manifest.as_inference_backend().unwrap()).unwrap();
        // Preset options exist only in manifests; the constructors declare
        // none, and every other field must match.
        if name == "sd-cpp.json" {
            assert!(!projected.preset_options.is_empty(), "{name}");
            projected.preset_options.clear();
        }
        assert_eq!(projected, expected, "{name}");
    }

    let projection = ProviderProjection::from_registry(&registry());
    assert!(
        projection.unavailable.is_empty(),
        "{:?}",
        projection.unavailable
    );
    let builtin = ProviderRegistry::builtin();
    let order = |providers: &ProviderRegistry| {
        providers
            .providers()
            .into_iter()
            .map(|behavior| behavior.provider)
            .collect::<Vec<_>>()
    };
    // The Tier 1 servers exist only as manifests (no duplicate constructor)
    // and follow the builtin providers.
    let mut expected = order(&builtin);
    expected.extend([
        pumas_library::models::RuntimeProviderId::Vllm,
        pumas_library::models::RuntimeProviderId::Sglang,
    ]);
    assert_eq!(order(&projection.providers), expected);
}

#[test]
fn get_runtime_providers_is_unchanged_when_projected_from_the_registry() {
    // `get_runtime_providers.json` was captured from main before manifests
    // (every runtime installed, no device narrowing) on a build with Basalt.
    // Basalt's slot range is since the installed release's (no fixed
    // maximum), with its description.
    // The descriptor fields ADR 0014 and the installed-build device default
    // add, and the serving tasks added for video and speech, are additive:
    // with them removed, the output is byte-for-byte what main returned.
    let plugins = registry();
    let projection = ProviderProjection::from_registry(&plugins);
    let outcome = crate::contract::RuntimeProvidersOutcome::from_registry(
        &projection.providers,
        &plugins,
        |_| true,
        None,
    );
    let mut actual = serde_json::to_value(outcome).unwrap();
    // The Tier 1 servers are providers added since: additive entries.
    actual["providers"]
        .as_array_mut()
        .unwrap()
        .retain(|provider| !matches!(provider["provider"].as_str(), Some("vllm" | "sglang")));
    for provider in actual["providers"].as_array_mut().unwrap() {
        let provider = provider.as_object_mut().unwrap();
        for added in [
            "display_name",
            "description",
            "engine_image",
            "engine_image_dark",
            "provider_mode_labels",
            "default_device_mode",
            "default_device_mode_reason",
        ] {
            provider.remove(added);
        }
        // Serving tasks added since then are additive values.
        if let Some(tasks) = provider
            .get_mut("serving_tasks")
            .and_then(serde_json::Value::as_array_mut)
        {
            tasks.retain(|task| {
                !matches!(
                    task.as_str(),
                    Some("video_generation" | "speech_generation" | "speech_recognition")
                )
            });
        }
    }
    let mut expected = fixture("get_runtime_providers.json");
    if !BASALT_EMBEDDED {
        expected["providers"]
            .as_array_mut()
            .unwrap()
            .retain(|provider| provider["provider"] != "basalt");
    }
    assert_eq!(actual, expected);
}

#[test]
fn get_runtime_providers_carries_each_plugins_labels_and_engine_image() {
    // These replace the desktop's own provider and mode label tables and its
    // shipped-icon map (ADR 0014 section 10), with the same values. Strata's
    // mark is new, with a separate image for the dark theme.
    let plugins = registry();
    let projection = ProviderProjection::from_registry(&plugins);
    let outcome = crate::contract::RuntimeProvidersOutcome::from_registry(
        &projection.providers,
        &plugins,
        |_| true,
        None,
    );
    let value = serde_json::to_value(outcome).unwrap();
    let presented: Vec<_> = value["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|provider| {
            (
                provider["provider"].as_str().unwrap().to_string(),
                provider["display_name"].as_str().unwrap().to_string(),
                provider["engine_image"].as_str().map(str::to_string),
                provider["engine_image_dark"].as_str().map(str::to_string),
                provider["provider_mode_labels"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|mode| {
                        format!(
                            "{}={}",
                            mode["provider_mode"].as_str().unwrap(),
                            mode["label"].as_str().unwrap()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(","),
            )
        })
        .collect();
    let row = |provider: &str, name: &str, image: Option<&str>, modes: &str| {
        (
            provider.to_string(),
            name.to_string(),
            image.map(str::to_string),
            None,
            modes.to_string(),
        )
    };
    let mut expected = vec![
        row(
            "ollama",
            "Ollama",
            Some("ollama-icon.svg"),
            "ollama_serve=Serve",
        ),
        row(
            "llama_cpp",
            "llama.cpp",
            Some("llama-cpp-icon.svg"),
            "llama_cpp_router=Router,llama_cpp_dedicated=Dedicated",
        ),
        row(
            "onnx_runtime",
            "ONNX Runtime",
            Some("onnx-runtime-icon.svg"),
            "onnx_serve=Serve",
        ),
        row(
            "torch",
            "Torch",
            Some("torch-icon.svg"),
            "torch_serve=Serve",
        ),
        row("trellis_cpp", "trellis.cpp", None, "trellis_serve=Serve"),
        row("sd_cpp", "stable-diffusion.cpp", None, "sd_serve=Serve"),
        (
            "strata".to_string(),
            "Strata".to_string(),
            Some("strata-icon.svg".to_string()),
            Some("strata-icon-dark.svg".to_string()),
            "strata_serve=Serve".to_string(),
        ),
    ];
    if BASALT_EMBEDDED {
        expected.push(row(
            "basalt",
            "Basalt",
            Some("basalt-icon.svg"),
            "basalt_serve=Serve",
        ));
    }
    expected.push(row(
        "vllm",
        "vLLM",
        Some("vllm-icon.svg"),
        "vllm_serve=Serve",
    ));
    expected.push(row(
        "sglang",
        "SGLang",
        Some("sglang-icon.svg"),
        "sglang_serve=Serve",
    ));
    assert_eq!(presented, expected);
}

#[test]
fn get_plugin_returns_the_former_plugin_files_minus_intel_mac_assets() {
    // `get_plugin_all.json` is each plugin's `get_plugin` result captured
    // from main before manifests, with the `darwin-amd64` `platformAssets`
    // entries removed (ADR 0014 phase 1 exit criteria).
    let registry = registry();
    let expected = fixture("get_plugin_all.json");
    for expected in expected.as_array().unwrap() {
        let id = expected["id"].as_str().unwrap();
        let Some(config) = registry.plugin_config(id) else {
            assert_eq!(id, "basalt", "{id} is missing");
            assert!(registry.get("basalt").is_none());
            continue;
        };
        assert_eq!(&serde_json::to_value(config).unwrap(), expected, "{id}");
    }
}

#[test]
fn get_plugins_lists_the_enabled_plugins_with_ties_in_registry_order() {
    let ids: Vec<_> = registry()
        .enabled_plugin_configs()
        .into_iter()
        .map(|config| (config.id, config.sidebar_priority))
        .collect();
    let mut expected = vec![
        ("ollama".to_string(), 20),
        ("llama-cpp".to_string(), 21),
        ("onnx-runtime".to_string(), 22),
        ("trellis-cpp".to_string(), 23),
    ];
    if BASALT_EMBEDDED {
        expected.push(("basalt".to_string(), 23));
    }
    expected.push(("sd-cpp".to_string(), 24));
    expected.push(("torch".to_string(), 25));
    expected.push(("strata".to_string(), 25));
    expected.push(("vllm".to_string(), 26));
    expected.push(("sglang".to_string(), 27));
    assert_eq!(ids, expected);
}

#[test]
fn storage_names_are_the_ones_pumas_already_persists() {
    for plugin in registry().inference_backends() {
        let backend = plugin.as_inference_backend().unwrap();
        let storage = backend.storage();
        let app = AppId::from_str(plugin.id()).unwrap();
        assert_eq!(app.as_str(), plugin.id());
        assert_eq!(
            storage.versions_dir,
            app.versions_dir_name(),
            "{}",
            plugin.id()
        );
        assert_eq!(
            backend.worker.base_port,
            Some(match app {
                // Base ports that `AppId::default_port` reports as 0 live in the
                // provider constructors, checked by the projection test.
                AppId::OnnxRuntime => 19080,
                AppId::TrellisCpp => 20080,
                AppId::SdCpp => 20180,
                AppId::Strata => 20280,
                AppId::Vllm => 20380,
                AppId::Sglang => 20480,
                other => other.default_port(),
            })
        );
        for alias in &storage.app_id_aliases {
            assert_eq!(AppId::from_str(alias), Some(app), "{alias}");
        }
    }
}

/// Every manifest in `launcher-data/plugins`, built or not on this target.
fn manifests_on_disk() -> Vec<PluginManifest> {
    let mut manifests = Vec::new();
    for entry in std::fs::read_dir(plugins_dir()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap().to_string();
        let json = std::fs::read_to_string(&path).unwrap();
        manifests.push(PluginManifest::decode(&name, &json).unwrap());
    }
    manifests
}

#[test]
fn every_cited_evidence_record_is_committed_and_the_legacy_one_matches_the_variants() {
    // Each record, with the (plugin, variant) pairs that cite it.
    let mut cited: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    let mut legacy_qualified = BTreeSet::new();
    for manifest in manifests_on_disk() {
        for variant in manifest.variants() {
            let Some(evidence) = &variant.evidence else {
                continue;
            };
            cited
                .entry(evidence.clone())
                .or_default()
                .insert((manifest.id().to_string(), variant.id.clone()));
            if evidence == "legacy-platform-qualification" {
                legacy_qualified
                    .insert((variant.os.as_str().to_string(), manifest.id().to_string()));
            }
        }
    }
    for (evidence, citing) in &cited {
        let path = plugins_dir()
            .join("evidence")
            .join(format!("{evidence}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("evidence {evidence}: {}: {error}", path.display()));
        let record: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["id"], serde_json::json!(evidence));
        // A record that names its plugin and variant names the one citing it.
        if let (Some(plugin), Some(variant)) =
            (record["plugin"].as_str(), record["variant"].as_str())
        {
            let named = (plugin.to_string(), variant.to_string());
            assert_eq!(
                citing,
                &BTreeSet::from([named]),
                "evidence {evidence} names the variant that cites it"
            );
        }
    }

    let path = plugins_dir().join("evidence/legacy-platform-qualification.json");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut recorded = BTreeSet::new();
    for (os, plugins) in record["qualified"].as_object().unwrap() {
        for plugin in plugins.as_array().unwrap() {
            recorded.insert((os.clone(), plugin.as_str().unwrap().to_string()));
        }
    }
    assert_eq!(
        legacy_qualified, recorded,
        "the variants citing the legacy record are the platforms it lists"
    );
}

#[test]
fn native_archive_sources_are_the_runtimes_pumas_installs_from_archives() {
    use pumas_library::plugins::manifest::InstallerStrategy;
    for manifest in manifests_on_disk() {
        let Some(backend) = manifest.as_inference_backend() else {
            continue;
        };
        let app = AppId::from_str(manifest.id()).unwrap();
        let declared = backend
            .release
            .sources
            .iter()
            .any(|source| source.installer == InstallerStrategy::NativeArchive);
        // Ollama installs through its own `install_ollama_binary`, which is
        // the native archive path in all but name: the publisher's digest
        // checked through the shared asset resolver, then extraction. Phase 3
        // folds it into the `native_archive` strategy (ADR 0014).
        let installs_from_archive = app.uses_native_archive_installer() || app == AppId::Ollama;
        assert_eq!(declared, installs_from_archive, "{}", manifest.id());
    }
}

#[test]
fn the_community_tokens_connector_is_never_an_inference_backend() {
    let registry = registry();
    let connector = registry.connector("community-tokens").expect("embedded");
    assert_eq!(connector.connector.network.id, "community-tokens");
    // Engine lookups, `get_plugin`, `get_plugins` and the provider projection
    // (runtime lists and engine choices) all leave it out.
    assert!(registry.get("community-tokens").is_none());
    assert!(registry.plugin_config("community-tokens").is_none());
    assert!(registry
        .enabled_plugin_configs()
        .iter()
        .all(|config| config.id != "community-tokens"));
    let projection = ProviderProjection::from_registry(&registry);
    assert!(projection.unavailable.is_empty());
    assert!(projection
        .providers
        .providers()
        .iter()
        .all(|behavior| behavior.managed_runtime_app_id != "community-tokens"));
    let descriptors = crate::contract::RuntimeProvidersOutcome::from_registry(
        &projection.providers,
        &registry,
        |_| true,
        None,
    );
    assert!(!serde_json::to_string(&descriptors)
        .unwrap()
        .contains("community-tokens"));
}

#[test]
fn the_community_tokens_evidence_records_the_tested_upstream_commit() {
    let manifest = registry();
    let connector = manifest.connector("community-tokens").unwrap();
    let source = &connector.release.sources[0];
    // Linux x86_64's qualified source build, and the Windows CI fixture
    // that is evidence for Pumas's Windows connector support.
    for (record, variant) in [
        ("linux-x86_64", "linux-x86_64"),
        ("windows-x86_64-connector", "windows-x86_64-ci-fixture"),
    ] {
        let path = plugins_dir().join(format!("evidence/community-tokens-{record}.json"));
        let record: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(record["variant"], variant);
        tested_upstream_commit(&record, source);
    }
}

fn tested_upstream_commit(
    record: &serde_json::Value,
    source: &pumas_library::plugins::manifest::ReleaseSource,
) {
    assert_eq!(record["plugin"], "community-tokens");
    assert_eq!(record["source"]["repo"], serde_json::json!(source.repo));
    assert_eq!(record["source"]["ref"], serde_json::json!(source.git_ref));
    // The manifest names a branch; the evidence names the full commit of it
    // that was built and tested, and the build's receipt agrees.
    let commit = record["source"]["commit"].as_str().unwrap();
    assert!(
        commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{commit}"
    );
    assert_eq!(record["receipt"]["commit"], record["source"]["commit"]);
    assert_eq!(record["receipt"]["repo"], record["source"]["repo"]);
    assert_eq!(record["receipt"]["ref"], record["source"]["ref"]);
}

#[test]
fn tier1_servers_share_one_adapter_launch_and_installer() {
    use pumas_library::plugins::manifest::InstallerStrategy;
    use pumas_library::providers::{ProviderBinaryLaunchTarget, ProviderServingAdapterKind};
    let projection = ProviderProjection::from_registry(&registry());
    let tier1: Vec<_> = projection
        .providers
        .providers()
        .into_iter()
        .filter(|behavior| {
            behavior.serving_adapter_kind == ProviderServingAdapterKind::OpenAiCompatible
        })
        .collect();
    let apps: Vec<_> = tier1
        .iter()
        .map(|behavior| behavior.managed_runtime_app_id.as_str())
        .collect();
    assert_eq!(apps, ["vllm", "sglang"]);
    for behavior in tier1 {
        let app = AppId::from_str(&behavior.managed_runtime_app_id).unwrap();
        assert!(app.uses_python_server_installer());
        assert!(behavior.openai_server.is_some());
        for mode in &behavior.provider_modes {
            assert_eq!(
                behavior.managed_launch_target(*mode),
                Some(
                    pumas_library::providers::ProviderManagedLaunchTarget::BinaryProcess(
                        ProviderBinaryLaunchTarget::OpenAiServer
                    )
                )
            );
        }
        // Every build installs into a managed venv from a Python index.
        let manifest = registry();
        let backend = manifest
            .get(app.as_str())
            .unwrap()
            .as_inference_backend()
            .unwrap();
        assert!(backend
            .release
            .sources
            .iter()
            .all(|source| source.installer == InstallerStrategy::PythonIndex && source.venv));
    }
    // vLLM runs on the GPU and the CPU; SGLang on NVIDIA GPUs.
    let modes = |app: &str| {
        projection
            .providers
            .providers()
            .into_iter()
            .find(|behavior| behavior.managed_runtime_app_id == app)
            .unwrap()
            .device_modes
            .clone()
    };
    use pumas_library::models::RuntimeDeviceMode::{Cpu, Gpu, SpecificDevice};
    assert_eq!(modes("vllm"), [Gpu, SpecificDevice, Cpu]);
    assert_eq!(modes("sglang"), [Gpu, SpecificDevice]);
    // SGLang compiles CUDA kernels on first use, so its build needs the
    // host's CUDA compiler; vLLM's wheels need no host program.
    let host_programs = |app: &str| -> Vec<String> {
        crate::plugins::openai_server_spec(app)
            .unwrap()
            .builds
            .iter()
            .flat_map(|build| {
                build
                    .host_programs
                    .iter()
                    .map(|needed| needed.program.clone())
            })
            .collect()
    };
    assert_eq!(host_programs("sglang"), ["nvcc"]);
    assert!(host_programs("vllm").is_empty());
    // Searched where Torch's CUDA discovery looks; the refusal is checked
    // against an empty home, so the test host's own toolkit does not matter.
    let mut sglang = crate::plugins::openai_server_spec("sglang").unwrap().builds[0].clone();
    let nvcc = &sglang.host_programs[0];
    assert_eq!(nvcc.home_variables, ["CUDA_HOME", "CUDA_PATH"]);
    assert_eq!(nvcc.directories, ["/usr/local/cuda/bin"]);
    assert_eq!(nvcc.provided_by, "the CUDA toolkit");
    let empty = tempfile::tempdir().unwrap();
    let home = empty.path().as_os_str().to_owned();
    let reason = sglang
        .host_program_refusal("SGLang", |name| (name == "CUDA_PATH").then(|| home.clone()))
        .unwrap();
    assert!(
        reason.starts_with("SGLang's cuda build needs nvcc"),
        "{reason}"
    );
    assert!(reason.contains("it is not in $CUDA_PATH/bin ("), "{reason}");
    assert!(
        reason.contains("Install the CUDA toolkit on this host (Pumas does not install it)"),
        "{reason}"
    );
    sglang.host_programs.clear();
    assert_eq!(sglang.host_program_refusal("SGLang", |_| None), None);
}

#[test]
fn only_an_adapter_with_prepared_files_code_may_declare_the_part() {
    let strata = std::fs::read_to_string(plugins_dir().join("strata.json")).unwrap();
    let manifest = PluginManifest::decode("strata.json", &strata).unwrap();
    let projected =
        ProviderBehavior::from_manifest(manifest.as_inference_backend().unwrap()).unwrap();
    assert!(projected.keeps_prepared_files);

    let llama = std::fs::read_to_string(plugins_dir().join("llama-cpp.json")).unwrap();
    let declared = llama.replace(
        r#""parts": ["placement", "variant_selection", "prepare_launch"]"#,
        r#""parts": ["placement", "variant_selection", "prepare_launch", "prepared_files"]"#,
    );
    assert_ne!(declared, llama);
    let manifest = PluginManifest::decode("llama-cpp.json", &declared).unwrap();
    let refusal =
        ProviderBehavior::from_manifest(manifest.as_inference_backend().unwrap()).unwrap_err();
    assert!(
        refusal.contains("prepared_files part that its adapter module does not have"),
        "{refusal}"
    );
}
