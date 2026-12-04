//! Runtime profile lifecycle helpers used by primary-state IPC dispatch.

use super::runtime_profiles::ManagedRuntimeShutdownSummary;
use super::state::PrimaryState;
use crate::error::PumasError;
use crate::models::{
    LaunchResponse, RuntimeDeviceMode, RuntimeDeviceSettings, RuntimeLifecycleState,
    RuntimeProfileId, RuntimeProfileStatus,
};
use crate::process::BinaryLaunchConfig;
use crate::providers::ExecutableArtifactFormat;
use crate::runtime_profiles::{
    generate_llama_cpp_router_catalog, RuntimeProfileBinaryLaunchKind,
    RuntimeProfileLaunchOverrides, RuntimeProfileLaunchSpec, RuntimeProfileLaunchStrategy,
};
use std::path::Path;
use tokio::fs as async_fs;

pub(super) async fn launch_runtime_profile(
    primary: &PrimaryState,
    profile_id: RuntimeProfileId,
    tag: &str,
    version_dir: &Path,
    model_id: Option<String>,
    overrides: Option<RuntimeProfileLaunchOverrides>,
) -> std::result::Result<LaunchResponse, PumasError> {
    Ok(launch_runtime_profile_with_receipt(
        primary,
        profile_id,
        tag,
        version_dir,
        model_id,
        overrides,
    )
    .await?
    .response)
}

pub(super) async fn launch_runtime_profile_with_receipt(
    primary: &PrimaryState,
    profile_id: RuntimeProfileId,
    tag: &str,
    version_dir: &Path,
    model_id: Option<String>,
    overrides: Option<RuntimeProfileLaunchOverrides>,
) -> std::result::Result<crate::runtime_profiles::OwnedRuntimeProfileLaunchReceipt, PumasError> {
    let operation_guard = primary
        .runtime_profile_service
        .begin_profile_operation(profile_id.clone())?;
    let spec = primary
        .runtime_profile_service
        .managed_profile_launch_spec(profile_id.clone())
        .await?;

    primary
        .runtime_profile_service
        .process_owner
        .ensure_inactive(&profile_id)?;
    let (spec, model_path) =
        prepare_runtime_profile_launch_spec(primary, spec, model_id.as_deref(), overrides.as_ref())
            .await?;

    if matches!(
        spec.launch_strategy,
        RuntimeProfileLaunchStrategy::InProcessRuntime(_)
    ) {
        return Ok(crate::runtime_profiles::OwnedRuntimeProfileLaunchReceipt {
            response: launch_in_process_runtime_profile(primary, profile_id, spec).await?,
            observation: None,
        });
    }

    let launcher_root = primary.runtime_profile_service.launcher_root();
    if matches!(
        spec.launch_strategy,
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe)
    ) {
        // The runtime supplies the interpreter; the sidecar is this Pumas's.
        // A runtime whose packages cannot run it is refused with the reasons.
        crate::runtime_profiles::prepare_torch_sidecar(launcher_root, version_dir).await?;
    }
    let mut config = runtime_profile_binary_launch_config(tag, version_dir, launcher_root, &spec)?;
    if matches!(
        spec.launch_strategy,
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::BasaltServe)
    ) {
        crate::basalt_distribution::prepare_launch(&mut config).await?;
    }
    primary
        .runtime_profile_service
        .process_owner
        .launch_observed(
            config,
            spec,
            model_path,
            overrides
                .as_ref()
                .and_then(|overrides| overrides.context_size),
            operation_guard,
            #[cfg(target_os = "linux")]
            Some(
                crate::runtime_profiles::router_observer::RouterObserverContext {
                    owner: std::sync::Arc::downgrade(
                        &primary.runtime_profile_service.process_owner,
                    ),
                    library: primary.model_library.clone(),
                    serving: primary.serving_service.clone(),
                },
            ),
        )
        .await
}

async fn launch_in_process_runtime_profile(
    primary: &PrimaryState,
    profile_id: RuntimeProfileId,
    spec: RuntimeProfileLaunchSpec,
) -> std::result::Result<LaunchResponse, PumasError> {
    primary
        .runtime_profile_service
        .record_profile_lifecycle_status(RuntimeProfileStatus {
            profile_id,
            state: RuntimeLifecycleState::Running,
            endpoint_url: Some(spec.endpoint_url),
            pid: None,
            log_path: None,
            last_error: None,
            runtime_version: None,
        })?;

    Ok(LaunchResponse {
        success: true,
        error: None,
        log_path: None,
        ready: Some(true),
    })
}

#[cfg(feature = "onnx-runtime")]
fn onnx_host_launch_config(
    tag: &str,
    version_dir: &Path,
) -> std::result::Result<BinaryLaunchConfig, PumasError> {
    let executable = crate::runtime_profiles::onnx_host_executable().ok_or_else(|| {
        PumasError::InvalidParams {
            message: "this Pumas host cannot run ONNX Runtime profiles: it registered no ONNX \
                      host executable"
                .to_string(),
        }
    })?;
    Ok(BinaryLaunchConfig::onnx_host(tag, version_dir, executable))
}

#[cfg(not(feature = "onnx-runtime"))]
fn onnx_host_launch_config(
    _tag: &str,
    _version_dir: &Path,
) -> std::result::Result<BinaryLaunchConfig, PumasError> {
    Err(PumasError::InvalidParams {
        message: "this Pumas build has no ONNX Runtime support".to_string(),
    })
}

fn runtime_profile_binary_launch_config(
    tag: &str,
    version_dir: &Path,
    launcher_root: &Path,
    launch_spec: &RuntimeProfileLaunchSpec,
) -> std::result::Result<BinaryLaunchConfig, PumasError> {
    let config = match launch_spec.launch_strategy {
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe) => {
            BinaryLaunchConfig::torch(
                tag,
                version_dir,
                crate::runtime_profiles::torch_sidecar_entry(launcher_root),
            )
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OllamaServe,
        ) => BinaryLaunchConfig::ollama(tag, version_dir),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
        ) => BinaryLaunchConfig::llama_cpp_router(
            tag,
            version_dir,
            "127.0.0.1",
            launch_spec.port.value(),
            version_dir,
        ),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
        ) => BinaryLaunchConfig::llama_cpp_dedicated(
            tag,
            version_dir,
            "127.0.0.1",
            launch_spec.port.value(),
            version_dir,
        ),
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::OnnxHost) => {
            onnx_host_launch_config(tag, version_dir)?
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::BasaltServe,
        ) => BinaryLaunchConfig::basalt(tag, version_dir),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::TrellisServe,
        ) => BinaryLaunchConfig::trellis_server(tag, version_dir),
        RuntimeProfileLaunchStrategy::InProcessRuntime(_) => {
            return Err(PumasError::InvalidParams {
                message: "in-process runtime profiles are not launched as binary processes"
                    .to_string(),
            });
        }
        RuntimeProfileLaunchStrategy::ExternalOnly => {
            return Err(PumasError::InvalidParams {
                message: "external-only runtime profiles cannot be launched as managed processes"
                    .to_string(),
            });
        }
    };

    Ok(config
        .with_extra_args(launch_spec.extra_args.clone())
        .with_pid_file(&launch_spec.pid_file)
        .with_log_file(&launch_spec.log_file)
        .with_health_check_url(launch_spec.health_check_url.as_str())
        .with_env_vars(launch_spec.env_vars.clone()))
}

async fn prepare_runtime_profile_launch_spec(
    primary: &PrimaryState,
    mut launch_spec: RuntimeProfileLaunchSpec,
    model_id: Option<&str>,
    overrides: Option<&RuntimeProfileLaunchOverrides>,
) -> std::result::Result<(RuntimeProfileLaunchSpec, Option<std::path::PathBuf>), PumasError> {
    let mut selected_model_path = None;
    match launch_spec.launch_strategy {
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
        ) => {
            let catalog = generate_llama_cpp_router_catalog(primary.model_library.clone()).await?;
            async_fs::create_dir_all(&launch_spec.runtime_dir)
                .await
                .map_err(|err| PumasError::io_with_path(err, &launch_spec.runtime_dir))?;
            let preset_path = launch_spec.runtime_dir.join("models-preset.ini");
            async_fs::write(&preset_path, catalog.preset_ini)
                .await
                .map_err(|err| PumasError::io_with_path(err, &preset_path))?;
            launch_spec.extra_args =
                replace_llama_cpp_models_dir_with_preset(&launch_spec.extra_args, &preset_path);
            if let Some(overrides) = overrides {
                apply_llama_cpp_launch_overrides(&mut launch_spec, overrides);
            }
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
        ) => {
            let Some(model_id) = model_id else {
                return Err(PumasError::InvalidParams {
                    message: "model_id is required to launch a dedicated llama.cpp profile"
                        .to_string(),
                });
            };
            let model_path = primary
                .model_library
                .get_primary_model_file(model_id)
                .ok_or_else(|| PumasError::ModelNotFound {
                    model_id: model_id.to_string(),
                })?;
            if ExecutableArtifactFormat::from_path(&model_path)
                != Some(ExecutableArtifactFormat::Gguf)
            {
                return Err(PumasError::InvalidParams {
                    message: format!(
                        "dedicated llama.cpp profiles require a GGUF model file: {}",
                        model_path.display()
                    ),
                });
            }
            launch_spec.extra_args =
                append_llama_cpp_model_arg(&launch_spec.extra_args, &model_path, model_id)?;
            let model_type = primary
                .model_library
                .get_model(model_id)
                .await?
                .map(|record| record.model_type)
                .unwrap_or_default();
            launch_spec.extra_args.extend(
                crate::runtime_profiles::LlamaCppServingMode::for_model(&model_type, &model_path)
                    .cli_args(
                        &model_path,
                        overrides.and_then(|overrides| overrides.context_size),
                    ),
            );
            if let Some(overrides) = overrides {
                apply_llama_cpp_launch_overrides(&mut launch_spec, overrides);
            }
            let device = overrides
                .and_then(|overrides| overrides.device.clone())
                .unwrap_or_else(|| launch_spec.device.clone());
            apply_llama_cpp_expert_placement(
                primary,
                &mut launch_spec,
                &device,
                &model_path,
                overrides.and_then(|overrides| overrides.context_size),
                model_id,
            )
            .await?;
            selected_model_path = Some(model_path);
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::TorchServe) => {
            // Torch may load only from the library and its external references.
            launch_spec.env_vars.insert(
                crate::runtime_profiles::TORCH_MODEL_ROOTS_ENV.to_string(),
                crate::runtime_profiles::torch_model_roots(&primary.model_library).await?,
            );
            // Generation outputs go only to the artifact store's staging root.
            let staging = crate::runtime_profiles::generated_artifacts_dir(
                &super::state::launcher_root_from_primary(primary).join("launcher-data"),
            )
            .join(crate::runtime_profiles::GENERATED_ARTIFACTS_STAGING_DIR_NAME);
            tokio::fs::create_dir_all(&staging).await?;
            launch_spec.env_vars.insert(
                crate::runtime_profiles::TORCH_OUTPUT_ROOT_ENV.to_string(),
                staging.to_string_lossy().into_owned(),
            );
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::TrellisServe,
        ) => {
            let Some(model_id) = model_id else {
                return Err(PumasError::InvalidParams {
                    message: "model_id is required to launch a trellis.cpp profile".to_string(),
                });
            };
            if primary.model_library.get_model(model_id).await?.is_none() {
                return Err(PumasError::ModelNotFound {
                    model_id: model_id.to_string(),
                });
            }
            // Resolved from the model's id at every launch: the library may
            // have moved the model since it was last served.
            let model_dir = primary.model_library.library_root().join(model_id);
            let models_dir = tokio::task::spawn_blocking(move || {
                crate::trellis_cpp_distribution::find_models_dir(&model_dir)
            })
            .await
            .map_err(|err| PumasError::Other(format!("model directory check failed: {err}")))?
            .map_err(|message| PumasError::InvalidParams { message })?;
            // The child gets the plain form of each path: a canonical Windows
            // path is verbatim (`\\?\`), which the server need not accept.
            launch_spec.extra_args.extend([
                "--models".to_string(),
                crate::platform::child_process_path(&models_dir)
                    .to_string_lossy()
                    .into_owned(),
            ]);
            // The server stages each request's image and output under the
            // temporary directory. It is this profile's own scratch, emptied
            // at every launch: no earlier process can still be writing it.
            let scratch = launch_spec.runtime_dir.join("work");
            if async_fs::try_exists(&scratch).await? {
                async_fs::remove_dir_all(&scratch)
                    .await
                    .map_err(|err| PumasError::io_with_path(err, &scratch))?;
            }
            async_fs::create_dir_all(&scratch)
                .await
                .map_err(|err| PumasError::io_with_path(err, &scratch))?;
            let scratch = crate::platform::child_process_path(&scratch)
                .to_string_lossy()
                .into_owned();
            for variable in ["TMPDIR", "TMP", "TEMP"] {
                launch_spec
                    .env_vars
                    .insert(variable.to_string(), scratch.clone());
            }
            selected_model_path = Some(models_dir);
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::BasaltServe,
        ) => {
            let model_id = model_id.ok_or_else(|| PumasError::InvalidParams {
                message: "model_id is required to launch a Basalt profile".into(),
            })?;
            let model_path = primary
                .model_library
                .get_primary_model_file(model_id)
                .ok_or_else(|| PumasError::ModelNotFound {
                    model_id: model_id.to_owned(),
                })?;
            if ExecutableArtifactFormat::from_path(&model_path)
                != Some(ExecutableArtifactFormat::Basalt)
            {
                return Err(PumasError::InvalidParams {
                    message: "Basalt profiles require a .basalt model pack".into(),
                });
            }
            let path = model_path
                .to_str()
                .ok_or_else(|| PumasError::InvalidParams {
                    message: "Basalt model pack path must be Unicode".into(),
                })?;
            launch_spec.extra_args.extend([
                "--model".into(),
                path.into(),
                "--alias".into(),
                model_id.into(),
            ]);
            if let Some(context) = overrides.and_then(|overrides| overrides.context_size) {
                launch_spec
                    .extra_args
                    .extend(["--max-context".into(), context.to_string()]);
            }
            if let Some(device_id) = overrides
                .and_then(|overrides| overrides.device.as_ref())
                .and_then(|device| device.device_id.as_ref())
            {
                launch_spec
                    .env_vars
                    .insert("CUDA_VISIBLE_DEVICES".into(), device_id.clone());
            }
            selected_model_path = Some(model_path);
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OllamaServe | RuntimeProfileBinaryLaunchKind::OnnxHost,
        )
        | RuntimeProfileLaunchStrategy::InProcessRuntime(_)
        | RuntimeProfileLaunchStrategy::ExternalOnly => {}
    }

    Ok((launch_spec, selected_model_path))
}

/// Place a mixture-of-experts model's routed experts for a GPU or hybrid
/// llama.cpp launch (see [`crate::runtime_profiles::llama_cpp_placement`]).
///
/// A placement that sets a number of `gpu_layers` is a layer offload and is left as
/// asked. One that sets `cpu_moe_layers` gets every layer on the GPU beside
/// it. Otherwise, for a model whose own GGUF header declares experts, the
/// layers whose experts stay in system memory are chosen from its tensors and
/// the GPU memory free now, or the launch is refused with the bytes needed
/// and free. A dense model, a CPU or auto placement, a split across GPUs and
/// a host without GPU memory telemetry keep llama.cpp's own placement.
async fn apply_llama_cpp_expert_placement(
    primary: &PrimaryState,
    launch_spec: &mut RuntimeProfileLaunchSpec,
    device: &RuntimeDeviceSettings,
    model_path: &Path,
    context_size: Option<u32>,
    model_id: &str,
) -> std::result::Result<(), PumasError> {
    if !expert_placement_applies(device) {
        return Ok(());
    }
    let path = model_path.to_path_buf();
    let facts = match tokio::task::spawn_blocking(move || {
        crate::model_library::gguf_tensor_placement(&path)
    })
    .await
    .map_err(|err| PumasError::Other(format!("GGUF tensor read failed: {err}")))?
    {
        Ok(facts) if facts.is_mixture_of_experts() => facts,
        Ok(_) => return Ok(()),
        Err(error) => {
            tracing::warn!(
                "llama.cpp {model_id}: tensor table unreadable ({error}); llama.cpp places the \
                 weights"
            );
            return Ok(());
        }
    };
    let vram_free_bytes = if device.cpu_moe_layers.is_some() {
        None
    } else {
        let tracker = primary.resource_tracker.clone();
        tokio::task::spawn_blocking(move || tracker.get_system_resources())
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|sample| sample.gpu_memory_total > 0)
            .map(|sample| {
                sample
                    .gpu_memory_total
                    .saturating_sub(sample.gpu_memory_used)
            })
    };
    let decision = place_llama_cpp_experts(
        &mut launch_spec.extra_args,
        device,
        &facts,
        context_size,
        vram_free_bytes,
    )
    .map_err(|reason| PumasError::InvalidParams {
        message: format!("llama.cpp cannot serve {model_id} on this GPU: {reason}"),
    })?;
    tracing::info!("llama.cpp {model_id}: {decision}");
    Ok(())
}

/// Whether Pumas decides the expert placement of `device`: a GPU or hybrid
/// placement that does not choose a number of layers itself (unset, or `-1`
/// for every layer).
fn expert_placement_applies(device: &RuntimeDeviceSettings) -> bool {
    matches!(
        device.mode,
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice | RuntimeDeviceMode::Hybrid
    ) && device.gpu_layers.is_none_or(|layers| layers < 0)
}

/// Rewrite `args` for the expert placement of the mixture-of-experts model
/// `facts` on `device`, with `vram_free_bytes` free on the GPU when known.
/// Returns the placement for the launch log, or the refusal.
fn place_llama_cpp_experts(
    args: &mut Vec<String>,
    device: &RuntimeDeviceSettings,
    facts: &crate::model_library::GgufTensorPlacement,
    context_size: Option<u32>,
    vram_free_bytes: Option<u64>,
) -> std::result::Result<String, String> {
    use crate::runtime_profiles::llama_cpp_placement as placement;
    let set_all_layers = |args: &mut Vec<String>| {
        *args = remove_arg_with_value(args, "--n-gpu-layers");
        args.extend([
            "--n-gpu-layers".to_string(),
            placement::all_layers_arg(facts),
        ]);
    };
    if let Some(layers) = device.cpu_moe_layers {
        // `--n-cpu-moe` is already among the device arguments.
        set_all_layers(args);
        return Ok(format!(
            "every layer on the GPU with the routed experts of {layers} of {} layers in system \
             memory, as the placement sets",
            facts.block_count
        ));
    }
    if device
        .tensor_split
        .as_ref()
        .is_some_and(|split| split.len() > 1)
    {
        return Ok("split across GPUs; llama.cpp places the experts".to_string());
    }
    let Some(vram_free_bytes) = vram_free_bytes else {
        return Ok("no GPU memory reading; llama.cpp places the experts".to_string());
    };
    let request = placement::PlacementRequest {
        context_tokens: context_size
            .map(u64::from)
            .or_else(|| arg_value(args, "--ctx-size")),
        ubatch_tokens: arg_value(args, "--ubatch-size"),
        vram_free_bytes,
    };
    let planned = placement::plan_expert_placement(facts, &request)?;
    if let placement::ExpertPlacement::CpuExperts { layers, .. } = planned {
        set_all_layers(args);
        args.extend(["--n-cpu-moe".to_string(), layers.to_string()]);
    }
    Ok(planned.describe())
}

/// The numeric value of `flag` in `args`, when present.
fn arg_value(args: &[String], flag: &str) -> Option<u64> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .and_then(|pair| pair[1].parse().ok())
}

fn apply_llama_cpp_launch_overrides(
    launch_spec: &mut RuntimeProfileLaunchSpec,
    overrides: &RuntimeProfileLaunchOverrides,
) {
    if let Some(device) = &overrides.device {
        launch_spec.extra_args = remove_llama_cpp_device_args(&launch_spec.extra_args);
        apply_llama_cpp_device_override_args(&mut launch_spec.extra_args, device);
        apply_device_visibility_override_env(&mut launch_spec.env_vars, device);
    }

    if let Some(context_size) = overrides.context_size {
        launch_spec.extra_args = remove_arg_with_value(&launch_spec.extra_args, "--ctx-size");
        launch_spec
            .extra_args
            .extend(["--ctx-size".to_string(), context_size.to_string()]);
    }
}

fn remove_llama_cpp_device_args(args: &[String]) -> Vec<String> {
    remove_args_with_values(args, &["--n-gpu-layers", "--tensor-split", "--n-cpu-moe"])
}

fn remove_arg_with_value(args: &[String], flag: &str) -> Vec<String> {
    remove_args_with_values(args, &[flag])
}

fn remove_args_with_values(args: &[String], flags: &[&str]) -> Vec<String> {
    let mut output = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        if flags.contains(&args[index].as_str()) {
            index += 2;
            continue;
        }
        output.push(args[index].clone());
        index += 1;
    }
    output
}

fn apply_llama_cpp_device_override_args(args: &mut Vec<String>, device: &RuntimeDeviceSettings) {
    if let Some(gpu_layers) = llama_cpp_gpu_layers_arg(device) {
        args.extend(["--n-gpu-layers".to_string(), gpu_layers.to_string()]);
    }
    if let Some(layers) = crate::runtime_profiles::llama_cpp_cpu_moe_layers_arg(device) {
        args.extend(["--n-cpu-moe".to_string(), layers.to_string()]);
    }

    if let Some(tensor_split) = &device.tensor_split {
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

fn llama_cpp_gpu_layers_arg(device: &RuntimeDeviceSettings) -> Option<i32> {
    match device.mode {
        RuntimeDeviceMode::Cpu => Some(0),
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => {
            Some(device.gpu_layers.unwrap_or(-1))
        }
        RuntimeDeviceMode::Auto | RuntimeDeviceMode::Hybrid => device.gpu_layers,
    }
}

fn apply_device_visibility_override_env(
    env_vars: &mut std::collections::HashMap<String, String>,
    device: &RuntimeDeviceSettings,
) {
    for key in [
        "CUDA_VISIBLE_DEVICES",
        "HIP_VISIBLE_DEVICES",
        "ROCR_VISIBLE_DEVICES",
    ] {
        env_vars.remove(key);
    }

    match device.mode {
        RuntimeDeviceMode::Cpu => {
            env_vars.insert("CUDA_VISIBLE_DEVICES".to_string(), String::new());
            env_vars.insert("HIP_VISIBLE_DEVICES".to_string(), String::new());
            env_vars.insert("ROCR_VISIBLE_DEVICES".to_string(), String::new());
        }
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => {
            if let Some(device_id) = device.device_id.as_deref() {
                env_vars.insert("CUDA_VISIBLE_DEVICES".to_string(), device_id.to_string());
                env_vars.insert("HIP_VISIBLE_DEVICES".to_string(), device_id.to_string());
                env_vars.insert("ROCR_VISIBLE_DEVICES".to_string(), device_id.to_string());
            }
        }
        RuntimeDeviceMode::Auto | RuntimeDeviceMode::Hybrid => {}
    }
}

fn replace_llama_cpp_models_dir_with_preset(args: &[String], preset_path: &Path) -> Vec<String> {
    let preset_path = preset_path.to_string_lossy().to_string();
    let mut output = Vec::with_capacity(args.len() + 2);
    let mut inserted = false;
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--models-dir" {
            output.push("--models-preset".to_string());
            output.push(preset_path.clone());
            inserted = true;
            index += 2;
        } else {
            output.push(args[index].clone());
            index += 1;
        }
    }
    if !inserted {
        output.push("--models-preset".to_string());
        output.push(preset_path);
    }
    output
}

fn append_llama_cpp_model_arg(
    args: &[String],
    model_path: &Path,
    model_id: &str,
) -> crate::Result<Vec<String>> {
    let mut output = args.to_vec();
    output.push("--model".to_string());
    output.push(model_path.to_string_lossy().to_string());
    if let Some(projector) = crate::runtime_profiles::mmproj::resolve_sibling_mmproj(model_path)? {
        output.extend([
            "--mmproj".to_string(),
            projector.to_string_lossy().to_string(),
            // Vision results must identify the selected library model, rather
            // than an implicit file-name alias. Text-only launches are unchanged.
            "--alias".to_string(),
            model_id.to_owned(),
        ]);
    }
    Ok(output)
}

pub(super) async fn stop_runtime_profile(
    primary: &PrimaryState,
    profile_id: RuntimeProfileId,
) -> std::result::Result<bool, PumasError> {
    // Owned sessions are stopped from their immutable launch identity, even if
    // a caller cancels startup or configuration is subsequently unavailable.
    if let Some((receipt, result)) = primary
        .runtime_profile_service
        .process_owner
        .stop_with_receipt(&profile_id)
        .await?
    {
        if result.is_ok() {
            primary
                .serving_service
                .record_profile_unavailable_for_owned_generation(
                    &profile_id,
                    receipt.generation,
                    &primary.runtime_profile_service.process_owner,
                )
                .await?;
        }
        return result;
    }
    let _guard = primary
        .runtime_profile_service
        .begin_profile_operation(profile_id.clone())?;
    let spec = primary
        .runtime_profile_service
        .managed_profile_launch_spec(profile_id.clone())
        .await?;
    if !matches!(
        spec.launch_strategy,
        RuntimeProfileLaunchStrategy::InProcessRuntime(_)
    ) {
        if async_fs::try_exists(&spec.pid_file)
            .await
            .map_err(|e| PumasError::io_with_path(e, &spec.pid_file))?
        {
            return Err(PumasError::Other(
                "Runtime PID metadata is unowned; refusing to signal or remove it".to_string(),
            ));
        }
        return Ok(false);
    }
    primary
        .runtime_profile_service
        .record_profile_lifecycle_status(RuntimeProfileStatus {
            profile_id: profile_id.clone(),
            state: RuntimeLifecycleState::Stopped,
            endpoint_url: Some(spec.endpoint_url),
            pid: None,
            log_path: None,
            last_error: None,
            runtime_version: None,
        })?;
    primary
        .serving_service
        .record_profile_unavailable(&profile_id)
        .await;
    Ok(false)
}

pub(super) async fn stop_runtime_profile_if_generation(
    primary: &PrimaryState,
    profile_id: RuntimeProfileId,
    generation: u64,
) -> std::result::Result<bool, PumasError> {
    let Some((receipt, result)) = primary
        .runtime_profile_service
        .process_owner
        .stop_if_generation_with_receipt(&profile_id, generation)
        .await?
    else {
        return Ok(false);
    };
    if result.is_ok() {
        primary
            .serving_service
            .record_profile_unavailable_for_owned_generation(
                &profile_id,
                receipt.generation,
                &primary.runtime_profile_service.process_owner,
            )
            .await?;
    }
    result
}

/// Stop the owned process of a dedicated-model profile only if it was
/// launched for `model_path`; any other owned process is left running.
pub(super) async fn stop_runtime_profile_if_model(
    primary: &PrimaryState,
    profile_id: RuntimeProfileId,
    model_path: &std::path::Path,
) -> std::result::Result<bool, PumasError> {
    let Some((receipt, result)) = primary
        .runtime_profile_service
        .process_owner
        .stop_if_model_with_receipt(&profile_id, model_path)
        .await?
    else {
        return Ok(false);
    };
    if result.is_ok() {
        primary
            .serving_service
            .record_profile_unavailable_for_owned_generation(
                &profile_id,
                receipt.generation,
                &primary.runtime_profile_service.process_owner,
            )
            .await?;
    }
    result
}

pub(super) async fn stop_all_managed_runtime_profiles(
    primary: &PrimaryState,
) -> std::result::Result<ManagedRuntimeShutdownSummary, PumasError> {
    let results = primary
        .runtime_profile_service
        .process_owner
        .close_and_drain()
        .await?;
    let mut summary = ManagedRuntimeShutdownSummary {
        profiles_processed: results.len(),
        processes_stopped: 0,
        errors: Vec::new(),
    };
    for (profile_id, result) in results {
        if result.is_ok() {
            primary
                .serving_service
                .record_profile_unavailable(&profile_id)
                .await;
        }
        match result {
            Ok(true) => summary.processes_stopped += 1,
            Ok(false) => {}
            Err(error) => summary
                .errors
                .push(format!("{}: {error}", profile_id.as_str())),
        }
    }
    for spec in primary
        .runtime_profile_service
        .list_managed_profile_launch_specs()
        .await?
    {
        if matches!(
            spec.launch_strategy,
            RuntimeProfileLaunchStrategy::InProcessRuntime(_)
        ) {
            summary.profiles_processed += 1;
            if let Err(error) = stop_runtime_profile(primary, spec.profile_id.clone()).await {
                summary
                    .errors
                    .push(format!("{}: {error}", spec.profile_id.as_str()));
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{RuntimeEndpointUrl, RuntimePort, RuntimeProviderId, RuntimeProviderMode};
    use std::collections::HashMap;
    use std::path::PathBuf;

    #[test]
    fn llama_cpp_dedicated_loads_sibling_mmproj() {
        let root = tempfile::TempDir::new().unwrap();
        let model = root.path().join("Qwen.gguf");
        let projector = root.path().join("mmproj-BF16.gguf");
        std::fs::write(&model, b"model").unwrap();
        let text_args = append_llama_cpp_model_arg(&[], &model, "library/vision").unwrap();
        assert_eq!(text_args, vec!["--model", model.to_str().unwrap()]);
        std::fs::write(&projector, b"projector").unwrap();
        let args = append_llama_cpp_model_arg(&[], &model, "library/vision").unwrap();
        assert_eq!(
            args,
            vec![
                "--model",
                model.to_str().unwrap(),
                "--mmproj",
                projector.to_str().unwrap(),
                "--alias",
                "library/vision"
            ]
        );
        std::fs::write(root.path().join("mmproj-F16.gguf"), b"other").unwrap();
        assert!(append_llama_cpp_model_arg(&[], &model, "library/vision")
            .unwrap_err()
            .to_string()
            .contains("multiple mmproj"));
    }

    #[test]
    fn llama_cpp_launch_overrides_replace_profile_device_args() {
        let endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:39191").unwrap();
        let mut launch_spec = RuntimeProfileLaunchSpec {
            profile_id: RuntimeProfileId::parse("llama-dedicated").unwrap(),
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppDedicated,
            launch_strategy: RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
            ),
            endpoint_url: endpoint_url.clone(),
            port: RuntimePort::parse(39191).unwrap(),
            extra_args: vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "39191".to_string(),
                "--n-gpu-layers".to_string(),
                "16".to_string(),
                "--tensor-split".to_string(),
                "1,1".to_string(),
                "--model".to_string(),
                "/models/base.gguf".to_string(),
            ],
            env_vars: HashMap::from([("CUDA_VISIBLE_DEVICES".to_string(), "0".to_string())]),
            runtime_dir: PathBuf::from("/tmp/runtime"),
            pid_file: PathBuf::from("/tmp/runtime/runtime.pid"),
            log_file: PathBuf::from("/tmp/runtime/runtime.log"),
            health_check_url: endpoint_url,
            device: Default::default(),
        };

        apply_llama_cpp_launch_overrides(
            &mut launch_spec,
            &RuntimeProfileLaunchOverrides {
                device: Some(RuntimeDeviceSettings {
                    mode: RuntimeDeviceMode::SpecificDevice,
                    device_id: Some("1".to_string()),
                    gpu_layers: Some(32),
                    tensor_split: Some(vec![3.0, 1.0]),
                    cpu_moe_layers: None,
                }),
                context_size: Some(8192),
            },
        );

        assert!(launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--n-gpu-layers", "32"]));
        assert!(launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--tensor-split", "3,1"]));
        assert!(launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--ctx-size", "8192"]));
        assert_eq!(
            launch_spec
                .env_vars
                .get("CUDA_VISIBLE_DEVICES")
                .map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn llama_cpp_launch_gpu_override_defaults_to_full_offload() {
        let endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:39192").unwrap();
        let mut launch_spec = RuntimeProfileLaunchSpec {
            profile_id: RuntimeProfileId::parse("llama-dedicated").unwrap(),
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppDedicated,
            launch_strategy: RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::LlamaCppDedicated,
            ),
            endpoint_url: endpoint_url.clone(),
            port: RuntimePort::parse(39192).unwrap(),
            extra_args: vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "39192".to_string(),
                "--model".to_string(),
                "/models/base.gguf".to_string(),
            ],
            env_vars: HashMap::new(),
            runtime_dir: PathBuf::from("/tmp/runtime"),
            pid_file: PathBuf::from("/tmp/runtime/runtime.pid"),
            log_file: PathBuf::from("/tmp/runtime/runtime.log"),
            health_check_url: endpoint_url,
            device: Default::default(),
        };

        apply_llama_cpp_launch_overrides(
            &mut launch_spec,
            &RuntimeProfileLaunchOverrides {
                device: Some(RuntimeDeviceSettings {
                    mode: RuntimeDeviceMode::Gpu,
                    device_id: None,
                    gpu_layers: None,
                    tensor_split: None,
                    cpu_moe_layers: None,
                }),
                context_size: None,
            },
        );

        assert!(launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--n-gpu-layers", "-1"]));
    }

    #[test]
    fn llama_cpp_router_override_replaces_stale_cpu_layers() {
        let endpoint_url = RuntimeEndpointUrl::parse("http://127.0.0.1:39193").unwrap();
        let mut launch_spec = RuntimeProfileLaunchSpec {
            profile_id: RuntimeProfileId::parse("llama-router").unwrap(),
            provider: RuntimeProviderId::LlamaCpp,
            provider_mode: RuntimeProviderMode::LlamaCppRouter,
            launch_strategy: RuntimeProfileLaunchStrategy::BinaryProcess(
                RuntimeProfileBinaryLaunchKind::LlamaCppRouter,
            ),
            endpoint_url: endpoint_url.clone(),
            port: RuntimePort::parse(39193).unwrap(),
            extra_args: vec![
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "39193".to_string(),
                "--models-dir".to_string(),
                "/models".to_string(),
                "--n-gpu-layers".to_string(),
                "0".to_string(),
            ],
            env_vars: HashMap::new(),
            runtime_dir: PathBuf::from("/tmp/runtime"),
            pid_file: PathBuf::from("/tmp/runtime/runtime.pid"),
            log_file: PathBuf::from("/tmp/runtime/runtime.log"),
            health_check_url: endpoint_url,
            device: Default::default(),
        };

        apply_llama_cpp_launch_overrides(
            &mut launch_spec,
            &RuntimeProfileLaunchOverrides {
                device: Some(RuntimeDeviceSettings {
                    mode: RuntimeDeviceMode::Gpu,
                    device_id: None,
                    gpu_layers: None,
                    tensor_split: None,
                    cpu_moe_layers: None,
                }),
                context_size: Some(4096),
            },
        );

        assert!(launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--n-gpu-layers", "-1"]));
        assert!(launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--ctx-size", "4096"]));
        assert!(!launch_spec
            .extra_args
            .windows(2)
            .any(|window| window == ["--n-gpu-layers", "0"]));
    }

    /// A mixture-of-experts model of 48 blocks with 1 GiB of routed experts
    /// and 128 MiB of other weights each.
    fn moe_facts() -> crate::model_library::GgufTensorPlacement {
        const GIB: u64 = 1024 * 1024 * 1024;
        crate::model_library::GgufTensorPlacement {
            architecture: Some("qwen3moe".into()),
            block_count: 48,
            expert_count: 128,
            expert_used_count: 8,
            embedding_length: 2048,
            expert_feed_forward_length: 768,
            context_length: Some(40_960),
            vocab_size: 151_936,
            layers: vec![
                crate::model_library::LayerBytes {
                    experts: GIB,
                    other: 128 * 1024 * 1024,
                };
                48
            ],
            outside_bytes: 300 * 1024 * 1024,
            kv_elements_per_token: 48 * 4 * 256,
            ..Default::default()
        }
    }

    fn gpu_device() -> RuntimeDeviceSettings {
        RuntimeDeviceSettings {
            mode: RuntimeDeviceMode::Gpu,
            ..Default::default()
        }
    }

    #[test]
    fn a_moe_model_too_large_for_the_gpu_keeps_layers_and_moves_experts() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let mut args = vec!["--n-gpu-layers".to_string(), "-1".to_string()];
        let decision =
            place_llama_cpp_experts(&mut args, &gpu_device(), &moe_facts(), None, Some(24 * GIB))
                .unwrap();
        let value = |flag: &str| {
            args.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1].clone())
        };
        assert_eq!(value("--n-gpu-layers").as_deref(), Some("49"));
        let layers: u32 = value("--n-cpu-moe").unwrap().parse().unwrap();
        assert!(layers > 0 && layers < 48, "{layers}");
        assert_eq!(
            args.iter().filter(|arg| *arg == "--n-gpu-layers").count(),
            1
        );
        assert!(decision.contains("--n-cpu-moe"), "{decision}");
    }

    #[test]
    fn an_explicit_expert_offload_or_layer_count_is_kept() {
        let mut device = gpu_device();
        device.cpu_moe_layers = Some(30);
        let mut args = Vec::new();
        apply_llama_cpp_device_override_args(&mut args, &device);
        place_llama_cpp_experts(&mut args, &device, &moe_facts(), None, None).unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--n-cpu-moe", "30"]));
        assert!(args.windows(2).any(|pair| pair == ["--n-gpu-layers", "49"]));

        // Whole-layer offload is the caller's choice: Pumas leaves it. Every
        // layer (`-1`, the GPU profile default) is not a layer offload.
        let mut layered = gpu_device();
        layered.gpu_layers = Some(20);
        assert!(!expert_placement_applies(&layered));
        layered.gpu_layers = Some(-1);
        assert!(expert_placement_applies(&layered));
        assert!(!expert_placement_applies(&RuntimeDeviceSettings {
            mode: RuntimeDeviceMode::Cpu,
            ..Default::default()
        }));
        assert!(!expert_placement_applies(&RuntimeDeviceSettings::default()));
    }

    #[test]
    fn a_moe_model_that_cannot_fit_even_with_every_expert_on_the_cpu_is_refused() {
        let mut args = Vec::new();
        let refusal = place_llama_cpp_experts(
            &mut args,
            &gpu_device(),
            &moe_facts(),
            Some(8192),
            Some(2 * 1024 * 1024 * 1024),
        )
        .unwrap_err();
        assert!(refusal.contains("MiB free"), "{refusal}");
        assert!(args.is_empty());
    }

    #[test]
    fn without_a_gpu_reading_llama_cpp_places_the_experts() {
        let mut args = vec!["--n-gpu-layers".to_string(), "-1".to_string()];
        let decision =
            place_llama_cpp_experts(&mut args, &gpu_device(), &moe_facts(), None, None).unwrap();
        assert_eq!(args, ["--n-gpu-layers", "-1"]);
        assert!(decision.contains("no GPU memory reading"), "{decision}");
    }
}
