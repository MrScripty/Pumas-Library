//! Managed runtime-profile launch spec derivation.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rand::RngExt;

use crate::model_library::ModelLibrary;
use crate::models::{
    RuntimeDeviceMode, RuntimeDeviceSettings, RuntimeEndpointUrl, RuntimeManagementMode,
    RuntimePort, RuntimeProfileConfig, RuntimeProfileId,
};
use crate::providers::{ProviderBehavior, ProviderRegistry};
use crate::serving::parallel_requests::{
    inherited_ollama_slots, llama_cpp_slot_args, AGENT_CLIENT_SLOTS, OLLAMA_NUM_PARALLEL_ENV,
};
use crate::{PumasError, Result};

use super::{
    RuntimeProfileBinaryLaunchKind, RuntimeProfileLaunchSpec, RuntimeProfileLaunchStrategy,
    RuntimeProfilesConfigFile,
};

const IMPLICIT_RUNTIME_PORT_SPAN: u16 = 10_000;

/// Environment variable carrying the Torch sidecar's API token.
pub const TORCH_API_TOKEN_ENV: &str = "PUMAS_TORCH_API_TOKEN";
/// Header every Torch sidecar request except `/health` must carry.
pub const TORCH_API_TOKEN_HEADER: &str = "x-pumas-torch-token";
/// Environment variable listing the roots Torch may load model files from.
/// Set at launch from the model library (see [`torch_model_roots`]).
pub const TORCH_MODEL_ROOTS_ENV: &str = "PUMAS_TORCH_MODEL_ROOTS";
/// Environment variable naming the directory Torch may write generation
/// outputs into: the generated-artifact store's staging root (ADR 0010).
pub const TORCH_OUTPUT_ROOT_ENV: &str = "PUMAS_TORCH_OUTPUT_ROOT";
/// Directory under `launcher-data` holding generated artifacts.
pub const GENERATED_ARTIFACTS_DIR_NAME: &str = "generated-artifacts";
/// Directory under the artifact store where runtimes write unpublished output.
pub const GENERATED_ARTIFACTS_STAGING_DIR_NAME: &str = ".staging";

/// A new generated-artifact identity: 32 lowercase hexadecimal characters.
pub fn new_generated_artifact_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// The generated-artifact store of a launcher data directory.
pub fn generated_artifacts_dir(launcher_data: &Path) -> PathBuf {
    launcher_data.join(GENERATED_ARTIFACTS_DIR_NAME)
}

/// Environment variable naming the launcher process the sidecar watches.
pub const TORCH_PARENT_PID_ENV: &str = "PUMAS_TORCH_PARENT_PID";

/// Random API token for Torch sidecars launched by this backend process.
///
/// It is generated once per backend process, never persisted, and reaches the
/// sidecar only through its environment (never argv). Every Torch sidecar this
/// process launches requires it, so a sidecar left by an earlier backend, or
/// any other local process, cannot drive the sidecar without it.
pub fn torch_api_token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| hex::encode(rand::rng().random::<[u8; 32]>()))
}

pub(super) fn derive_managed_profile_launch_specs(
    launcher_root: &Path,
    config: &RuntimeProfilesConfigFile,
    provider_registry: &ProviderRegistry,
) -> Result<Vec<RuntimeProfileLaunchSpec>> {
    let mut used_ports: HashMap<u16, RuntimeProfileId> = HashMap::new();
    let mut profiles = config
        .profiles
        .iter()
        .filter(|profile| profile.management_mode == RuntimeManagementMode::Managed)
        .collect::<Vec<_>>();
    profiles.sort_by(|left, right| left.profile_id.as_str().cmp(right.profile_id.as_str()));

    let mut specs = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let behavior = match provider_registry.get(profile.provider) {
            Some(behavior) => behavior,
            // Basalt profiles can persist when a build disables this provider.
            None if profile.provider == crate::models::RuntimeProviderId::Basalt => continue,
            None => {
                return Err(PumasError::InvalidParams {
                    message: "runtime profile provider is not registered".to_string(),
                })
            }
        };
        let port = match profile.port {
            Some(port) => {
                if let Some(existing_profile_id) = used_ports.get(&port.value()) {
                    return Err(PumasError::InvalidParams {
                        message: format!(
                            "runtime profile port collision: {} is already used by {}; choose a unique managed profile process port or leave the port blank for automatic allocation",
                            port.value(),
                            existing_profile_id.as_str()
                        ),
                    });
                }
                used_ports.insert(port.value(), profile.profile_id.clone());
                port
            }
            None => match profile.endpoint_url.as_ref().and_then(endpoint_port) {
                Some(port) => {
                    if let Some(existing_profile_id) = used_ports.get(&port.value()) {
                        return Err(PumasError::InvalidParams {
                            message: format!(
                                "runtime profile endpoint port collision: {} is already used by {}; choose a unique managed profile endpoint or leave the endpoint blank for automatic allocation",
                                port.value(),
                                existing_profile_id.as_str()
                            ),
                        });
                    }
                    used_ports.insert(port.value(), profile.profile_id.clone());
                    port
                }
                None => allocate_implicit_runtime_port(profile, behavior, &mut used_ports)?,
            },
        };
        let endpoint_url = match &profile.endpoint_url {
            Some(endpoint_url) => endpoint_url.clone(),
            None => endpoint_url_for_port(port)?,
        };
        let runtime_dir = managed_runtime_dir(
            launcher_root,
            &behavior.managed_runtime_path_segment,
            &profile.profile_id,
        );
        let launch_strategy = RuntimeProfileLaunchStrategy::for_profile(profile, behavior)?;
        // The options the runtime's manifest declares for its presets. A
        // stored value this registry does not declare (a plugin update
        // dropped it, or the registry has no manifest options) is refused
        // with the reason, never dropped silently.
        if let Some(reason) = crate::providers::preset_options::refusal(
            &behavior.preset_options,
            profile.provider_mode,
            profile.device.mode,
            &profile.options,
        ) {
            return Err(PumasError::InvalidParams {
                message: format!(
                    "runtime profile {} cannot launch: {reason}; edit the preset's options",
                    profile.profile_id.as_str()
                ),
            });
        }
        let preset = crate::providers::preset_options::launch_args(
            &behavior.preset_options,
            profile.provider_mode,
            profile.device.mode,
            &profile.options,
        );
        let mut extra_args = profile_runtime_extra_args(
            launcher_root,
            profile,
            &endpoint_url,
            port,
            launch_strategy,
        )?;
        extra_args.extend(preset.args);

        specs.push(RuntimeProfileLaunchSpec {
            profile_id: profile.profile_id.clone(),
            provider: profile.provider,
            provider_mode: profile.provider_mode,
            launch_strategy,
            endpoint_url: endpoint_url.clone(),
            port,
            extra_args,
            env_vars: profile_runtime_env_vars(
                profile,
                behavior,
                &endpoint_url,
                port,
                launch_strategy,
            )?,
            parallel_requests: launched_parallel_requests(profile, launch_strategy),
            pid_file: runtime_dir.join("runtime.pid"),
            log_file: runtime_dir.join("runtime.log"),
            // trellis.cpp answers `/health` while it listens, whatever its
            // weights; serving checks the files before publishing readiness.
            health_check_url: match health_path(profile, behavior) {
                Some(path) => RuntimeEndpointUrl::parse(format!(
                    "{}{path}",
                    endpoint_url.as_str().trim_end_matches('/')
                ))
                .map_err(|message| PumasError::InvalidParams { message })?,
                None => endpoint_url,
            },
            runtime_dir,
            device: profile.device.clone(),
            automatic_placement: preset.automatic_placement,
            host_slots: preset.host_slots,
            preset_choices: preset.choices,
            output_parsers: None,
        });
    }

    Ok(specs)
}

/// The path a managed profile's runtime answers health on, when it has one:
/// a Tier 1 server's declared path, else `/health` for the runtimes that
/// serve it.
fn health_path<'a>(
    profile: &RuntimeProfileConfig,
    behavior: &'a ProviderBehavior,
) -> Option<&'a str> {
    if let Some(spec) = &behavior.openai_server {
        return Some(spec.launch.health_path.as_str());
    }
    matches!(
        profile.provider,
        crate::models::RuntimeProviderId::Torch
            | crate::models::RuntimeProviderId::Basalt
            | crate::models::RuntimeProviderId::TrellisCpp
    )
    .then_some("/health")
}

fn allocate_implicit_runtime_port(
    profile: &RuntimeProfileConfig,
    behavior: &ProviderBehavior,
    used_ports: &mut HashMap<u16, RuntimeProfileId>,
) -> Result<RuntimePort> {
    let base_port = behavior.managed_runtime_base_port;
    let start_offset = implicit_port_offset(profile.profile_id.as_str());
    for step in 0..IMPLICIT_RUNTIME_PORT_SPAN {
        let offset =
            ((start_offset as u32 + step as u32) % IMPLICIT_RUNTIME_PORT_SPAN as u32) as u16;
        let candidate = base_port as u32 + 1 + offset as u32;
        if candidate > u16::MAX as u32 {
            continue;
        }
        let candidate = candidate as u16;
        if let std::collections::hash_map::Entry::Vacant(entry) = used_ports.entry(candidate) {
            entry.insert(profile.profile_id.clone());
            return RuntimePort::parse(candidate).map_err(|message| PumasError::InvalidParams {
                message: format!("invalid implicit runtime port: {message}"),
            });
        }
    }

    Err(PumasError::InvalidParams {
        message: format!(
            "no available implicit runtime ports for profile {}",
            profile.profile_id.as_str()
        ),
    })
}

fn implicit_port_offset(profile_id: &str) -> u16 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    profile_id.hash(&mut hasher);
    (hasher.finish() % IMPLICIT_RUNTIME_PORT_SPAN as u64) as u16
}

fn endpoint_url_for_port(port: RuntimePort) -> Result<RuntimeEndpointUrl> {
    RuntimeEndpointUrl::parse(format!("http://127.0.0.1:{}", port.value())).map_err(|message| {
        PumasError::InvalidParams {
            message: format!("invalid runtime endpoint URL: {message}"),
        }
    })
}

pub(super) fn endpoint_port(endpoint_url: &RuntimeEndpointUrl) -> Option<RuntimePort> {
    url::Url::parse(endpoint_url.as_str())
        .ok()
        .and_then(|url| url.port())
        .and_then(|port| RuntimePort::parse(port).ok())
}

fn profile_runtime_env_vars(
    profile: &RuntimeProfileConfig,
    behavior: &ProviderBehavior,
    endpoint_url: &RuntimeEndpointUrl,
    port: RuntimePort,
    launch_strategy: RuntimeProfileLaunchStrategy,
) -> Result<HashMap<String, String>> {
    let mut env_vars = HashMap::new();
    env_vars.insert(
        "PUMAS_RUNTIME_PROFILE_ID".to_string(),
        profile.profile_id.as_str().to_string(),
    );
    match launch_strategy {
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe) => {
            env_vars.insert("HF_HUB_OFFLINE".into(), "1".into());
            env_vars.insert("TRANSFORMERS_OFFLINE".into(), "1".into());
            env_vars.insert("PYTHONNOUSERSITE".into(), "1".into());
            env_vars.insert(TORCH_API_TOKEN_ENV.into(), torch_api_token().into());
            env_vars.insert(TORCH_PARENT_PID_ENV.into(), std::process::id().to_string());
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OllamaServe,
        ) => {
            env_vars.insert(
                "OLLAMA_HOST".to_string(),
                runtime_host_port(endpoint_url, port)?,
            );
            // Only a preset's count is written: unset, Ollama keeps its own
            // default, or the OLLAMA_NUM_PARALLEL it inherits from Pumas
            // (`OLLAMA_*` passes to owned children).
            if let Some(slots) = profile.scheduler.parallel_requests {
                env_vars.insert(OLLAMA_NUM_PARALLEL_ENV.to_string(), slots.to_string());
            }
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::OnnxHost) => {
            #[cfg(feature = "onnx-runtime")]
            {
                use crate::onnx_runtime::host_protocol;
                env_vars.insert(
                    host_protocol::TOKEN_ENV.into(),
                    host_protocol::host_api_token().into(),
                );
                env_vars.insert(
                    host_protocol::PARENT_PID_ENV.into(),
                    std::process::id().to_string(),
                );
            }
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OpenAiServer,
        ) => {
            // The server's own telemetry off and its hubs offline, as its
            // manifest declares, over the owned child environment (which
            // already turns third-party telemetry off and the Hub offline).
            // The interpreter is isolated (`-I`), so user site packages and
            // `PYTHON*` variables never reach it.
            if let Some(spec) = &behavior.openai_server {
                env_vars.extend(
                    spec.launch
                        .env
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone())),
                );
            }
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter
            | RuntimeProfileBinaryLaunchKind::LlamaCppDedicated
            | RuntimeProfileBinaryLaunchKind::BasaltServe
            | RuntimeProfileBinaryLaunchKind::TrellisServe
            | RuntimeProfileBinaryLaunchKind::SdServe
            | RuntimeProfileBinaryLaunchKind::StrataServe,
        )
        | RuntimeProfileLaunchStrategy::InProcessRuntime(_)
        | RuntimeProfileLaunchStrategy::ExternalOnly => {}
    }
    apply_device_visibility_env(&mut env_vars, profile);
    Ok(env_vars)
}

fn profile_runtime_extra_args(
    launcher_root: &Path,
    profile: &RuntimeProfileConfig,
    endpoint_url: &RuntimeEndpointUrl,
    port: RuntimePort,
    launch_strategy: RuntimeProfileLaunchStrategy,
) -> Result<Vec<String>> {
    match launch_strategy {
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe) => {
            // Profile arguments replace the default Torch launch arguments.
            // The sidecar comes from this Pumas, never from the runtime, and
            // `-B` keeps every instance from writing next to the shared scripts.
            let entry = super::torch_sidecar::torch_sidecar_entry(launcher_root);
            let mut args = vec!["-B".to_string(), entry.to_string_lossy().into_owned()];
            args.extend(runtime_listener_args(endpoint_url, port)?);
            Ok(args)
        }

        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OllamaServe,
        ) => Ok(Vec::new()),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
        ) => {
            let mut args = runtime_listener_args(endpoint_url, port)?;
            args.extend([
                "--models-dir".to_string(),
                llama_cpp_router_models_dir(launcher_root)
                    .to_string_lossy()
                    .to_string(),
            ]);
            apply_llama_cpp_device_args(&mut args, profile);
            if let Some(slots) = launched_parallel_requests(profile, launch_strategy) {
                // Each model's context comes from its preset entry, so the
                // router's slots share it (see `parallel_requests`).
                args.extend(llama_cpp_slot_args(slots, None));
            }
            Ok(args)
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
        ) => {
            let mut args = runtime_listener_args(endpoint_url, port)?;
            apply_llama_cpp_device_args(&mut args, profile);
            Ok(args)
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::OnnxHost) => {
            // The host derives its execution provider from the installed
            // build it loads and this device mode.
            let mut args = runtime_listener_args(endpoint_url, port)?;
            args.extend([
                "--onnx-device-mode".to_string(),
                onnx_device_mode_arg(profile.device.mode).to_string(),
            ]);
            Ok(args)
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::BasaltServe,
        ) => {
            // No `--gpu`: the profile's device visibility selects the card
            // (see `basalt_distribution::prepare_launch`). The slot flags are
            // added at launch in the form the installed release declares.
            let mut args = vec!["-B".into(), "-m".into(), "serve.server".into()];
            args.extend(runtime_listener_args(endpoint_url, port)?);
            args.extend(["--vision".into(), "dynamic".into()]);
            Ok(args)
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::TrellisServe,
        ) => {
            // `--models` is added per model at launch. The CPU path is not a
            // serving mode: the server refuses to fall back to it.
            let mut args = runtime_listener_args(endpoint_url, port)?;
            args.push("--require-gpu".to_string());
            Ok(args)
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::SdServe) => {
            // The component, memory and access arguments are added per model
            // at launch. `sd-server` names its listener options differently.
            Ok(vec![
                "--listen-ip".to_string(),
                runtime_host(endpoint_url)?.to_string(),
                "--listen-port".to_string(),
                port.value().to_string(),
            ])
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::StrataServe,
        ) => {
            // `strata serve` runs Strata's API server and engine in the
            // foreground. The run configuration and the ready file are added
            // per model at launch; `--offline` keeps the server from fetching
            // remote images or starting tool processes.
            let mut args = vec!["serve".to_string(), "--offline".to_string()];
            args.extend(runtime_listener_args(endpoint_url, port)?);
            Ok(args)
        }
        // The module, model, alias and listener arguments are rendered per
        // model at launch from the plugin's declaration, before the preset's.
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OpenAiServer,
        ) => Ok(Vec::new()),
        RuntimeProfileLaunchStrategy::InProcessRuntime(_) => Ok(Vec::new()),
        RuntimeProfileLaunchStrategy::ExternalOnly => Ok(Vec::new()),
    }
}

/// The slots a managed profile's runtime is launched with per model: the
/// preset's setting, else the runtime's default (see `parallel_requests`).
/// Ollama's default is the `OLLAMA_NUM_PARALLEL` Pumas itself was started
/// with, as Ollama would have read it, else Ollama's own 1.
/// A dedicated llama.cpp launch keeps the preset's setting here and settles
/// the count when its model and context are known. `None` where Pumas does
/// not set the slots.
fn launched_parallel_requests(
    profile: &RuntimeProfileConfig,
    launch_strategy: RuntimeProfileLaunchStrategy,
) -> Option<u32> {
    launched_parallel_requests_with(profile, launch_strategy, inherited_ollama_slots())
}

fn launched_parallel_requests_with(
    profile: &RuntimeProfileConfig,
    launch_strategy: RuntimeProfileLaunchStrategy,
    inherited_ollama: Option<u32>,
) -> Option<u32> {
    let preset = profile.scheduler.parallel_requests;
    match launch_strategy {
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
        ) => Some(preset.unwrap_or(AGENT_CLIENT_SLOTS)),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
        ) => preset,
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OllamaServe,
        ) => Some(preset.or(inherited_ollama).unwrap_or(1)),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::BasaltServe,
        ) => Some(preset.unwrap_or(1)),
        _ => None,
    }
}

/// The `--onnx-device-mode` spelling of a profile's device mode.
pub fn onnx_device_mode_arg(mode: RuntimeDeviceMode) -> &'static str {
    match mode {
        RuntimeDeviceMode::Auto => "auto",
        RuntimeDeviceMode::Cpu => "cpu",
        RuntimeDeviceMode::Gpu => "gpu",
        RuntimeDeviceMode::Hybrid => "hybrid",
        RuntimeDeviceMode::SpecificDevice => "specific_device",
    }
}

/// Parse an `--onnx-device-mode` value.
pub fn parse_onnx_device_mode(value: &str) -> Option<RuntimeDeviceMode> {
    [
        RuntimeDeviceMode::Auto,
        RuntimeDeviceMode::Cpu,
        RuntimeDeviceMode::Gpu,
        RuntimeDeviceMode::Hybrid,
        RuntimeDeviceMode::SpecificDevice,
    ]
    .into_iter()
    .find(|mode| onnx_device_mode_arg(*mode) == value)
}

static ONNX_HOST_EXECUTABLE: OnceLock<PathBuf> = OnceLock::new();

/// Register the executable that runs ONNX hosts (`pumas-rpc --onnx-host`).
///
/// The RPC server registers its own executable at startup. An embedding
/// application that registers none cannot launch ONNX Runtime profiles, and
/// such a launch is refused with that reason.
pub fn register_onnx_host_executable(executable: PathBuf) -> Result<()> {
    let registered = ONNX_HOST_EXECUTABLE.get_or_init(|| executable.clone());
    if registered != &executable {
        return Err(PumasError::InvalidParams {
            message: format!(
                "an ONNX host executable is already registered: {}",
                registered.display()
            ),
        });
    }
    Ok(())
}

#[cfg(feature = "onnx-runtime")]
pub(crate) fn onnx_host_executable() -> Option<&'static Path> {
    ONNX_HOST_EXECUTABLE.get().map(PathBuf::as_path)
}

fn runtime_listener_args(
    endpoint_url: &RuntimeEndpointUrl,
    port: RuntimePort,
) -> Result<Vec<String>> {
    Ok(vec![
        "--host".to_string(),
        runtime_host(endpoint_url)?.to_string(),
        "--port".to_string(),
        port.value().to_string(),
    ])
}

fn apply_llama_cpp_device_args(args: &mut Vec<String>, profile: &RuntimeProfileConfig) {
    args.extend(llama_cpp_device_selection_args(&profile.device));
    if let Some(gpu_layers) = llama_cpp_gpu_layers_arg(&profile.device) {
        args.extend(["--n-gpu-layers".to_string(), gpu_layers.to_string()]);
    }
    if let Some(layers) = llama_cpp_cpu_moe_layers_arg(&profile.device) {
        args.extend(["--n-cpu-moe".to_string(), layers.to_string()]);
    }

    if let Some(tensor_split) = &profile.device.tensor_split {
        if !tensor_split.is_empty() {
            args.extend([
                "--tensor-split".to_string(),
                tensor_split
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ]);
        }
    }
}

/// `--device none` for a CPU placement: llama-server then uses no backend
/// device at all, so a Vulkan, Metal, SYCL or OpenCL build cannot offload
/// either (`-ngl 0` and the CUDA/HIP visibility variables alone do not stop
/// those). Other placements leave llama.cpp's device choice alone.
pub(crate) fn llama_cpp_device_selection_args(device: &RuntimeDeviceSettings) -> Vec<String> {
    match device.mode {
        RuntimeDeviceMode::Cpu => vec!["--device".to_string(), "none".to_string()],
        _ => Vec::new(),
    }
}

pub(crate) fn llama_cpp_gpu_layers_arg(device: &RuntimeDeviceSettings) -> Option<i32> {
    match device.mode {
        RuntimeDeviceMode::Cpu => Some(0),
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => {
            Some(device.gpu_layers.unwrap_or(-1))
        }
        RuntimeDeviceMode::Auto | RuntimeDeviceMode::Hybrid => device.gpu_layers,
    }
}

/// `--n-cpu-moe` for a placement that sets it; a CPU placement keeps every
/// weight in system memory anyway.
pub(crate) fn llama_cpp_cpu_moe_layers_arg(device: &RuntimeDeviceSettings) -> Option<u32> {
    match device.mode {
        RuntimeDeviceMode::Cpu => None,
        _ => device.cpu_moe_layers,
    }
}

fn llama_cpp_router_models_dir(launcher_root: &Path) -> PathBuf {
    launcher_root.join("shared-resources").join("models")
}

/// The roots the Torch sidecar may load model files from, joined for
/// `PUMAS_TORCH_MODEL_ROOTS`: the library's own root, the payload root of
/// every online registered library volume, plus the directory of every
/// external-reference model the library knows about at launch.
///
/// The set is read once per launch. A model imported by external reference
/// while Torch runs is refused (with that reason) until the Torch profile is
/// restarted, which reads the set again.
pub(crate) async fn torch_model_roots(library: &ModelLibrary) -> Result<String> {
    let external = serde_json::to_value(crate::models::StorageKind::ExternalReference)
        .map_err(|err| PumasError::Other(format!("storage kind serialization failed: {err}")))?;
    let mut roots = vec![library.library_root().to_path_buf()];
    // Weights on other volumes resolve through placed links into those volumes.
    roots.extend(library.online_volume_payload_roots());
    for record in library.list_models().await? {
        if record.metadata.get("storage_kind") != Some(&external) {
            continue;
        }
        let Some(entry) = record
            .metadata
            .get("entry_path")
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let entry = PathBuf::from(entry);
        let is_file = tokio::fs::metadata(&entry)
            .await
            .is_ok_and(|metadata| metadata.is_file());
        roots.push(match (is_file, entry.parent()) {
            (true, Some(parent)) => parent.to_path_buf(),
            _ => entry,
        });
    }
    join_model_roots(roots)
}

/// Join roots for the sidecar, dropping duplicates and roots nested in another.
///
/// A root the platform cannot place in a path list (it contains the list
/// separator) or that is not Unicode is skipped with a warning; Torch then
/// refuses models under it with a reason instead of the launch failing.
///
/// Roots are passed in their ordinary form: Python compares the model path it
/// resolves (`C:\...`) with each root by components, so a canonical Windows
/// root (`\\?\C:\...`) would refuse every library model.
fn join_model_roots(roots: Vec<PathBuf>) -> Result<String> {
    let mut roots = roots
        .iter()
        .map(|root| crate::platform::child_process_path(root))
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    let covered = |root: &PathBuf, all: &[PathBuf]| {
        all.iter()
            .any(|other| other != root && root.starts_with(other))
    };
    let kept = roots
        .iter()
        .filter(|root| !covered(root, &roots))
        .filter(|root| {
            let usable = root.to_str().is_some() && std::env::join_paths([root]).is_ok();
            if !usable {
                tracing::warn!(
                    root = %root.display(),
                    "model root cannot be passed to Torch; models under it will be refused"
                );
            }
            usable
        })
        .collect::<Vec<_>>();
    let joined = std::env::join_paths(kept).map_err(|err| PumasError::InvalidParams {
        message: format!("library model roots cannot be passed to Torch: {err}"),
    })?;
    joined.into_string().map_err(|_| PumasError::InvalidParams {
        message: "library model roots are not valid Unicode".to_string(),
    })
}

fn runtime_host(endpoint_url: &RuntimeEndpointUrl) -> Result<String> {
    let parsed =
        url::Url::parse(endpoint_url.as_str()).map_err(|err| PumasError::InvalidParams {
            message: format!("invalid runtime endpoint URL: {err}"),
        })?;
    parsed
        .host_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| PumasError::InvalidParams {
            message: "runtime endpoint URL must include a host".to_string(),
        })
}

fn runtime_host_port(endpoint_url: &RuntimeEndpointUrl, port: RuntimePort) -> Result<String> {
    let host = runtime_host(endpoint_url)?;
    Ok(format!("{host}:{}", port.value()))
}

/// The device-visibility variables a CPU profile sets empty, so that no GPU
/// backend of the runtime sees a device: CUDA, ROCm/HIP and ggml's Vulkan
/// backend (`GGML_VK_VISIBLE_DEVICES`; an empty list leaves ggml with no
/// Vulkan device, checked with `llama-server --list-devices`). Intel's SYCL
/// selector is not set: an empty `ONEAPI_DEVICE_SELECTOR` is not verified to
/// hide every device, so only the listed backends are known to stay off the
/// GPU.
pub(crate) const CPU_HIDDEN_DEVICE_VARIABLES: [&str; 4] = [
    "CUDA_VISIBLE_DEVICES",
    "HIP_VISIBLE_DEVICES",
    "ROCR_VISIBLE_DEVICES",
    "GGML_VK_VISIBLE_DEVICES",
];

/// Hide every GPU the listed backends could use from a CPU launch.
pub(crate) fn hide_gpus_for_cpu(env_vars: &mut HashMap<String, String>) {
    for variable in CPU_HIDDEN_DEVICE_VARIABLES {
        env_vars.insert(variable.to_string(), String::new());
    }
}

fn apply_device_visibility_env(
    env_vars: &mut HashMap<String, String>,
    profile: &RuntimeProfileConfig,
) {
    match profile.device.mode {
        RuntimeDeviceMode::Cpu => hide_gpus_for_cpu(env_vars),
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => {
            if let Some(device_id) = profile.device.device_id.as_deref() {
                env_vars.insert("CUDA_VISIBLE_DEVICES".to_string(), device_id.to_string());
                // Number CUDA devices in PCI bus order, as the driver's own
                // tools (and Pumas's GPU readings) do, so a device id names
                // the same GPU everywhere.
                env_vars.insert("CUDA_DEVICE_ORDER".to_string(), "PCI_BUS_ID".to_string());
                env_vars.insert("HIP_VISIBLE_DEVICES".to_string(), device_id.to_string());
                env_vars.insert("ROCR_VISIBLE_DEVICES".to_string(), device_id.to_string());
            }
        }
        RuntimeDeviceMode::Auto | RuntimeDeviceMode::Hybrid => {}
    }
}

#[cfg(test)]
mod gated_provider_tests {
    use super::*;
    use crate::models::{RuntimeProviderId, RuntimeProviderMode};

    #[test]
    fn an_unregistered_basalt_profile_does_not_block_other_profiles() {
        let mut config = RuntimeProfilesConfigFile::default_seed();
        let mut basalt = config.profiles[0].clone();
        basalt.profile_id = RuntimeProfileId::parse("basalt-disabled").unwrap();
        basalt.provider = RuntimeProviderId::Basalt;
        basalt.provider_mode = RuntimeProviderMode::BasaltServe;
        config.profiles.push(basalt);
        let registry = ProviderRegistry::from_behaviors([ProviderBehavior::ollama()]);

        let specs =
            derive_managed_profile_launch_specs(Path::new("/fixture"), &config, &registry).unwrap();

        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].provider, RuntimeProviderId::Ollama);
        assert_eq!(config.profiles.len(), 2);
    }
}

#[cfg(test)]
mod torch_tests {
    use super::*;
    use crate::models::{RuntimeProviderId, RuntimeProviderMode};

    #[test]
    fn torch_profile_uses_managed_python_entry_health_and_offline_assets() {
        let mut config = RuntimeProfilesConfigFile::default_seed();
        let profile = &mut config.profiles[0];
        profile.provider = RuntimeProviderId::Torch;
        profile.provider_mode = RuntimeProviderMode::TorchServe;
        profile.device.mode = RuntimeDeviceMode::Hybrid;
        profile.endpoint_url = None;
        profile.port = None;
        let specs = derive_managed_profile_launch_specs(
            Path::new("/fixture"),
            &config,
            &ProviderRegistry::builtin(),
        )
        .unwrap();
        let [spec] = specs.as_slice() else {
            panic!("expected one managed profile")
        };
        // The entry is this Pumas's sidecar, shared by every runtime version.
        let entry = super::super::torch_sidecar::torch_sidecar_entry(Path::new("/fixture"));
        assert!(entry.starts_with("/fixture/launcher-data/torch-sidecar"));
        assert_eq!(
            &spec.extra_args[..2],
            &["-B".to_string(), entry.to_string_lossy().into_owned()]
        );
        assert!(spec.extra_args.contains(&"--port".into()));
        assert!(spec.health_check_url.as_str().ends_with("/health"));
        assert_eq!(
            spec.env_vars.get("HF_HUB_OFFLINE").map(String::as_str),
            Some("1")
        );
        // The owned child environment turns Hub kernels and Diffusers remote
        // code off; the sidecar's own variables, applied on top, keep that.
        for (name, value) in crate::platform::child_environment::third_party_library_environment() {
            assert!(
                spec.env_vars.get(name).is_none_or(|set| set == value),
                "the Torch launch spec overrides {name}"
            );
        }
        assert!(spec
            .pid_file
            .starts_with("/fixture/launcher-data/runtime-profiles/torch"));
        // The sidecar's token, model confinement and parent watchdog arrive
        // through the environment; the token never appears in argv.
        let token = spec.env_vars.get(TORCH_API_TOKEN_ENV).expect("API token");
        assert_eq!(token, torch_api_token());
        assert_eq!(token.len(), 64);
        assert!(!spec
            .extra_args
            .iter()
            .any(|arg| arg.contains(token.as_str())));
        // Model roots come from the library at launch, not from the spec.
        assert!(!spec.env_vars.contains_key(TORCH_MODEL_ROOTS_ENV));
        assert_eq!(
            spec.env_vars.get(TORCH_PARENT_PID_ENV),
            Some(&std::process::id().to_string())
        );

        // Exercise both production argument builders against real Python imports.
        // The fixture substitutes the sidecar and package code, not the launch
        // arguments: the entry runs from the shared sidecar directory while the
        // working directory is the runtime's own.
        let mut changed_routes = Vec::new();
        let launcher = tempfile::tempdir().unwrap();
        let profile_spec = derive_managed_profile_launch_specs(
            launcher.path(),
            &config,
            &ProviderRegistry::builtin(),
        )
        .unwrap()
        .remove(0);
        let entry = super::super::torch_sidecar::torch_sidecar_entry(launcher.path());
        let sidecar = entry.parent().unwrap();
        std::fs::create_dir_all(sidecar).unwrap();
        std::fs::write(
            sidecar.join("sidecar_dependency.py"),
            "import launch_dependency\nVALUE = launch_dependency.VALUE\n",
        )
        .unwrap();
        std::fs::write(
            &entry,
            "import sidecar_dependency\nassert sidecar_dependency.VALUE == 42\n",
        )
        .unwrap();
        for (route, args) in [
            (
                "version",
                crate::process::BinaryLaunchConfig::torch("fixture", "/fixture", &entry).extra_args,
            ),
            ("profile", profile_spec.extra_args.clone()),
        ] {
            let runtime = tempfile::tempdir().unwrap();
            let packages = runtime.path().join("site-packages");
            std::fs::create_dir(&packages).unwrap();
            std::fs::write(packages.join("launch_dependency.py"), "VALUE = 42\n").unwrap();
            let status =
                std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
                    .args(args)
                    .envs(&spec.env_vars)
                    .env("PYTHONPATH", &packages)
                    .env_remove("PYTHONDONTWRITEBYTECODE")
                    .env_remove("PYTHONPYCACHEPREFIX")
                    .current_dir(runtime.path())
                    .status()
                    .expect("Torch launch regression requires Python");
            assert!(status.success(), "{route} launch failed");
            if packages.join("__pycache__").exists() || sidecar.join("__pycache__").exists() {
                changed_routes.push(route);
            }
        }
        assert!(
            changed_routes.is_empty(),
            "Torch launches wrote bytecode into packages or the shared sidecar: {changed_routes:?}"
        );
    }

    #[tokio::test]
    async fn torch_model_roots_admit_library_and_external_models_only() {
        use crate::models::{BundleFormat, ModelMetadata, StorageKind};

        let temp = tempfile::tempdir().unwrap();
        let library_root = temp.path().join("library");
        let library = ModelLibrary::new(&library_root).await.unwrap();
        let external = temp.path().join("external").join("bundle");
        std::fs::create_dir_all(&external).unwrap();
        std::fs::write(external.join("model_index.json"), "{}").unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let model_dir = library.build_model_path("diffusion", "test", "external-bundle");
        std::fs::create_dir_all(&model_dir).unwrap();
        let metadata = ModelMetadata {
            schema_version: Some(2),
            model_id: Some("diffusion/test/external-bundle".to_string()),
            family: Some("test".to_string()),
            model_type: Some("diffusion".to_string()),
            official_name: Some("external-bundle".to_string()),
            cleaned_name: Some("external-bundle".to_string()),
            source_path: Some(external.display().to_string()),
            entry_path: Some(external.display().to_string()),
            storage_kind: Some(StorageKind::ExternalReference),
            bundle_format: Some(BundleFormat::DiffusersDirectory),
            ..Default::default()
        };
        library.save_metadata(&model_dir, &metadata).await.unwrap();
        library
            .upsert_index_from_metadata(&model_dir, &metadata)
            .unwrap();

        let roots = torch_model_roots(&library).await.unwrap();
        let listed = std::env::split_paths(&roots).collect::<Vec<_>>();
        // Roots reach the sidecar in their ordinary form (no `\\?\` prefix on
        // Windows; see join_model_roots), so compare in that form.
        assert!(listed.contains(&crate::platform::child_process_path(library.library_root())));
        assert!(listed.contains(&crate::platform::child_process_path(&external)));

        // The sidecar's own validator accepts the library and external model
        // and refuses a path outside both.
        let torch_server = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../torch-server");
        let check = "import sys, validation\n\
for path in sys.argv[1:3]: validation.validate_model_path(path)\n\
try:\n    validation.validate_model_path(sys.argv[3])\n\
except ValueError as error:\n    assert 'approved model root' in str(error), error\n\
else:\n    raise SystemExit('outside path was accepted')\n";
        // On Windows the library's model directory is canonical (`\\?\C:\...`)
        // while the roots are ordinary; the validator must accept it.
        let output = std::process::Command::new(if cfg!(windows) { "python" } else { "python3" })
            .args(["-B", "-c", check])
            .arg(&model_dir)
            .arg(external.join("model_index.json"))
            .arg(&outside)
            .env(TORCH_MODEL_ROOTS_ENV, &roots)
            .current_dir(&torch_server)
            .output()
            .expect("model root regression requires Python");
        assert!(
            output.status.success(),
            "validation.py refused the model roots ({}): roots={roots:?} model_dir={} \
             external={}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            model_dir.display(),
            external.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    fn joined_model_roots_drop_duplicates_and_nested_roots() {
        let joined = join_model_roots(vec![
            PathBuf::from("/library"),
            PathBuf::from("/library/nested"),
            PathBuf::from("/external/a"),
            PathBuf::from("/external/a"),
        ])
        .unwrap();
        assert_eq!(
            std::env::split_paths(&joined).collect::<Vec<_>>(),
            vec![PathBuf::from("/external/a"), PathBuf::from("/library")]
        );
    }

    #[cfg(windows)]
    #[test]
    fn joined_model_roots_reach_the_sidecar_in_their_ordinary_form() {
        let joined =
            join_model_roots(vec![PathBuf::from(r"\\?\C:\Pumas\shared-resources\models")]).unwrap();
        assert_eq!(joined, r"C:\Pumas\shared-resources\models");
    }
}

#[cfg(all(test, feature = "onnx-runtime"))]
mod onnx_host_tests {
    use super::*;
    use crate::models::{RuntimeProviderId, RuntimeProviderMode};
    use crate::onnx_runtime::host_protocol;

    #[test]
    fn onnx_profile_launches_its_host_with_device_mode_token_and_parent_watch() {
        let mut config = RuntimeProfilesConfigFile::default_seed();
        let profile = &mut config.profiles[0];
        profile.provider = RuntimeProviderId::OnnxRuntime;
        profile.provider_mode = RuntimeProviderMode::OnnxServe;
        profile.device.mode = RuntimeDeviceMode::Gpu;
        profile.endpoint_url = None;
        profile.port = None;
        let specs = derive_managed_profile_launch_specs(
            Path::new("/fixture"),
            &config,
            &ProviderRegistry::builtin(),
        )
        .unwrap();
        let [spec] = specs.as_slice() else {
            panic!("expected one managed profile")
        };
        assert_eq!(
            spec.launch_strategy,
            RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::OnnxHost)
        );
        let args = &spec.extra_args;
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--onnx-device-mode", "gpu"]));
        assert!(args.contains(&"--port".into()));
        assert!(spec
            .pid_file
            .starts_with("/fixture/launcher-data/runtime-profiles/onnx-runtime"));
        let token = spec.env_vars.get(host_protocol::TOKEN_ENV).expect("token");
        assert_eq!(token, host_protocol::host_api_token());
        assert!(!args.iter().any(|arg| arg.contains(token.as_str())));
        assert_eq!(
            spec.env_vars.get(host_protocol::PARENT_PID_ENV),
            Some(&std::process::id().to_string())
        );

        // The launch config adds the installed version the host loads.
        let config = crate::process::BinaryLaunchConfig::onnx_host(
            "v1.31.1+cuda12",
            "/fixture/onnx-runtime-versions/v1.31.1+cuda12",
            "/fixture/bin/pumas-rpc",
        );
        assert_eq!(config.command.as_deref(), Some(host_protocol::HOST_FLAG));
        assert_eq!(
            config
                .env_vars
                .get(host_protocol::RUNTIME_VERSION_ENV)
                .map(String::as_str),
            Some("v1.31.1+cuda12")
        );
        assert!(config.env_vars.contains_key(host_protocol::RUNTIME_DIR_ENV));
        assert_eq!(
            config
                .env_vars
                .get(host_protocol::ORT_DISABLE_TELEMETRY_ENV)
                .map(String::as_str),
            Some("1")
        );
        for mode in [
            RuntimeDeviceMode::Auto,
            RuntimeDeviceMode::Cpu,
            RuntimeDeviceMode::Gpu,
            RuntimeDeviceMode::Hybrid,
            RuntimeDeviceMode::SpecificDevice,
        ] {
            assert_eq!(
                parse_onnx_device_mode(onnx_device_mode_arg(mode)),
                Some(mode)
            );
        }
    }

    #[test]
    fn an_onnx_host_searches_the_cuda_libraries_installed_with_its_version() {
        use crate::onnx_runtime_distribution as distribution;
        let temp = tempfile::TempDir::new().unwrap();
        let version_dir = temp.path().join("v1.31.1+cuda12");
        std::fs::create_dir_all(version_dir.join("lib")).unwrap();
        let Some((variable, separator)) = distribution::library_search_path_variable() else {
            // macOS has no CUDA builds; its host gets no search path.
            let config = crate::process::BinaryLaunchConfig::onnx_host(
                "v1.31.1+cpu",
                &version_dir,
                "/fixture/bin/pumas-rpc",
            );
            assert!(!config.env_vars.contains_key("DYLD_LIBRARY_PATH"));
            return;
        };

        // Without installed CUDA libraries the host's search path is untouched.
        let config = crate::process::BinaryLaunchConfig::onnx_host(
            "v1.31.1+cuda12",
            &version_dir,
            "/fixture/bin/pumas-rpc",
        );
        assert!(!config.env_vars.contains_key(variable));

        let library_dir = distribution::join_relative(&version_dir, distribution::CUDA_LIBRARY_DIR);
        std::fs::create_dir_all(&library_dir).unwrap();
        // A directory without the record of what filled it is not an install.
        assert_eq!(distribution::installed_cuda_library_dir(&version_dir), None);
        std::fs::write(
            distribution::join_relative(&version_dir, distribution::CUDA_LIBRARIES_RECORD),
            b"{}",
        )
        .unwrap();
        assert_eq!(
            distribution::installed_cuda_library_dir(&version_dir).as_deref(),
            Some(library_dir.as_path())
        );
        let config = crate::process::BinaryLaunchConfig::onnx_host(
            "v1.31.1+cuda12",
            &version_dir,
            "/fixture/bin/pumas-rpc",
        );
        let search_path = config.env_vars.get(variable).expect("library search path");
        let first = search_path.split(separator).next().unwrap();
        assert_eq!(first, library_dir.to_string_lossy());
        if variable == "LD_LIBRARY_PATH" {
            // The inherited LD_LIBRARY_PATH is never passed to owned children.
            assert_eq!(search_path, &library_dir.to_string_lossy());
        }
    }
}

#[cfg(test)]
mod sd_serve_tests {
    use super::*;
    use crate::models::{RuntimeProviderId, RuntimeProviderMode};

    /// An `sd_serve` profile launches `sd-server` with its own listener
    /// option names on the profile's loopback endpoint, inside the profile's
    /// runtime directory; the model's arguments are added at launch.
    #[test]
    fn an_sd_serve_profile_listens_with_sd_servers_own_options() {
        let mut config = RuntimeProfilesConfigFile::default_seed();
        let profile = &mut config.profiles[0];
        profile.provider = RuntimeProviderId::SdCpp;
        profile.provider_mode = RuntimeProviderMode::SdServe;
        profile.endpoint_url = None;
        profile.port = None;
        let launcher_root = Path::new("fixture-root");
        let specs = derive_managed_profile_launch_specs(
            launcher_root,
            &config,
            &ProviderRegistry::builtin(),
        )
        .unwrap();
        let [spec] = specs.as_slice() else {
            panic!("expected one managed profile")
        };
        assert_eq!(
            spec.launch_strategy,
            RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::SdServe)
        );
        let port = spec.port.value().to_string();
        assert_eq!(
            spec.extra_args,
            ["--listen-ip", "127.0.0.1", "--listen-port", port.as_str()]
        );
        assert_eq!(
            spec.endpoint_url.as_str().trim_end_matches('/'),
            format!("http://127.0.0.1:{port}")
        );
        assert!(spec
            .runtime_dir
            .starts_with(launcher_root.join("launcher-data").join("runtime-profiles")));
        assert!(spec.log_file.starts_with(&spec.runtime_dir));
    }
}

#[cfg(test)]
#[path = "launch_specs_parallel_tests.rs"]
mod parallel_request_tests;

/// The directory a managed profile's process runs in, with its logs.
pub fn managed_runtime_dir(
    launcher_root: &std::path::Path,
    provider_segment: &str,
    profile_id: &crate::models::RuntimeProfileId,
) -> std::path::PathBuf {
    launcher_root
        .join("launcher-data")
        .join("runtime-profiles")
        .join(provider_segment)
        .join(profile_id.as_str())
}

#[cfg(test)]
mod openai_server_tests {
    //! Tier 1 servers (vLLM, SGLang) derive their launch from their manifest.
    use super::*;
    use crate::models::{RuntimeProviderId, RuntimeProviderMode};

    fn behavior(plugin: &str) -> ProviderBehavior {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../launcher-data/plugins")
            .join(format!("{plugin}.json"));
        let json = std::fs::read_to_string(&path).unwrap();
        let manifest = crate::plugins::PluginManifest::decode(plugin, &json).unwrap();
        ProviderBehavior::from_manifest(manifest.as_inference_backend().unwrap()).unwrap()
    }

    fn spec_for(
        provider: RuntimeProviderId,
        mode: RuntimeProviderMode,
        device: RuntimeDeviceMode,
        behavior: ProviderBehavior,
    ) -> RuntimeProfileLaunchSpec {
        spec_with_options(provider, mode, device, behavior, Default::default())
    }

    fn spec_with_options(
        provider: RuntimeProviderId,
        mode: RuntimeProviderMode,
        device: RuntimeDeviceMode,
        behavior: ProviderBehavior,
        options: std::collections::BTreeMap<String, crate::models::PresetOptionValue>,
    ) -> RuntimeProfileLaunchSpec {
        let mut config = RuntimeProfilesConfigFile::default_seed();
        config.profiles.truncate(1);
        let profile = &mut config.profiles[0];
        profile.options = options;
        profile.provider = provider;
        profile.provider_mode = mode;
        profile.device.mode = device;
        profile.endpoint_url = None;
        profile.port = None;
        let registry = ProviderRegistry::from_behaviors([behavior]);
        let mut specs =
            derive_managed_profile_launch_specs(Path::new("/fixture"), &config, &registry).unwrap();
        specs.remove(0)
    }

    #[test]
    fn a_vllm_profile_launches_the_shared_server_with_usage_statistics_off() {
        let spec = spec_for(
            RuntimeProviderId::Vllm,
            RuntimeProviderMode::VllmServe,
            RuntimeDeviceMode::Gpu,
            behavior("vllm"),
        );
        assert_eq!(
            spec.launch_strategy,
            RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::OpenAiServer
            )
        );
        // The module, model and listener arguments are rendered per model.
        assert!(spec.extra_args.is_empty(), "{:?}", spec.extra_args);
        assert!(spec.health_check_url.as_str().ends_with("/health"));
        let port = spec.port.value();
        assert!(port > 20380, "{port}");
        for (name, value) in [
            ("VLLM_NO_USAGE_STATS", "1"),
            ("VLLM_DO_NOT_TRACK", "1"),
            ("TRANSFORMERS_OFFLINE", "1"),
        ] {
            assert_eq!(
                spec.env_vars.get(name).map(String::as_str),
                Some(value),
                "{name}"
            );
        }
        assert!(!spec.env_vars.contains_key("CUDA_VISIBLE_DEVICES"));
    }

    /// Each parser kind is passed exactly once when Automatic or a named
    /// parser chooses it, and not at all when the preset turns it off: the
    /// preset option's own arguments and the model's rules never both pass
    /// one.
    #[tokio::test]
    async fn a_parser_reaches_the_launch_once_whatever_chooses_it() {
        use crate::models::PresetOptionValue;
        let package = tempfile::tempdir().unwrap();
        std::fs::write(
            package.path().join("tokenizer_config.json"),
            serde_json::json!({"chat_template": "<tool_call> {% if enable_thinking %}<think>"})
                .to_string(),
        )
        .unwrap();
        let format = crate::providers::output_parsers::ModelFormat::read(package.path()).await;
        let launch = behavior("vllm").openai_server.unwrap().launch;
        for (tool_choice, expected) in [
            (None, Some("hermes")),
            (Some("auto"), Some("hermes")),
            (Some("llama3_json"), Some("llama3_json")),
            (Some("off"), None),
        ] {
            let options = tool_choice
                .map(|choice| {
                    std::collections::BTreeMap::from([(
                        "tool_call_parser".to_string(),
                        PresetOptionValue::Choice(choice.to_string()),
                    )])
                })
                .unwrap_or_default();
            let spec = spec_with_options(
                RuntimeProviderId::Vllm,
                RuntimeProviderMode::VllmServe,
                RuntimeDeviceMode::Gpu,
                behavior("vllm"),
                options,
            );
            let (parser_args, _) = launch.output_parsers("vLLM", &format, &spec.preset_choices);
            let args: Vec<String> = parser_args.into_iter().chain(spec.extra_args).collect();
            let passed: Vec<_> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| *arg == "--tool-call-parser")
                .map(|(index, _)| args[index + 1].as_str())
                .collect();
            assert_eq!(
                passed,
                expected.into_iter().collect::<Vec<_>>(),
                "{tool_choice:?}"
            );
            let auto_choice = args
                .iter()
                .filter(|arg| *arg == "--enable-auto-tool-choice")
                .count();
            assert_eq!(auto_choice, passed.len(), "{tool_choice:?}");
            // The reasoning parser is still chosen from the model.
            let reasoning = args
                .iter()
                .filter(|arg| *arg == "--reasoning-parser")
                .count();
            assert_eq!(reasoning, 1, "{tool_choice:?}");
        }
    }

    #[test]
    fn a_cpu_vllm_profile_hides_every_gpu_with_the_shared_machinery() {
        let spec = spec_for(
            RuntimeProviderId::Vllm,
            RuntimeProviderMode::VllmServe,
            RuntimeDeviceMode::Cpu,
            behavior("vllm"),
        );
        for variable in CPU_HIDDEN_DEVICE_VARIABLES {
            assert_eq!(spec.env_vars.get(variable).map(String::as_str), Some(""));
        }
    }

    #[test]
    fn an_sglang_profile_uses_its_own_declaration_and_no_vllm_variables() {
        let spec = spec_for(
            RuntimeProviderId::Sglang,
            RuntimeProviderMode::SglangServe,
            RuntimeDeviceMode::Gpu,
            behavior("sglang"),
        );
        assert_eq!(
            spec.launch_strategy,
            RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::OpenAiServer
            )
        );
        assert!(spec.env_vars.keys().all(|name| !name.starts_with("VLLM_")));
        assert_eq!(
            spec.env_vars
                .get("TRANSFORMERS_OFFLINE")
                .map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn the_declared_launch_renders_module_model_alias_listener_and_context() {
        use crate::providers::openai_server::LaunchValues;
        let vllm = behavior("vllm").openai_server.unwrap();
        let values = LaunchValues {
            model_dir: "/library/llm/qwen/qwen3-0_6b",
            alias: "llm/qwen/qwen3-0_6b",
            host: "127.0.0.1",
            port: 20401,
        };
        let mut extra = vllm.launch.context_args(Some(8192));
        extra.push("--enforce-eager".into());
        assert_eq!(
            vllm.launch.interpreter_args(&values, &extra),
            [
                "-I",
                "-B",
                "-m",
                "vllm.entrypoints.openai.api_server",
                "--model",
                "/library/llm/qwen/qwen3-0_6b",
                "--served-model-name",
                "llm/qwen/qwen3-0_6b",
                "--host",
                "127.0.0.1",
                "--port",
                "20401",
                "--max-model-len",
                "8192",
                "--enforce-eager"
            ]
        );
        let sglang = behavior("sglang").openai_server.unwrap();
        let args = sglang
            .launch
            .interpreter_args(&values, &sglang.launch.context_args(Some(4096)));
        assert_eq!(args[3], "sglang.launch_server");
        assert_eq!(args[4], "--model-path");
        assert_eq!(&args[args.len() - 2..], ["--context-length", "4096"]);
    }
}
