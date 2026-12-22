use super::*;

/// A minimal valid manifest; tests change one field at a time.
fn minimal() -> serde_json::Value {
    serde_json::json!({
        "manifestVersion": 1,
        "id": "example-engine",
        "displayName": "Example Engine",
        "description": "An example inference engine",
        "maintainer": "upstream",
        "license": {"spdx": "MIT", "source": "https://example.invalid/engine"},
        "release": {"sources": [{
            "id": "github", "kind": "github_release", "installer": "native_archive",
            "repo": "example/engine"
        }]},
        "variants": [{"id": "linux", "os": "linux", "qualification": "qualified",
                      "evidence": "example-linux"}],
        "worker": {"program": "upstream", "unload": "stop_process",
                   "modes": [{"id": "example_engine_serve", "label": "Serve"}]},
        "adapter": {"tier": "custom", "custom": {"id": "example-engine"},
                    "tasks": ["chat"], "endpoints": {"chat": "/v1/chat/completions"},
                    "modelIdPolicy": "library_model_id"}
    })
}

fn decode(value: &serde_json::Value) -> Result<PluginManifest, ManifestError> {
    PluginManifest::decode("example.json", &value.to_string())
}

fn reasons(value: &serde_json::Value) -> String {
    decode(value).unwrap_err().reason()
}

#[test]
fn a_minimal_manifest_decodes_with_every_default() {
    let manifest = decode(&minimal()).unwrap();
    assert_eq!(manifest.kind(), PluginKind::InferenceBackend);
    assert_eq!(manifest.id(), "example-engine");
    assert_eq!(manifest.provider_id().as_str(), "example_engine");
    let backend = manifest.as_inference_backend().unwrap();
    let storage = backend.storage();
    assert_eq!(storage.versions_dir, "example-engine-versions");
    assert_eq!(
        storage.active_version_marker,
        ".active-version-example-engine"
    );
    assert_eq!(storage.runtime_dir_segment, "example-engine");
    assert_eq!(
        backend.placement.device_modes,
        vec![RuntimeDeviceMode::Auto]
    );
    assert!(backend.access.managed);
    assert!(!backend.access.external.supported);
    assert_eq!(
        backend.adapter.gateway_alias_policy,
        ProviderGatewayAliasPolicy::LibraryModelId
    );
    // No presentation section: last in the list, disabled.
    let presentation = manifest.presentation();
    assert_eq!(presentation.sidebar_priority, i32::MAX);
    assert!(!presentation.enabled_by_default);
    // `/v1/models` is implied by any endpoint.
    assert_eq!(
        backend.gateway_endpoints(),
        vec![
            OpenAiGatewayEndpoint::Models,
            OpenAiGatewayEndpoint::ChatCompletions
        ]
    );
    assert!(backend.messages().uninitialized.contains("Example Engine"));
}

#[test]
fn a_manifest_without_legacy_fields_projects_a_default_plugin_config() {
    let mut value = minimal();
    value["release"]["sources"] = serde_json::json!([{
        "id": "pypi", "kind": "python_index", "installer": "python_index",
        "project": "example", "venv": true
    }]);
    value["presentation"] =
        serde_json::json!({"sidebarPriority": 7, "engineImage": "example-engine-icon.svg"});
    let config = decode(&value).unwrap().plugin_config().unwrap();
    assert_eq!(config.id, "example-engine");
    assert_eq!(config.display_name, "Example Engine");
    assert_eq!(config.installation_type, InstallationType::PythonVenv);
    assert_eq!(config.sidebar_priority, 7);
    assert!(config.enabled_by_default);
    assert!(config.connection.is_none());
    assert!(config.api.is_empty());
}

#[test]
fn a_dark_engine_image_is_presented_beside_the_light_one() {
    let mut value = minimal();
    value["presentation"] = serde_json::json!({
        "engineImage": "example-engine-icon.svg",
        "engineImageDark": "example-engine-icon-dark.png"
    });
    let presentation = decode(&value).unwrap().presentation();
    assert_eq!(
        presentation.engine_image.as_deref(),
        Some("example-engine-icon.svg")
    );
    assert_eq!(
        presentation.engine_image_dark.as_deref(),
        Some("example-engine-icon-dark.png")
    );
    assert_eq!(
        decode(&minimal()).unwrap().presentation().engine_image_dark,
        None
    );
}

#[test]
fn unknown_fields_are_rejected_at_every_level() {
    let mut top = minimal();
    top["launchScript"] = serde_json::json!("rm -rf /");
    assert!(reasons(&top).contains("launchScript"), "{}", reasons(&top));
    let mut nested = minimal();
    nested["worker"]["modes"][0]["shell"] = serde_json::json!(true);
    assert!(reasons(&nested).contains("shell"));
    let mut legacy = minimal();
    legacy["legacy"] = serde_json::json!({"installationType": "binary", "extra": 1});
    assert!(reasons(&legacy).contains("extra"));
    let mut legacy_nested = minimal();
    legacy_nested["legacy"] = serde_json::json!({
        "installationType": "binary",
        "connection": {"defaultPort": 1, "healthEndpont": "/health"},
        "api": {"list": {"endpoint": "/x", "bodyTemplate": {"free": 1}, "respons": {}}},
        "panelLayout": [{"type": "status", "config": {"free": 1}, "extra": 2}]
    });
    let reason = reasons(&legacy_nested);
    for field in [
        "legacy.connection.healthEndpont",
        "legacy.api.list.respons",
        "legacy.panelLayout[0].extra",
    ] {
        assert!(reason.contains(field), "{field}: {reason}");
    }
    assert!(!reason.contains("free"), "{reason}");
}

#[test]
fn legacy_request_paths_stay_on_the_workers_origin() {
    let mut value = minimal();
    value["legacy"] = serde_json::json!({
        "installationType": "binary",
        "connection": {"defaultPort": 1, "healthEndpoint": "@other.host/health"},
        "api": {
            "ok": {"endpoint": "/api/tags"},
            "host": {"endpoint": "@other.host/x"},
            "method": {"method": "DELETE", "endpoint": "/x"}
        }
    });
    let reason = reasons(&value);
    assert!(
        reason.contains("legacy.connection.healthEndpoint \"@other.host/health\""),
        "{reason}"
    );
    assert!(reason.contains("legacy.api.host.endpoint"), "{reason}");
    assert!(
        reason.contains("legacy.api.method.method \"DELETE\""),
        "{reason}"
    );
    assert!(!reason.contains("legacy.api.ok"), "{reason}");
}

#[test]
fn unsupported_versions_and_kinds_name_the_supported_set() {
    let mut version = minimal();
    version["manifestVersion"] = serde_json::json!(2);
    let reason = reasons(&version);
    assert!(
        reason.contains("manifestVersion 2 is not supported"),
        "{reason}"
    );
    assert!(reason.contains("[1]"), "{reason}");

    let mut missing = minimal();
    missing.as_object_mut().unwrap().remove("manifestVersion");
    assert!(reasons(&missing).contains("manifestVersion is required"));

    let mut kind = minimal();
    kind["kind"] = serde_json::json!("mcp_server");
    let reason = reasons(&kind);
    assert!(
        reason.contains("kind \"mcp_server\" is not supported"),
        "{reason}"
    );
    assert!(reason.contains("inference_backend"), "{reason}");
    assert!(reason.contains("connector"), "{reason}");

    let mut explicit = minimal();
    explicit["kind"] = serde_json::json!("inference_backend");
    assert!(decode(&explicit).is_ok());
}

#[test]
fn cross_field_rules_are_checked() {
    type Mutation = Box<dyn Fn(&mut serde_json::Value)>;
    let cases: Vec<(&str, Mutation)> = vec![
        (
            "endpoint",
            Box::new(|v| v["adapter"]["endpoints"]["rerank"] = "/v1/rerank".into()),
        ),
        (
            "which worker.modes does not declare",
            Box::new(|v| {
                v["placement"] =
                    serde_json::json!({"controls": {"context_size": {"modes": ["other_mode"]}}})
            }),
        ),
        (
            "must give its reason",
            Box::new(|v| {
                v["variants"][0] =
                    serde_json::json!({"id": "win", "os": "windows", "qualification": "planned"})
            }),
        ),
        (
            "must name its evidence record",
            Box::new(|v| {
                v["variants"][0].as_object_mut().unwrap().remove("evidence");
            }),
        ),
        (
            "Intel Mac",
            Box::new(|v| {
                v["variants"][0] = serde_json::json!({"id": "mac", "os": "macos", "arch": "x86_64",
                "qualification": "qualified", "evidence": "e"})
            }),
        ),
        (
            "declared twice",
            Box::new(|v| {
                let mode = v["worker"]["modes"][0].clone();
                v["worker"]["modes"].as_array_mut().unwrap().push(mode);
            }),
        ),
        (
            "must name its custom adapter",
            Box::new(|v| {
                v["adapter"].as_object_mut().unwrap().remove("custom");
            }),
        ),
        (
            "owner/name",
            Box::new(|v| v["release"]["sources"][0]["repo"] = "../escape".into()),
        ),
        (
            "one plain file name",
            Box::new(|v| v["storage"] = serde_json::json!({"versionsDir": "../outside"})),
        ),
        (
            "shipped file name",
            Box::new(|v| {
                v["presentation"] = serde_json::json!({"engineImage": "../../etc/passwd"})
            }),
        ),
        (
            "presentation.engineImageDark \"../dark.svg\" must be a shipped file name",
            Box::new(|v| {
                v["presentation"] = serde_json::json!({
                    "engineImage": "example-engine-icon.svg",
                    "engineImageDark": "../dark.svg"
                })
            }),
        ),
        (
            "engineImageDark needs an engineImage",
            Box::new(|v| {
                v["presentation"] =
                    serde_json::json!({"engineImageDark": "example-engine-icon-dark.svg"})
            }),
        ),
        ("lowercase ASCII", Box::new(|v| v["id"] = "Bad Id".into())),
        (
            "venv",
            Box::new(|v| v["release"]["sources"][0]["venv"] = true.into()),
        ),
    ];
    for (expected, mutate) in cases {
        let mut value = minimal();
        mutate(&mut value);
        let reason = reasons(&value);
        assert!(
            reason.contains(expected),
            "expected {expected:?} in {reason}"
        );
    }
}

#[test]
fn every_violation_is_reported_at_once() {
    let mut value = minimal();
    value["variants"][0]
        .as_object_mut()
        .unwrap()
        .remove("evidence");
    value["adapter"]["tasks"] = serde_json::json!(["embedding"]);
    let error = decode(&value).unwrap_err();
    assert_eq!(error.plugin_id.as_deref(), Some("example-engine"));
    assert_eq!(error.reasons.len(), 2, "{:?}", error.reasons);
}

#[test]
fn request_controls_follow_their_declared_modes_in_canonical_order() {
    let mut value = minimal();
    value["worker"]["modes"] = serde_json::json!([
        {"id": "example_engine_a", "label": "A"},
        {"id": "example_engine_b", "label": "B"}
    ]);
    value["placement"] = serde_json::json!({"controls": {
        "context_size": {},
        "gpu_layers": {"modes": ["example_engine_b"]},
        "device_mode": {"modes": ["example_engine_b"]}
    }});
    let manifest = decode(&value).unwrap();
    let backend = manifest.as_inference_backend().unwrap();
    let a = PluginModeId::parse("example_engine_a").unwrap();
    let b = PluginModeId::parse("example_engine_b").unwrap();
    assert_eq!(
        backend.request_controls(&a),
        vec![ServingRequestControl::ContextSize]
    );
    assert_eq!(
        backend.request_controls(&b),
        vec![
            ServingRequestControl::DeviceMode,
            ServingRequestControl::GpuLayers,
            ServingRequestControl::ContextSize
        ]
    );
}

/// The shipped vLLM manifest, a Tier 1 server; tests change one field.
fn tier1() -> serde_json::Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../launcher-data/plugins/vllm.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn a_tier1_manifest_projects_the_generic_adapter_and_its_server() {
    use crate::providers::openai_server::BuildDevice;
    use crate::providers::{ProviderBinaryLaunchTarget, ProviderServingAdapterKind};
    let manifest = decode(&tier1()).unwrap();
    let backend = manifest.as_inference_backend().unwrap();
    let behavior = crate::providers::ProviderBehavior::from_manifest(backend).unwrap();
    assert_eq!(
        behavior.serving_adapter_kind,
        ProviderServingAdapterKind::OpenAiCompatible
    );
    assert_eq!(
        behavior.managed_launch_target(crate::models::RuntimeProviderMode::VllmServe),
        Some(
            crate::providers::ProviderManagedLaunchTarget::BinaryProcess(
                ProviderBinaryLaunchTarget::OpenAiServer
            )
        )
    );
    assert_eq!(
        behavior.serving_placement_policy,
        crate::providers::ProviderServingPlacementPolicy::ContextOnly
    );
    let spec = behavior.openai_server.unwrap();
    assert_eq!(spec.launch.module, "vllm.entrypoints.openai.api_server");
    assert_eq!(
        spec.launch.context_size_args,
        ["--max-model-len", "{value}"]
    );
    let builds: Vec<_> = spec
        .builds
        .iter()
        .map(|build| (build.id.as_str(), build.device))
        .collect();
    assert_eq!(
        builds,
        [("cuda", BuildDevice::Cuda), ("cpu", BuildDevice::Cpu)]
    );
    let cpu = &spec.builds[1];
    assert_eq!(cpu.device_modes, [RuntimeDeviceMode::Cpu]);
    assert_eq!(cpu.preload, ["libiomp5.so"]);
    assert_eq!(
        cpu.source.release_asset.as_ref().unwrap().repo,
        "vllm-project/vllm"
    );
    assert_eq!(
        spec.platforms
            .iter()
            .filter(|platform| platform.qualified)
            .map(|platform| (platform.os.as_str(), platform.arch.as_deref()))
            .collect::<Vec<_>>(),
        [("linux", Some("x86_64"))]
    );
}

#[test]
fn a_tier1_manifest_breaking_a_launch_or_build_rule_is_refused_with_the_rule() {
    type Mutation = Box<dyn Fn(&mut serde_json::Value)>;
    let cases: Vec<(&str, Mutation)> = vec![
        (
            "needs worker.launch",
            Box::new(|v| {
                v["worker"].as_object_mut().unwrap().remove("launch");
                v["release"].as_object_mut().unwrap().remove("builds");
                v["placement"]["controls"] = serde_json::json!({"context_size": {}});
            }),
        ),
        (
            "may use only",
            Box::new(|v| v["worker"]["launch"]["args"][1] = "{model_path}".into()),
        ),
        (
            "must pass {alias}",
            Box::new(|v| {
                v["worker"]["launch"]["args"] =
                    serde_json::json!(["--model", "{model_dir}", "--port", "{port}"])
            }),
        ),
        (
            "may not set LD_PRELOAD",
            Box::new(|v| v["worker"]["launch"]["env"]["LD_PRELOAD"] = "/tmp/x.so".into()),
        ),
        (
            "may not set PYTHONPATH",
            Box::new(|v| v["worker"]["launch"]["env"]["PYTHONPATH"] = "/tmp".into()),
        ),
        (
            "may not set LD_AUDIT",
            Box::new(|v| v["worker"]["launch"]["env"]["LD_AUDIT"] = "/tmp/x.so".into()),
        ),
        (
            "may not set DO_NOT_TRACK",
            Box::new(|v| v["worker"]["launch"]["env"]["DO_NOT_TRACK"] = "0".into()),
        ),
        (
            "may not set HF_HUB_OFFLINE",
            Box::new(|v| v["worker"]["launch"]["env"]["HF_HUB_OFFLINE"] = "0".into()),
        ),
        (
            "ending in /",
            Box::new(|v| {
                v["release"]["sources"][0]["artifactOrigins"] =
                    serde_json::json!(["https://files.pythonhosted.org"])
            }),
        ),
        (
            "dotted Python module",
            Box::new(|v| v["worker"]["launch"]["pythonModule"] = "vllm entry".into()),
        ),
        (
            "must declare args that pass {value}",
            Box::new(|v| v["placement"]["controls"]["context_size"] = serde_json::json!({})),
        ),
        (
            "at least 0 and below 1",
            Box::new(|v| {
                v["worker"]["launch"]["memoryFraction"]["headroom"]["gpu"]["fraction"] = 1.0.into()
            }),
        ),
        (
            "names source \"nowhere\"",
            Box::new(|v| v["release"]["builds"][0]["source"] = "nowhere".into()),
        ),
        (
            "other than auto",
            Box::new(|v| v["release"]["builds"][0]["deviceModes"] = serde_json::json!(["auto"])),
        ),
        (
            "must be an https URL",
            Box::new(|v| {
                v["release"]["sources"][0]["artifactOrigins"] =
                    serde_json::json!(["http://files.pythonhosted.org/"])
            }),
        ),
        (
            "wheel name pattern",
            Box::new(|v| v["release"]["sources"][1]["asset"] = "vllm-*.tar.gz".into()),
        ),
        (
            "host program \"bin/nvcc\" must be a file name",
            Box::new(|v| {
                v["release"]["builds"][0]["hostPrograms"] = serde_json::json!([{"program": "nvcc", "purpose": "compiles kernels",
                    "providedBy": "the CUDA toolkit", "homeVariables": ["CUDA_HOME"],
                    "directories": ["/usr/local/cuda/bin"]}]);
                v["release"]["builds"][0]["hostPrograms"][0]["program"] = "bin/nvcc".into();
            }),
        ),
        (
            "needs a purpose and what provides it",
            Box::new(|v| {
                v["release"]["builds"][0]["hostPrograms"] = serde_json::json!([{"program": "nvcc", "purpose": "compiles kernels",
                    "providedBy": "the CUDA toolkit", "homeVariables": ["CUDA_HOME"],
                    "directories": ["/usr/local/cuda/bin"]}]);
                v["release"]["builds"][0]["hostPrograms"][0]["providedBy"] = " ".into();
            }),
        ),
        (
            "home variable \"MY_CUDA\" is not one owned runtimes inherit",
            Box::new(|v| {
                v["release"]["builds"][0]["hostPrograms"] = serde_json::json!([{"program": "nvcc", "purpose": "compiles kernels",
                    "providedBy": "the CUDA toolkit", "homeVariables": ["CUDA_HOME"],
                    "directories": ["/usr/local/cuda/bin"]}]);
                v["release"]["builds"][0]["hostPrograms"][0]["homeVariables"] =
                    serde_json::json!(["MY_CUDA"]);
            }),
        ),
        (
            "home variable \"cuda_home\" is not one owned runtimes inherit",
            Box::new(|v| {
                v["release"]["builds"][0]["hostPrograms"] = serde_json::json!([{"program": "nvcc",
                    "purpose": "compiles kernels", "providedBy": "the CUDA toolkit",
                    "homeVariables": ["cuda_home"]}]);
            }),
        ),
        (
            "directory \"cuda/bin\" must be absolute",
            Box::new(|v| {
                v["release"]["builds"][0]["hostPrograms"] = serde_json::json!([{"program": "nvcc", "purpose": "compiles kernels",
                    "providedBy": "the CUDA toolkit", "homeVariables": ["CUDA_HOME"],
                    "directories": ["/usr/local/cuda/bin"]}]);
                v["release"]["builds"][0]["hostPrograms"][0]["directories"] =
                    serde_json::json!(["cuda/bin"]);
            }),
        ),
        (
            "only read by an openai_compatible adapter",
            Box::new(|v| {
                v["adapter"]["tier"] = "custom".into();
                v["adapter"]["custom"] = serde_json::json!({"id": "vllm"});
            }),
        ),
    ];
    for (expected, mutate) in cases {
        let mut value = tier1();
        mutate(&mut value);
        let reason = PluginManifest::decode("vllm.json", &value.to_string())
            .unwrap_err()
            .reason();
        assert!(reason.contains(expected), "{expected}: {reason}");
    }
}
