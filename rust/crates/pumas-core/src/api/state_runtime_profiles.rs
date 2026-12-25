//! Runtime profile lifecycle helpers used by primary-state IPC dispatch.

use super::runtime_profiles::ManagedRuntimeShutdownSummary;
use super::state::PrimaryState;
use crate::error::PumasError;
use crate::models::{LaunchResponse, RuntimeDeviceMode, RuntimeDeviceSettings, RuntimeProfileId};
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
        None,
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
    parallel_requests: Option<u32>,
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
    let (spec, mut model_path) = prepare_runtime_profile_launch_spec(
        primary,
        spec,
        model_id.as_deref(),
        overrides.as_ref(),
        parallel_requests,
        version_dir,
    )
    .await?;

    if matches!(
        spec.launch_strategy,
        RuntimeProfileLaunchStrategy::InProcessRuntime(_)
    ) {
        // No provider runs inside the Pumas process any more (ADR 0014): the
        // variant stays public, deprecated, but nothing launches it.
        return Err(PumasError::InvalidParams {
            message: "in-process runtime profiles are not supported; every managed runtime \
                      runs as its own process"
                .to_string(),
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
        crate::basalt_distribution::prepare_launch(&mut config, spec.parallel_requests).await?;
    }
    if matches!(
        spec.launch_strategy,
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::StrataServe)
    ) {
        let model_id = model_id
            .as_deref()
            .ok_or_else(|| PumasError::InvalidParams {
                message: "model_id is required to launch a Strata profile".into(),
            })?;
        model_path = Some(
            prepare_strata_launch(primary, model_id, &mut config, &spec, overrides.as_ref())
                .await?,
        );
    }
    let output_parsers = spec.output_parsers.clone();
    let mut receipt = primary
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
            Some(
                crate::runtime_profiles::router_observer::RouterObserverContext {
                    owner: std::sync::Arc::downgrade(
                        &primary.runtime_profile_service.process_owner,
                    ),
                    library: primary.model_library.clone(),
                    serving: primary.serving_service.clone(),
                    liveness: Default::default(),
                },
            ),
        )
        .await?;
    receipt.output_parsers = output_parsers;
    Ok(receipt)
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
    if matches!(
        launch_spec.launch_strategy,
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::LlamaCppRouter
                | RuntimeProfileBinaryLaunchKind::LlamaCppDedicated
        )
    ) {
        if let Some(reason) = crate::process::llama_cpp_launch_refusal(version_dir) {
            return Err(PumasError::InvalidParams {
                message: format!("llama.cpp {tag} cannot be launched: {reason}"),
            });
        }
    }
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
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::SdServe) => {
            BinaryLaunchConfig::sd_server(tag, version_dir)
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::StrataServe,
        ) => BinaryLaunchConfig::strata_server(tag, version_dir),
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OpenAiServer,
        ) => BinaryLaunchConfig::openai_server(tag, version_dir),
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
    parallel_requests: Option<u32>,
    version_dir: &Path,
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
            let context = overrides.and_then(|overrides| overrides.context_size);
            let slots = match parallel_requests.or(launch_spec.parallel_requests) {
                Some(slots) => slots,
                None => {
                    super::serving_slots::dedicated_default_slots(
                        primary,
                        model_id,
                        &model_path,
                        context,
                        device.mode,
                    )
                    .await
                }
            };
            if let Some(message) = crate::serving::parallel_requests::slot_count_refusal(
                crate::serving::parallel_requests::SlotRuntime::LlamaCppDedicated,
                slots,
                context,
            ) {
                return Err(PumasError::InvalidParams { message });
            }
            // A set context is each request's own, so the cache holds it once
            // per slot (see `serving::parallel_requests`).
            let reserved_context = apply_llama_cpp_slot_args(&mut launch_spec, slots, context);
            // Boxed: its state (GGUF read, help probe, GPU readings) would
            // otherwise enlarge every launch's future, Torch's included, and
            // overflow the stack of an unoptimized Windows build.
            Box::pin(apply_llama_cpp_expert_placement(
                primary,
                &mut launch_spec,
                &device,
                &model_path,
                reserved_context,
                model_id,
                version_dir,
            ))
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
        RuntimeProfileLaunchStrategy::BinaryProcess(RuntimeProfileBinaryLaunchKind::SdServe) => {
            let model_id = model_id.ok_or_else(|| PumasError::InvalidParams {
                message: "model_id is required to launch a stable-diffusion.cpp profile".into(),
            })?;
            let library = &primary.model_library;
            if library.get_model(model_id).await?.is_none() {
                return Err(PumasError::ModelNotFound {
                    model_id: model_id.to_string(),
                });
            }
            let model_dir = library.library_root().join(model_id);
            let components = library
                .load_metadata(&model_dir)?
                .and_then(|metadata| metadata.components.map(|components| *components))
                .ok_or_else(|| PumasError::InvalidParams {
                    message: format!(
                        "stable-diffusion.cpp loads {model_id} from several files, and none are \
                         connected yet (it declares no components). Connect them under Parts in \
                         the model's details, or with set_model_components."
                    ),
                })?;
            if components.runtime != crate::sd_cpp_distribution::COMPONENTS_RUNTIME {
                return Err(PumasError::InvalidParams {
                    message: format!(
                        "{model_id}'s components are declared for runtime {:?}, not \
                         stable-diffusion.cpp ({})",
                        components.runtime,
                        crate::sd_cpp_distribution::COMPONENTS_RUNTIME
                    ),
                });
            }
            // Resolved from the library at every launch: a package may have
            // moved or been removed since the declaration was recorded.
            crate::api::components::check_referenced_models(library, &components).await?;
            let components_record = components.clone();
            let root = library.library_root().to_path_buf();
            let own = model_id.to_owned();
            let payload_roots = library.online_volume_payload_roots();
            let resolved = tokio::task::spawn_blocking(move || {
                components.resolve(&root, &own, &payload_roots)
            })
            .await
            .map_err(|err| PumasError::Other(format!("component check failed: {err}")))?
            .map_err(|message| PumasError::InvalidParams { message })?;
            launch_spec.extra_args.extend(
                components_record
                    .launch_args(&resolved)
                    .map_err(|message| PumasError::InvalidParams { message })?,
            );
            if launch_spec.device.mode == RuntimeDeviceMode::Cpu {
                // A CPU preset: every component and its parameters on the
                // CPU, like llama.cpp's `--device none`.
                tracing::info!(model_id, "stable-diffusion.cpp runs on the CPU only");
                launch_spec
                    .extra_args
                    .extend(crate::sd_cpp_distribution::cpu_only_args());
            } else {
                // What the GPU must hold: the components the preset does not
                // run on the CPU.
                let weights = resolved
                    .iter()
                    .filter(|component| !launch_spec.host_slots.contains(&component.slot))
                    .fold(0u64, |sum, component| sum.saturating_add(component.bytes));
                // The runtime computes on the first GPU it sees: measure that
                // one, as the profile's device visibility narrows the set. The
                // readings are NVIDIA's, so only a CUDA build is measured.
                let cuda_build =
                    crate::sd_cpp_distribution::installed_cuda_major(version_dir).is_some();
                let gpu = if cuda_build {
                    let pci_order = cuda_pci_order(&launch_spec);
                    runtime_gpus(primary, &launch_spec)
                        .await
                        .and_then(|gpus| sd_cpp_compute_gpu(gpus, pci_order))
                } else {
                    Err(
                        "the installed build is not a CUDA build, and Pumas reads only NVIDIA \
                         GPU memory"
                            .to_string(),
                    )
                };
                let gpu = gpu
                    .as_ref()
                    .map(|gpu| (gpu.label.as_str(), gpu.free_bytes))
                    .map_err(String::as_str);
                if launch_spec.automatic_placement {
                    let placement = crate::sd_cpp_distribution::memory_placement(weights, gpu);
                    tracing::info!(
                        model_id,
                        reason = placement.reason.as_str(),
                        "stable-diffusion.cpp weight placement"
                    );
                    launch_spec.extra_args.extend(placement.args);
                } else {
                    // The preset chose the placement. Weights it keeps in host
                    // memory get the same GPU budget the automatic offload
                    // sets, unless the preset sets its own.
                    // A flag may be spelled `--flag value` or `--flag=value`.
                    let has = |flag: &str| {
                        launch_spec.extra_args.iter().any(|arg| {
                            arg == flag
                                || arg
                                    .strip_prefix(flag)
                                    .is_some_and(|rest| rest.starts_with('='))
                        })
                    };
                    let unbounded_offload = has("--offload-to-cpu") && !has("--max-vram");
                    if unbounded_offload {
                        match gpu {
                            Ok((_, free)) => launch_spec
                                .extra_args
                                .extend(crate::sd_cpp_distribution::vram_budget_args(free)),
                            Err(reason) => tracing::info!(
                                model_id,
                                reason,
                                "stable-diffusion.cpp split without a --max-vram budget: the \
                                 GPU's free memory is unknown, so the runtime bounds it itself"
                            ),
                        }
                    }
                    tracing::info!(
                        model_id,
                        "stable-diffusion.cpp weight placement chosen by the preset's options"
                    );
                }
            }
            let runtime_dir = launch_spec.runtime_dir.clone();
            let (scratch_args, scratch) =
                tokio::task::spawn_blocking(move || sd_cpp_launch_scratch(&runtime_dir))
                    .await
                    .map_err(|err| {
                        PumasError::Other(format!("stable-diffusion.cpp scratch failed: {err}"))
                    })??;
            launch_spec.extra_args.extend(scratch_args);
            for variable in ["TMPDIR", "TMP", "TEMP"] {
                launch_spec
                    .env_vars
                    .insert(variable.to_string(), scratch.clone());
            }
            selected_model_path = resolved
                .iter()
                .find(|component| matches!(component.slot.as_str(), "diffusion_model" | "model"))
                .map(|component| component.path.clone());
        }
        // Strata prepares its launch from the installed version once the
        // launch configuration exists (`strata_distribution::prepare_launch`).
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::StrataServe,
        ) => {}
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
            RuntimeProfileBinaryLaunchKind::OpenAiServer,
        ) => {
            let model_id = model_id.ok_or_else(|| PumasError::InvalidParams {
                message: "model_id is required to launch an OpenAI-compatible server profile"
                    .into(),
            })?;
            // Boxed: its GPU and memory readings would otherwise enlarge
            // every launch's future.
            selected_model_path = Some(
                Box::pin(prepare_openai_server_launch(
                    primary,
                    &mut launch_spec,
                    model_id,
                    overrides,
                    version_dir,
                ))
                .await?,
            );
        }
        RuntimeProfileLaunchStrategy::BinaryProcess(
            RuntimeProfileBinaryLaunchKind::OllamaServe | RuntimeProfileBinaryLaunchKind::OnnxHost,
        )
        | RuntimeProfileLaunchStrategy::InProcessRuntime(_)
        | RuntimeProfileLaunchStrategy::ExternalOnly => {}
    }

    Ok((launch_spec, selected_model_path))
}

/// Prepare a Tier 1 server's launch of `model_id` (ADR 0014, section 4):
/// the installed build its version tag names, refused for a device mode it
/// does not run; the library package it loads under the model's id; the
/// context the request asks for; the memory it may take, from what is free
/// now less the declared headroom; and the libraries its build preloads.
/// Returns the package directory.
async fn prepare_openai_server_launch(
    primary: &PrimaryState,
    launch_spec: &mut RuntimeProfileLaunchSpec,
    model_id: &str,
    overrides: Option<&RuntimeProfileLaunchOverrides>,
    version_dir: &Path,
) -> std::result::Result<std::path::PathBuf, PumasError> {
    use crate::providers::openai_server::{memory_fraction_args, BuildDevice, LaunchValues};
    let refuse = |message: String| PumasError::InvalidParams { message };
    let behavior = primary
        .serving_service
        .provider_registry()
        .get(launch_spec.provider)
        .ok_or_else(|| refuse("the profile's provider is not registered".into()))?;
    let spec = behavior.openai_server.as_ref().ok_or_else(|| {
        refuse(format!(
            "{} declares no OpenAI-compatible server launch",
            behavior.display_name
        ))
    })?;
    let tag = version_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let build = spec.build_of_tag(tag).ok_or_else(|| {
        refuse(format!(
            "installed {} version {tag:?} names none of its builds ({}); reinstall it",
            behavior.display_name,
            spec.builds
                .iter()
                .map(|build| build.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    if let Some(reason) = build.device_mode_refusal(launch_spec.device.mode) {
        return Err(refuse(format!(
            "{} {tag} cannot serve this preset: {reason}",
            behavior.display_name
        )));
    }
    // Programs the host owns, such as the CUDA compiler, are looked for
    // where the server will look, at every launch: the host may have
    // removed them since the install.
    let set_by_launch = |name: &str| {
        launch_spec
            .env_vars
            .get(name)
            .or_else(|| spec.launch.env.get(name))
            .map(String::as_str)
    };
    if let Some(reason) = build.host_program_refusal(&behavior.display_name, |name| {
        crate::platform::child_environment::owned_child_variable(name, set_by_launch(name))
    }) {
        return Err(refuse(reason));
    }
    // `auto` runs on the build's own device; a CPU build sees no GPU.
    if build.device == BuildDevice::Cpu {
        crate::runtime_profiles::hide_gpus_for_cpu(&mut launch_spec.env_vars);
    }

    let library = &primary.model_library;
    if library.get_model(model_id).await?.is_none() {
        return Err(PumasError::ModelNotFound {
            model_id: model_id.to_string(),
        });
    }
    // Resolved from the model's id at every launch: the library may have
    // moved the model since it was last served.
    let package = library.library_root().join(model_id);
    let config = package.join("config.json");
    if !async_fs::try_exists(&config).await.unwrap_or(false) {
        return Err(refuse(format!(
            "{model_id} has no config.json in its package, so {} cannot load it as a \
             Transformers model",
            behavior.display_name
        )));
    }

    let mut args = spec
        .launch
        .context_args(overrides.and_then(|overrides| overrides.context_size));
    // The parsers the model's own format needs, read from its package at
    // every launch, unless the preset chose them.
    let format = crate::providers::output_parsers::ModelFormat::read(&package).await;
    let (parser_args, parsers) =
        spec.launch
            .output_parsers(&behavior.display_name, &format, &launch_spec.preset_choices);
    for (kind, outcome) in [
        ("tool calls", &parsers.tool_calls),
        ("reasoning", &parsers.reasoning),
    ] {
        if let Some(outcome) = outcome {
            tracing::info!(
                model_id,
                ?outcome,
                "{}: {kind} parser for {model_id}",
                behavior.display_name,
            );
        }
    }
    args.extend(parser_args);
    launch_spec.output_parsers = Some(parsers);
    if let Some(fraction) = &spec.launch.memory_fraction {
        if let Some(headroom) = fraction.headroom_for(build.device) {
            let reading = match build.device {
                BuildDevice::Cuda => {
                    let pci_order = cuda_pci_order(launch_spec);
                    runtime_gpus(primary, launch_spec)
                        .await
                        .and_then(|gpus| sd_cpp_compute_gpu(gpus, pci_order))
                        .map(|gpu| (gpu.label, gpu.total_bytes, gpu.free_bytes))
                }
                BuildDevice::Cpu => system_memory(primary)
                    .await
                    .map(|(total, free)| ("system memory".to_string(), total, free)),
            };
            match reading {
                Ok((device, total, free)) => {
                    args.extend(
                        memory_fraction_args(&fraction.args, headroom, &device, total, free)
                            .map_err(|reason| {
                                refuse(format!(
                                    "{} cannot serve {model_id} now: {reason}",
                                    behavior.display_name
                                ))
                            })?,
                    );
                }
                Err(reason) => tracing::info!(
                    model_id,
                    reason,
                    "{}: the device's free memory is unknown, so the server sizes its memory \
                     itself",
                    behavior.display_name
                ),
            }
        }
    }
    args.append(&mut launch_spec.extra_args);
    let model_dir = child_path_arg(&package)?;
    let host = url::Url::parse(launch_spec.endpoint_url.as_str())
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .ok_or_else(|| refuse("the profile's endpoint URL has no host".into()))?;
    launch_spec.extra_args = spec.launch.interpreter_args(
        &LaunchValues {
            model_dir: &model_dir,
            alias: model_id,
            host: &host,
            port: launch_spec.port.value(),
        },
        &args,
    );

    if !build.preload.is_empty() {
        let lib = version_dir.join("venv").join("lib");
        let mut preload = Vec::new();
        for library in &build.preload {
            let path = lib.join(library);
            if !async_fs::try_exists(&path).await.unwrap_or(false) {
                return Err(refuse(format!(
                    "{} {tag} is missing {}, which its {} build preloads; reinstall it",
                    behavior.display_name,
                    path.display(),
                    build.id
                )));
            }
            preload.push(child_path_arg(&path)?);
        }
        launch_spec
            .env_vars
            .insert("LD_PRELOAD".into(), preload.join(":"));
    }
    Ok(package)
}

/// System memory now: its total and what is available, in bytes.
async fn system_memory(primary: &PrimaryState) -> std::result::Result<(u64, u64), String> {
    let tracker = primary.resource_tracker.clone();
    let snapshot = tokio::task::spawn_blocking(move || tracker.get_system_resources())
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| err.to_string())?;
    Ok((
        snapshot.ram_total,
        snapshot.ram_total.saturating_sub(snapshot.ram_used),
    ))
}

/// Place a mixture-of-experts model's routed experts for a GPU or hybrid
/// llama.cpp launch (see [`crate::runtime_profiles::llama_cpp_placement`]).
///
/// A placement that sets a number of `gpu_layers` is a layer offload and is
/// left as asked. One that sets `cpu_moe_layers` gets every layer on the GPU
/// beside it. Otherwise, for a model whose own GGUF header declares experts,
/// the layers whose experts stay in system memory are chosen from its tensors
/// and the memory free now on the GPUs llama.cpp will see. A GPU placement
/// that cannot fit is refused with the bytes needed and the devices measured;
/// a hybrid one keeps llama.cpp's own placement. A dense model, a CPU or auto
/// placement, a split across GPUs, a build without `--fit`, and GPUs Pumas
/// cannot measure keep llama.cpp's own placement, with the reason logged.
#[allow(clippy::too_many_arguments)]
async fn apply_llama_cpp_expert_placement(
    primary: &PrimaryState,
    launch_spec: &mut RuntimeProfileLaunchSpec,
    device: &RuntimeDeviceSettings,
    model_path: &Path,
    context_size: Option<u32>,
    model_id: &str,
    version_dir: &Path,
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
    let defaults = match llama_cpp_fit_defaults(version_dir).await {
        Ok(defaults) => defaults,
        Err(reason) => {
            tracing::info!("llama.cpp {model_id}: {reason}; llama.cpp places the weights");
            return Ok(());
        }
    };
    // A value the caller set under a short spelling (`-ub`) is read, kept
    // and replaced like its long form.
    launch_spec.extra_args = crate::runtime_profiles::llama_cpp_placement::long_form_flags(
        &launch_spec.extra_args,
        &defaults.aliases,
    );
    let fit = match llama_cpp_fit_settings(&launch_spec.extra_args, &launch_spec.device, &defaults)
    {
        Ok(fit) => fit,
        Err(reason) => {
            tracing::info!("llama.cpp {model_id}: {reason}; llama.cpp places the weights");
            return Ok(());
        }
    };
    let devices = if device.cpu_moe_layers.is_some() {
        Ok(Vec::new())
    } else {
        runtime_gpus(primary, launch_spec).await
    };
    let decision = place_llama_cpp_experts(
        &mut launch_spec.extra_args,
        device,
        &facts,
        context_size,
        devices,
        fit,
    )
    .map_err(|reason| PumasError::InvalidParams {
        message: format!("llama.cpp cannot serve {model_id} on this GPU: {reason}"),
    })?;
    tracing::info!("llama.cpp {model_id}: {decision}");
    Ok(())
}

/// The `--fit` values a placement uses: each one already in the launch
/// arguments, else the profile's, else the build's own default. A zero batch
/// or minimum context is not a value llama.cpp can use and counts as unset. A
/// `--fit-target` with one margin per device keeps llama.cpp's own placement.
fn llama_cpp_fit_settings(
    args: &[String],
    profile: &RuntimeDeviceSettings,
    defaults: &crate::runtime_profiles::llama_cpp_placement::LlamaCppFitDefaults,
) -> std::result::Result<crate::runtime_profiles::llama_cpp_placement::FitSettings, String> {
    let positive = |value: &u64| *value > 0;
    let given = |flag: &str| args.iter().any(|arg| arg == flag);
    let target_mib = match arg_value(args, "--fit-target") {
        Some(value) => value,
        None if given("--fit-target") => {
            return Err("the launch arguments set --fit-target per device".into())
        }
        None => profile
            .fit_target_mib
            .map_or(defaults.target_mib, u64::from),
    };
    Ok(crate::runtime_profiles::llama_cpp_placement::FitSettings {
        target_mib,
        min_context: arg_value(args, "--fit-ctx")
            .filter(positive)
            .or(profile.fit_min_context.map(u64::from).filter(positive))
            .unwrap_or(defaults.min_context),
        ubatch: arg_value(args, "--ubatch-size")
            .filter(positive)
            .or(profile.ubatch_size.map(u64::from).filter(positive))
            .unwrap_or(defaults.ubatch),
    })
}

/// The `--fit` defaults the llama.cpp build installed at `version_dir`
/// reports in its own `--help`, read once per build file.
async fn llama_cpp_fit_defaults(
    version_dir: &Path,
) -> std::result::Result<crate::runtime_profiles::llama_cpp_placement::LlamaCppFitDefaults, String>
{
    use crate::runtime_profiles::llama_cpp_placement::{
        fit_defaults_from_help, LlamaCppFitDefaults,
    };
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type Cache = Mutex<HashMap<std::path::PathBuf, (std::time::SystemTime, LlamaCppFitDefaults)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    /// How long an installed build may take to print its help before the
    /// launch keeps llama.cpp's own placement instead.
    const HELP_RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    let config = BinaryLaunchConfig::llama_cpp_dedicated("help", version_dir, "127.0.0.1", 0, "");
    let binary = config.binary_path.clone();
    let modified = tokio::fs::metadata(&binary)
        .await
        .and_then(|metadata| metadata.modified())
        .map_err(|err| format!("the llama.cpp server is unreadable ({err})"))?;
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some((stamp, defaults)) = cache
        .lock()
        .map_err(|_| "the llama.cpp help cache is poisoned".to_string())?
        .get(&binary)
    {
        if *stamp == modified {
            return Ok(defaults.clone());
        }
    }
    let mut command = std::process::Command::new(&binary);
    crate::platform::child_environment::apply_owned_child_environment(&mut command);
    command
        .envs(&config.env_vars)
        .arg("--help")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let output = tokio::time::timeout(HELP_RESPONSE_TIMEOUT, command.output())
        .await
        .map_err(|_| "the llama.cpp server did not print its --help".to_string())?
        .map_err(|err| format!("the llama.cpp server could not print its --help ({err})"))?;
    let defaults = fit_defaults_from_help(&String::from_utf8_lossy(&output.stdout))?;
    if let Ok(mut cache) = cache.lock() {
        cache.insert(binary, (modified, defaults.clone()));
    }
    Ok(defaults)
}

/// The scratch and access arguments of one `sd-server` launch, and the
/// temporary directory it runs with. The server's catalog, outputs and scripts
/// go to the profile's own scratch (`<runtime_dir>/work`), emptied at every
/// launch; the media view is off. A fresh per-launch key keeps other local
/// users from driving the server: it is written beside the profile's log,
/// where the serving adapter reads it, and only its file is named on the
/// command line. Paths are given as the child process takes them.
fn sd_cpp_launch_scratch(
    runtime_dir: &Path,
) -> std::result::Result<(Vec<String>, String), PumasError> {
    let scratch = runtime_dir.join("work");
    if scratch
        .try_exists()
        .map_err(|err| PumasError::io_with_path(err, &scratch))?
    {
        std::fs::remove_dir_all(&scratch).map_err(|err| PumasError::io_with_path(err, &scratch))?;
    }
    for dir in ["models", "output", "dgl"] {
        std::fs::create_dir_all(scratch.join(dir))
            .map_err(|err| PumasError::io_with_path(err, &scratch))?;
    }
    let key_file = runtime_dir.join(crate::sd_cpp_distribution::API_KEY_FILE);
    crate::sd_cpp_distribution::write_api_key(&key_file)
        .map_err(|err| PumasError::io_with_path(err, &key_file))?;
    let args = vec![
        "--model-dir".to_string(),
        child_path_arg(&scratch.join("models"))?,
        "--output-dir".to_string(),
        child_path_arg(&scratch.join("output"))?,
        "--dgl-dir".to_string(),
        child_path_arg(&scratch.join("dgl"))?,
        "--no-media-view".to_string(),
        "--api-key-file".to_string(),
        child_path_arg(&key_file)?,
    ];
    Ok((args, child_path_arg(&scratch)?))
}

/// `path` as a launched runtime takes it: without a Windows verbatim prefix,
/// and refused when it is not Unicode, since it cannot be passed on unchanged.
fn child_path_arg(path: &Path) -> std::result::Result<String, PumasError> {
    crate::platform::child_process_path(path)
        .into_os_string()
        .into_string()
        .map_err(|_| PumasError::InvalidParams {
            message: format!(
                "{} is not a Unicode path, so it cannot be passed to the runtime unchanged",
                path.display()
            ),
        })
}

/// The GPUs a launched runtime will see, read now, in its device order; or
/// why they cannot be told.
async fn runtime_gpus(
    primary: &PrimaryState,
    launch_spec: &RuntimeProfileLaunchSpec,
) -> std::result::Result<Vec<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice>, String>
{
    let tracker = primary.resource_tracker.clone();
    let readings = tokio::task::spawn_blocking(move || tracker.gpu_devices())
        .await
        .map_err(|err| err.to_string())
        .and_then(|result| result.map_err(|err| err.to_string()));
    let visible = launch_spec
        .env_vars
        .get("CUDA_VISIBLE_DEVICES")
        .cloned()
        .or_else(|| std::env::var("CUDA_VISIBLE_DEVICES").ok());
    let pci_order = cuda_pci_order(launch_spec);
    readings.and_then(|readings| visible_devices(&readings, visible.as_deref(), pci_order))
}

/// Whether CUDA numbers a launch's devices in PCI bus order, as the readings
/// are (`CUDA_DEVICE_ORDER=PCI_BUS_ID`); otherwise it puts the fastest first.
fn cuda_pci_order(launch_spec: &RuntimeProfileLaunchSpec) -> bool {
    launch_spec
        .env_vars
        .get("CUDA_DEVICE_ORDER")
        .cloned()
        .or_else(|| std::env::var("CUDA_DEVICE_ORDER").ok())
        .is_some_and(|order| order == "PCI_BUS_ID")
}

/// The GPU a stable-diffusion.cpp CUDA build computes on among the GPUs it
/// sees (in the readings' PCI bus order): CUDA's device 0. With several GPUs
/// that is the fastest unless CUDA orders them by PCI bus, so which reading
/// it is cannot be told then.
fn sd_cpp_compute_gpu(
    gpus: Vec<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice>,
    pci_order: bool,
) -> std::result::Result<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice, String> {
    if gpus.len() > 1 && !pci_order {
        return Err(format!(
            "{} GPUs are visible and CUDA numbers them fastest first, not in the readings' PCI \
             bus order; set CUDA_DEVICE_ORDER=PCI_BUS_ID or narrow the profile to one device",
            gpus.len()
        ));
    }
    gpus.into_iter()
        .next()
        .ok_or_else(|| "no GPU is visible to the runtime".to_string())
}

/// The GPUs llama.cpp will see among `devices`: those `CUDA_VISIBLE_DEVICES`
/// names (by UUID, or by index when indices are in PCI bus order as the
/// readings are, or there is one GPU), or every GPU when it is unset. The
/// reason when they cannot be told keeps llama.cpp's own placement.
fn visible_devices(
    devices: &[crate::system::GpuDeviceMemory],
    visible: Option<&str>,
    pci_order: bool,
) -> std::result::Result<Vec<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice>, String>
{
    use crate::runtime_profiles::llama_cpp_placement::MeasuredDevice;
    if devices.is_empty() {
        return Err("no GPU memory reading".into());
    }
    let measured = |device: &crate::system::GpuDeviceMemory| MeasuredDevice {
        label: format!("GPU {} ({})", device.index, device.name),
        free_bytes: device.free(),
        total_bytes: device.memory_total,
    };
    let Some(visible) = visible.map(str::trim) else {
        return Ok(devices.iter().map(measured).collect());
    };
    if visible.is_empty() {
        return Err("CUDA_VISIBLE_DEVICES hides every GPU".into());
    }
    let mut chosen: Vec<&crate::system::GpuDeviceMemory> = Vec::new();
    for entry in visible.split(',').map(str::trim) {
        let device = if entry.starts_with("GPU-") {
            let matches: Vec<_> = devices
                .iter()
                .filter(|device| device.uuid.starts_with(entry))
                .collect();
            match matches.as_slice() {
                [only] => *only,
                _ => {
                    return Err(format!(
                        "CUDA_VISIBLE_DEVICES names {entry}, which matches no single GPU"
                    ))
                }
            }
        } else if let Ok(index) = entry.parse::<u32>() {
            if devices.len() > 1 && !pci_order {
                return Err(format!(
                    "CUDA_VISIBLE_DEVICES names GPU {index} in CUDA's own device order, which \
                     differs from the readings' PCI bus order unless CUDA_DEVICE_ORDER is \
                     PCI_BUS_ID"
                ));
            }
            devices
                .iter()
                .find(|device| device.index == index)
                .ok_or_else(|| {
                    format!("CUDA_VISIBLE_DEVICES names GPU {index}, which does not exist")
                })?
        } else {
            return Err(format!(
                "CUDA_VISIBLE_DEVICES names {entry}, which Pumas cannot match to a GPU reading"
            ));
        };
        if !chosen.iter().any(|seen| seen.index == device.index) {
            chosen.push(device);
        }
    }
    Ok(chosen.into_iter().map(measured).collect())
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
/// `facts` on `device`, given the GPUs llama.cpp will see (or why they cannot
/// be measured) and the `--fit` values. Returns the placement for the launch
/// log, or the refusal.
fn place_llama_cpp_experts(
    args: &mut Vec<String>,
    device: &RuntimeDeviceSettings,
    facts: &crate::model_library::GgufTensorPlacement,
    context_size: Option<u32>,
    devices: std::result::Result<
        Vec<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice>,
        String,
    >,
    fit: crate::runtime_profiles::llama_cpp_placement::FitSettings,
) -> std::result::Result<String, String> {
    use crate::runtime_profiles::llama_cpp_placement as placement;
    let fit_args = format!(
        "--fit-target {} MiB, --fit-ctx {}, --ubatch-size {}",
        fit.target_mib, fit.min_context, fit.ubatch
    );
    let place = |args: &mut Vec<String>, cpu_moe: Option<u32>| {
        *args = remove_args_with_values(
            args,
            &[
                "--n-gpu-layers",
                "--fit-target",
                "--fit-ctx",
                "--ubatch-size",
            ],
        );
        args.extend([
            "--n-gpu-layers".to_string(),
            placement::all_layers_arg(facts),
        ]);
        args.extend(fit.args());
        if let Some(layers) = cpu_moe {
            if !args.iter().any(|arg| arg == "--n-cpu-moe") {
                args.extend(["--n-cpu-moe".to_string(), layers.to_string()]);
            }
        }
    };
    if let Some(layers) = device.cpu_moe_layers {
        // `--n-cpu-moe` is already among the device arguments.
        place(args, None);
        return Ok(format!(
            "every layer on the GPU with the routed experts of {layers} of {} layers in system \
             memory, as the placement sets ({fit_args})",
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
    let devices = match devices {
        Ok(devices) if devices.len() == 1 => devices,
        // llama.cpp splits the layers across several GPUs by count, and
        // `--n-cpu-moe` lightens only the first layers, so one budget summed
        // over the GPUs could overfill the last one.
        Ok(devices) if devices.len() > 1 => {
            return Ok(format!(
                "{} GPUs are visible and no split is set; llama.cpp places the experts",
                devices.len()
            ))
        }
        Ok(_) => return Ok("no GPU memory reading; llama.cpp places the experts".to_string()),
        Err(reason) => return Ok(format!("{reason}; llama.cpp places the experts")),
    };
    let measured = devices
        .iter()
        .map(|device| device.label.clone())
        .collect::<Vec<_>>()
        .join(" and ");
    let request = placement::PlacementRequest {
        context_tokens: context_size
            .map(u64::from)
            .or_else(|| arg_value(args, "--ctx-size")),
        devices,
        fit,
    };
    let planned = match placement::plan_expert_placement(facts, &request) {
        Ok(planned) => planned,
        // Hybrid placement lets llama.cpp move whole layers when the experts
        // alone do not make room.
        Err(reason) if device.mode == RuntimeDeviceMode::Hybrid => {
            return Ok(format!("{reason}; llama.cpp places the weights (hybrid)"));
        }
        Err(reason) => return Err(reason),
    };
    match planned {
        placement::ExpertPlacement::CpuExperts { layers, .. } => place(args, Some(layers)),
        placement::ExpertPlacement::AllOnGpu { .. } => place(args, None),
    }
    Ok(format!("{} on {measured} ({fit_args})", planned.describe()))
}

/// The numeric value of `flag` in `args`, when present.
fn arg_value(args: &[String], flag: &str) -> Option<u64> {
    args.windows(2)
        .find(|pair| pair[0] == flag)
        .and_then(|pair| pair[1].parse().ok())
}

/// Gives a dedicated llama.cpp launch `slots` slots, each with `context`
/// tokens of its own when the run sets a context, and returns the tokens the
/// KV cache then holds. The caller has refused counts whose cache would pass
/// llama.cpp's `int` context (`slot_count_refusal`), so the product fits.
fn apply_llama_cpp_slot_args(
    launch_spec: &mut RuntimeProfileLaunchSpec,
    slots: u32,
    context: Option<u32>,
) -> Option<u32> {
    let mut replaced = vec!["--parallel"];
    if context.is_some() {
        replaced.push("--ctx-size");
    }
    launch_spec.extra_args = remove_args_with_values(&launch_spec.extra_args, &replaced);
    launch_spec
        .extra_args
        .retain(|arg| arg != "--kv-unified" && arg != "--no-kv-unified");
    launch_spec
        .extra_args
        .extend(crate::serving::parallel_requests::llama_cpp_slot_args(
            slots, context,
        ));
    launch_spec.parallel_requests = Some(slots);
    context.map(|context| context.saturating_mul(slots))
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
    remove_args_with_values(
        args,
        &[
            "--device",
            "--n-gpu-layers",
            "--tensor-split",
            "--n-cpu-moe",
        ],
    )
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
    args.extend(crate::runtime_profiles::llama_cpp_device_selection_args(
        device,
    ));
    if let Some(gpu_layers) = crate::runtime_profiles::llama_cpp_gpu_layers_arg(device) {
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

fn apply_device_visibility_override_env(
    env_vars: &mut std::collections::HashMap<String, String>,
    device: &RuntimeDeviceSettings,
) {
    for key in crate::runtime_profiles::CPU_HIDDEN_DEVICE_VARIABLES
        .into_iter()
        .chain(["CUDA_DEVICE_ORDER"])
    {
        env_vars.remove(key);
    }

    match device.mode {
        RuntimeDeviceMode::Cpu => {
            crate::runtime_profiles::hide_gpus_for_cpu(env_vars);
        }
        RuntimeDeviceMode::Gpu | RuntimeDeviceMode::SpecificDevice => {
            if let Some(device_id) = device.device_id.as_deref() {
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

fn replace_llama_cpp_models_dir_with_preset(args: &[String], preset_path: &Path) -> Vec<String> {
    let preset_path = crate::platform::child_process_path(preset_path)
        .to_string_lossy()
        .to_string();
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
    // The server gets the plain form of each path: a canonical Windows path is
    // verbatim (`\\?\`), which llama-server need not accept.
    let plain = |path: &Path| {
        crate::platform::child_process_path(path)
            .to_string_lossy()
            .into_owned()
    };
    let mut output = args.to_vec();
    output.push("--model".to_string());
    output.push(plain(model_path));
    if let Some(projector) = crate::runtime_profiles::mmproj::resolve_sibling_mmproj(model_path)? {
        output.extend([
            "--mmproj".to_string(),
            plain(&projector),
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
    if async_fs::try_exists(&spec.pid_file)
        .await
        .map_err(|e| PumasError::io_with_path(e, &spec.pid_file))?
    {
        return Err(PumasError::Other(
            "Runtime PID metadata is unowned; refusing to signal or remove it".to_string(),
        ));
    }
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
    Ok(summary)
}

/// Strata's preparation of a launch (`strata_distribution::prepare_launch`),
/// boxed in this function's own frame: it is a deep future, and built in the
/// launch's frame it would grow the stack of every runtime's launch.
fn prepare_strata_launch<'a>(
    primary: &'a PrimaryState,
    model_id: &'a str,
    config: &'a mut BinaryLaunchConfig,
    spec: &'a RuntimeProfileLaunchSpec,
    overrides: Option<&'a RuntimeProfileLaunchOverrides>,
) -> std::pin::Pin<
    Box<
        dyn std::future::Future<Output = std::result::Result<std::path::PathBuf, PumasError>>
            + Send
            + 'a,
    >,
> {
    Box::pin(async move {
        let (source, home) = strata_model_source(primary, model_id).await?;
        crate::strata_distribution::prepare_launch(
            config,
            source,
            &home,
            &spec.runtime_dir,
            &spec.device,
            overrides,
        )
        .await
    })
}

/// Strata's own state for Pumas: its settings and the files it prepares
/// for each model (derived data, rebuilt when missing).
pub(super) fn strata_home(primary: &PrimaryState) -> crate::strata_distribution::StrataHome {
    crate::strata_distribution::StrataHome::new(
        primary
            .runtime_profile_service
            .launcher_root()
            .join("launcher-data")
            .join(crate::config::PathsConfig::CACHE_DIR_NAME)
            .join("strata"),
    )
}

/// What a Strata launch of `model_id` reads from the library, resolved at
/// each launch, and Strata's own state for Pumas: its settings and the files
/// it prepares for each model (derived data, rebuilt when missing).
pub(super) async fn strata_model_source(
    primary: &PrimaryState,
    model_id: &str,
) -> std::result::Result<
    (
        crate::strata_distribution::ModelSource,
        crate::strata_distribution::StrataHome,
    ),
    PumasError,
> {
    let library = &primary.model_library;
    if library.get_model(model_id).await?.is_none() {
        return Err(PumasError::ModelNotFound {
            model_id: model_id.to_string(),
        });
    }
    // A package may have moved or been removed since the declaration was
    // recorded, so it is resolved again.
    let components = library
        .load_metadata(&library.library_root().join(model_id))?
        .and_then(|metadata| metadata.components.map(|components| *components));
    // A referenced package must still be a library model, not just a
    // directory, as when the declaration was recorded.
    if let Some(components) = &components {
        super::components::check_referenced_models(library, components).await?;
    }
    let home = strata_home(primary);
    Ok((
        crate::strata_distribution::ModelSource {
            library_root: library.library_root().to_path_buf(),
            model_id: model_id.to_owned(),
            primary_file: library.get_primary_model_file(model_id),
            components,
            payload_roots: library.online_volume_payload_roots(),
        },
        home,
    ))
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
            parallel_requests: None,
            runtime_dir: PathBuf::from("/tmp/runtime"),
            pid_file: PathBuf::from("/tmp/runtime/runtime.pid"),
            log_file: PathBuf::from("/tmp/runtime/runtime.log"),
            health_check_url: endpoint_url,
            device: Default::default(),
            automatic_placement: true,
            host_slots: Vec::new(),
            preset_choices: Default::default(),
            output_parsers: None,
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
                    fit_target_mib: None,
                    fit_min_context: None,
                    ubatch_size: None,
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
        assert_eq!(
            launch_spec
                .env_vars
                .get("CUDA_DEVICE_ORDER")
                .map(String::as_str),
            Some("PCI_BUS_ID")
        );

        // A set context is each slot's own: the cache holds it per slot.
        let reserved = apply_llama_cpp_slot_args(&mut launch_spec, 3, Some(8192));
        assert_eq!(reserved, Some(3 * 8192));
        let windows = |spec: &RuntimeProfileLaunchSpec, pair: [&str; 2]| {
            spec.extra_args.windows(2).filter(|w| *w == pair).count()
        };
        assert_eq!(windows(&launch_spec, ["--ctx-size", "24576"]), 1);
        assert_eq!(windows(&launch_spec, ["--ctx-size", "8192"]), 0);
        assert_eq!(windows(&launch_spec, ["--parallel", "3"]), 1);
        assert!(launch_spec.extra_args.contains(&"--no-kv-unified".into()));
        assert_eq!(launch_spec.parallel_requests, Some(3));

        // Without a context the slots share llama.cpp's own cache.
        launch_spec.extra_args = remove_arg_with_value(&launch_spec.extra_args, "--ctx-size");
        let reserved = apply_llama_cpp_slot_args(&mut launch_spec, 4, None);
        assert_eq!(reserved, None);
        assert_eq!(windows(&launch_spec, ["--parallel", "4"]), 1);
        assert_eq!(windows(&launch_spec, ["--parallel", "3"]), 0);
        assert!(launch_spec.extra_args.contains(&"--kv-unified".into()));
        assert!(!launch_spec.extra_args.contains(&"--no-kv-unified".into()));
        assert!(!launch_spec.extra_args.contains(&"--ctx-size".into()));
    }

    #[test]
    fn several_visible_gpus_without_a_split_keep_llama_cpp_placement() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let devices = (0..2)
            .map(
                |index| crate::runtime_profiles::llama_cpp_placement::MeasuredDevice {
                    label: format!("GPU {index} (Test GPU)"),
                    free_bytes: 24 * GIB,
                    total_bytes: 24 * GIB,
                },
            )
            .collect();
        let mut args = vec!["--n-gpu-layers".to_string(), "-1".to_string()];
        let decision = place_llama_cpp_experts(
            &mut args,
            &gpu_device(),
            &moe_facts(),
            None,
            Ok(devices),
            FIT,
        )
        .unwrap();
        assert!(
            decision.contains("2 GPUs are visible and no split is set"),
            "{decision}"
        );
        assert_eq!(args, ["--n-gpu-layers", "-1"]);
    }

    #[test]
    fn fit_values_in_the_launch_arguments_win_and_zero_is_unset() {
        let defaults = crate::runtime_profiles::llama_cpp_placement::LlamaCppFitDefaults {
            target_mib: 1024,
            min_context: 4096,
            ubatch: 512,
            aliases: vec![("-ub".into(), "--ubatch-size".into())],
        };
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let profile = RuntimeDeviceSettings {
            fit_target_mib: Some(2048),
            fit_min_context: Some(8192),
            ubatch_size: Some(256),
            ..gpu_device()
        };

        // No arguments: the profile's values.
        let fit = llama_cpp_fit_settings(&[], &profile, &defaults).unwrap();
        assert_eq!(
            (fit.target_mib, fit.min_context, fit.ubatch),
            (2048, 8192, 256)
        );

        // Arguments win over the profile, for every value alike.
        let args = strings(&[
            "--fit-target",
            "512",
            "--fit-ctx",
            "2048",
            "--ubatch-size",
            "128",
        ]);
        let fit = llama_cpp_fit_settings(&args, &profile, &defaults).unwrap();
        assert_eq!(
            (fit.target_mib, fit.min_context, fit.ubatch),
            (512, 2048, 128)
        );

        // A zero batch or minimum context is unset, in the arguments or the
        // profile; a zero margin is a real margin.
        let zero = RuntimeDeviceSettings {
            fit_target_mib: Some(0),
            fit_min_context: Some(0),
            ubatch_size: Some(0),
            ..gpu_device()
        };
        let fit =
            llama_cpp_fit_settings(&strings(&["--ubatch-size", "0"]), &zero, &defaults).unwrap();
        assert_eq!(
            (fit.target_mib, fit.min_context, fit.ubatch),
            (0, 4096, 512)
        );

        // A short spelling is the same option: `-ub` wins like `--ubatch-size`.
        let args = crate::runtime_profiles::llama_cpp_placement::long_form_flags(
            &strings(&["-ub", "64"]),
            &defaults.aliases,
        );
        let fit = llama_cpp_fit_settings(&args, &profile, &defaults).unwrap();
        assert_eq!(fit.ubatch, 64);
        let mut placed = args.clone();
        place_llama_cpp_experts(
            &mut placed,
            &profile,
            &moe_facts(),
            None,
            one_gpu(64 * 1024 * 1024 * 1024),
            fit,
        )
        .unwrap();
        assert_eq!(
            placed.iter().filter(|arg| *arg == "--ubatch-size").count(),
            1,
            "{placed:?}"
        );
        assert_eq!(value(&placed, "--ubatch-size").as_deref(), Some("64"));

        // One margin per device is llama.cpp's to apply.
        let refusal = llama_cpp_fit_settings(
            &strings(&["--fit-target", "1024,2048"]),
            &profile,
            &defaults,
        )
        .unwrap_err();
        assert!(refusal.contains("per device"), "{refusal}");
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
            parallel_requests: None,
            runtime_dir: PathBuf::from("/tmp/runtime"),
            pid_file: PathBuf::from("/tmp/runtime/runtime.pid"),
            log_file: PathBuf::from("/tmp/runtime/runtime.log"),
            health_check_url: endpoint_url,
            device: Default::default(),
            automatic_placement: true,
            host_slots: Vec::new(),
            preset_choices: Default::default(),
            output_parsers: None,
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
                    fit_target_mib: None,
                    fit_min_context: None,
                    ubatch_size: None,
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
            parallel_requests: None,
            runtime_dir: PathBuf::from("/tmp/runtime"),
            pid_file: PathBuf::from("/tmp/runtime/runtime.pid"),
            log_file: PathBuf::from("/tmp/runtime/runtime.log"),
            health_check_url: endpoint_url,
            device: Default::default(),
            automatic_placement: true,
            host_slots: Vec::new(),
            preset_choices: Default::default(),
            output_parsers: None,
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
                    fit_target_mib: None,
                    fit_min_context: None,
                    ubatch_size: None,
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

    /// llama.cpp v1.1.1's own defaults, as its `--help` reports them.
    const FIT: crate::runtime_profiles::llama_cpp_placement::FitSettings =
        crate::runtime_profiles::llama_cpp_placement::FitSettings {
            target_mib: 1024,
            min_context: 4096,
            ubatch: 512,
        };

    fn one_gpu(
        free: u64,
    ) -> std::result::Result<
        Vec<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice>,
        String,
    > {
        Ok(vec![
            crate::runtime_profiles::llama_cpp_placement::MeasuredDevice {
                label: "GPU 0 (Test GPU)".into(),
                free_bytes: free,
                total_bytes: free,
            },
        ])
    }

    fn value(args: &[String], flag: &str) -> Option<String> {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
    }

    #[test]
    fn a_moe_model_too_large_for_the_gpu_keeps_layers_and_moves_experts() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let mut args = vec!["--n-gpu-layers".to_string(), "-1".to_string()];
        let decision = place_llama_cpp_experts(
            &mut args,
            &gpu_device(),
            &moe_facts(),
            None,
            one_gpu(24 * GIB),
            FIT,
        )
        .unwrap();
        assert_eq!(value(&args, "--n-gpu-layers").as_deref(), Some("49"));
        let layers: u32 = value(&args, "--n-cpu-moe").unwrap().parse().unwrap();
        assert!(layers > 0 && layers < 48, "{layers}");
        assert_eq!(
            args.iter().filter(|arg| *arg == "--n-gpu-layers").count(),
            1
        );
        // The values Pumas sized the placement with are passed explicitly.
        assert_eq!(value(&args, "--fit-target").as_deref(), Some("1024"));
        assert_eq!(value(&args, "--fit-ctx").as_deref(), Some("4096"));
        assert_eq!(value(&args, "--ubatch-size").as_deref(), Some("512"));
        assert!(decision.contains("--n-cpu-moe"), "{decision}");
        assert!(decision.contains("--fit-target 1024 MiB"), "{decision}");
        assert!(decision.contains("on GPU 0 (Test GPU)"), "{decision}");
    }

    #[test]
    fn an_explicit_expert_offload_or_layer_count_is_kept() {
        let mut device = gpu_device();
        device.cpu_moe_layers = Some(30);
        let mut args = Vec::new();
        apply_llama_cpp_device_override_args(&mut args, &device);
        place_llama_cpp_experts(&mut args, &device, &moe_facts(), None, Ok(Vec::new()), FIT)
            .unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--n-cpu-moe", "30"]));
        assert!(args.windows(2).any(|pair| pair == ["--n-gpu-layers", "49"]));
        assert_eq!(args.iter().filter(|arg| *arg == "--n-cpu-moe").count(), 1);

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
    fn a_cpu_placement_disables_every_llama_cpp_device() {
        // `--device none` keeps a Vulkan, Metal, SYCL or OpenCL build off
        // the GPU too; `-ngl 0` and the visibility variables stay.
        let mut args = vec![
            "--device".to_string(),
            "Vulkan0".to_string(),
            "--n-gpu-layers".to_string(),
            "-1".to_string(),
        ];
        let cpu = RuntimeDeviceSettings {
            mode: RuntimeDeviceMode::Cpu,
            ..Default::default()
        };
        args = remove_llama_cpp_device_args(&args);
        apply_llama_cpp_device_override_args(&mut args, &cpu);
        assert_eq!(args, ["--device", "none", "--n-gpu-layers", "0"]);
        let mut env = std::collections::HashMap::from([(
            "GGML_VK_VISIBLE_DEVICES".to_string(),
            "0".to_string(),
        )]);
        apply_device_visibility_override_env(&mut env, &cpu);
        for variable in [
            "CUDA_VISIBLE_DEVICES",
            "HIP_VISIBLE_DEVICES",
            "ROCR_VISIBLE_DEVICES",
            "GGML_VK_VISIBLE_DEVICES",
        ] {
            assert_eq!(
                env.get(variable).map(String::as_str),
                Some(""),
                "{variable}"
            );
        }

        // Other placements leave llama.cpp's device choice alone.
        let mut gpu_args = Vec::new();
        apply_llama_cpp_device_override_args(&mut gpu_args, &gpu_device());
        assert!(!gpu_args.iter().any(|arg| arg == "--device"));
    }

    #[test]
    fn a_moe_model_that_cannot_fit_even_with_every_expert_on_the_cpu_is_refused() {
        let mut args = Vec::new();
        let refusal = place_llama_cpp_experts(
            &mut args,
            &gpu_device(),
            &moe_facts(),
            Some(8192),
            one_gpu(2 * 1024 * 1024 * 1024),
            FIT,
        )
        .unwrap_err();
        assert!(
            refusal.contains("GPU 0 (Test GPU) has 2048 MiB free"),
            "{refusal}"
        );
        assert!(args.is_empty());
    }

    #[test]
    fn a_hybrid_placement_that_cannot_fit_lets_llama_cpp_place_whole_layers() {
        let mut args = vec!["--ctx-size".to_string(), "8192".to_string()];
        let hybrid = RuntimeDeviceSettings {
            mode: RuntimeDeviceMode::Hybrid,
            ..Default::default()
        };
        let decision = place_llama_cpp_experts(
            &mut args,
            &hybrid,
            &moe_facts(),
            Some(8192),
            one_gpu(2 * 1024 * 1024 * 1024),
            FIT,
        )
        .unwrap();
        assert!(
            decision.contains("llama.cpp places the weights (hybrid)"),
            "{decision}"
        );
        assert_eq!(args, ["--ctx-size", "8192"]);
    }

    #[test]
    fn without_a_gpu_reading_llama_cpp_places_the_experts() {
        let mut args = vec!["--n-gpu-layers".to_string(), "-1".to_string()];
        let decision = place_llama_cpp_experts(
            &mut args,
            &gpu_device(),
            &moe_facts(),
            None,
            Err("no GPU memory reading".into()),
            FIT,
        )
        .unwrap();
        assert_eq!(args, ["--n-gpu-layers", "-1"]);
        assert!(decision.contains("no GPU memory reading"), "{decision}");
    }

    #[cfg(unix)]
    #[test]
    fn a_runtime_path_that_is_not_unicode_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(
            child_path_arg(Path::new("/profiles/sd/work")).unwrap(),
            "/profiles/sd/work"
        );
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/profiles/\xffsd/work"));
        let refusal = child_path_arg(path).unwrap_err().to_string();
        assert!(refusal.contains("not a Unicode path"), "{refusal}");
    }

    #[test]
    fn sd_cpp_measures_cuda_device_zero_only_when_it_can_be_told() {
        use crate::runtime_profiles::llama_cpp_placement::MeasuredDevice;
        let gpu = |label: &str| MeasuredDevice {
            label: label.into(),
            free_bytes: 1,
            total_bytes: 1,
        };
        let one = sd_cpp_compute_gpu(vec![gpu("GPU 1 (b)")], false).unwrap();
        assert_eq!(one.label, "GPU 1 (b)");
        let ordered = sd_cpp_compute_gpu(vec![gpu("GPU 0 (a)"), gpu("GPU 1 (b)")], true).unwrap();
        assert_eq!(ordered.label, "GPU 0 (a)");
        let reason =
            sd_cpp_compute_gpu(vec![gpu("GPU 0 (a)"), gpu("GPU 1 (b)")], false).unwrap_err();
        assert!(reason.contains("CUDA_DEVICE_ORDER=PCI_BUS_ID"), "{reason}");
        assert!(sd_cpp_compute_gpu(Vec::new(), true).is_err());
    }

    /// The `sd-server` command line Pumas builds for a model, on this host:
    /// the installed server (`sd-server.exe` on Windows), the declared
    /// component files, the CPU arguments of a CPU preset, and the profile's
    /// scratch and key file, every path in the form the child takes (no
    /// Windows verbatim prefix). No real stable-diffusion.cpp runs.
    #[test]
    fn sd_cpp_command_line_names_the_server_components_scratch_and_key() {
        use crate::model_library::components::ModelComponents;
        let temp = tempfile::tempdir().unwrap();
        // A library path with a space: each path is one argument value.
        let library = temp.path().join("model library");
        let package = library.join("diffusion/flux3-klein");
        std::fs::create_dir_all(&package).unwrap();
        for file in [
            "flux3-klein-Q8_0.gguf",
            "qwen3-vl-4b.gguf",
            "flux2-vae.safetensors",
        ] {
            std::fs::write(package.join(file), b"weights").unwrap();
        }
        let declaration: ModelComponents = serde_json::from_value(serde_json::json!({
            "runtime": "sd-cpp",
            "recipe": "flux3-klein",
            "slots": [
                {"slot": "diffusion_model", "file": "flux3-klein-Q8_0.gguf"},
                {"slot": "llm", "file": "qwen3-vl-4b.gguf"},
                {"slot": "vae", "file": "flux2-vae.safetensors"}
            ]
        }))
        .unwrap();
        let resolved = declaration
            .resolve(&library, "diffusion/flux3-klein", &[])
            .unwrap();
        let mut args = declaration.launch_args(&resolved).unwrap();
        args.extend(crate::sd_cpp_distribution::cpu_only_args());
        let runtime_dir = temp.path().join("runtime-profiles/sd-cpp/sd-cpu");
        std::fs::create_dir_all(runtime_dir.join("work/stale")).unwrap();
        let (scratch_args, scratch) = sd_cpp_launch_scratch(&runtime_dir).unwrap();
        args.extend(scratch_args);

        let flags: Vec<&str> = args
            .iter()
            .map(String::as_str)
            .filter(|arg| arg.starts_with("--"))
            .collect();
        assert_eq!(
            flags,
            [
                "--diffusion-model",
                "--llm",
                "--vae",
                "--backend",
                "--params-backend",
                "--model-dir",
                "--output-dir",
                "--dgl-dir",
                "--no-media-view",
                "--api-key-file",
            ]
        );
        let value = |flag: &str| {
            let at = args.iter().position(|arg| arg == flag).unwrap();
            std::path::PathBuf::from(&args[at + 1])
        };
        assert!(value("--diffusion-model").ends_with("flux3-klein-Q8_0.gguf"));
        assert!(value("--diffusion-model").is_file());
        assert!(value("--model-dir").is_dir());
        // The scratch is emptied at every launch.
        assert!(!runtime_dir.join("work/stale").exists());
        assert_eq!(std::path::PathBuf::from(&scratch), runtime_dir.join("work"));
        // The key is in its file, never on the command line.
        let key = crate::sd_cpp_distribution::read_api_key(&runtime_dir).unwrap();
        assert_eq!(key.len(), 64);
        assert!(!args.iter().any(|arg| arg.contains(&key)));
        assert_eq!(
            value("--api-key-file"),
            runtime_dir.join(crate::sd_cpp_distribution::API_KEY_FILE)
        );
        assert!(!args.iter().any(|arg| arg.starts_with(r"\\?\")), "{args:?}");

        let version_dir = temp.path().join("sd-cpp-versions/master-1283-9c4cbc6+cpu");
        let config = BinaryLaunchConfig::sd_server("master-1283-9c4cbc6+cpu", &version_dir);
        let server = if cfg!(windows) {
            "sd-server.exe"
        } else {
            "sd-server"
        };
        assert_eq!(config.binary_path, version_dir.join(server));
    }

    fn device(index: u32, uuid: &str, free_mib: u64) -> crate::system::GpuDeviceMemory {
        crate::system::GpuDeviceMemory {
            index,
            uuid: uuid.into(),
            name: format!("Test GPU {index}"),
            memory_used: 0,
            memory_total: free_mib * 1024 * 1024,
        }
    }

    #[test]
    fn the_gpus_llama_cpp_sees_are_the_ones_measured() {
        let devices = [
            device(0, "GPU-aaaa-0000", 8192),
            device(1, "GPU-bbbb-1111", 24576),
        ];
        let labels = |result: std::result::Result<
            Vec<crate::runtime_profiles::llama_cpp_placement::MeasuredDevice>,
            String,
        >| {
            result.map(|devices| {
                devices
                    .into_iter()
                    .map(|device| (device.label, device.free_bytes / (1024 * 1024)))
                    .collect::<Vec<_>>()
            })
        };
        // Unset: every GPU, which llama.cpp spreads the layers across.
        assert_eq!(
            labels(visible_devices(&devices, None, false)).unwrap(),
            [
                ("GPU 0 (Test GPU 0)".to_string(), 8192),
                ("GPU 1 (Test GPU 1)".to_string(), 24576)
            ]
        );
        // A specific device (`device_id` 1) by index in PCI bus order, or by UUID.
        assert_eq!(
            labels(visible_devices(&devices, Some("1"), true)).unwrap(),
            [("GPU 1 (Test GPU 1)".to_string(), 24576)]
        );
        assert_eq!(
            labels(visible_devices(&devices, Some("GPU-bbbb"), false)).unwrap(),
            [("GPU 1 (Test GPU 1)".to_string(), 24576)]
        );
        // An index in CUDA's own order cannot be matched on a multi-GPU host.
        let reason = visible_devices(&devices, Some("1"), false).unwrap_err();
        assert!(reason.contains("CUDA_DEVICE_ORDER"), "{reason}");
        // One GPU: its index is unambiguous.
        assert_eq!(
            labels(visible_devices(&devices[..1], Some("0"), false)).unwrap(),
            [("GPU 0 (Test GPU 0)".to_string(), 8192)]
        );
        assert!(visible_devices(&devices, Some("7"), true).is_err());
        assert!(visible_devices(&devices, Some(""), true).is_err());
        assert!(visible_devices(&[], None, true).is_err());

        // Sizing on GPU 1 and not GPU 0: room on 24 GiB, a refusal on 8 GiB
        // names the device it measured.
        let facts = moe_facts();
        let mut args = Vec::new();
        let specific = RuntimeDeviceSettings {
            mode: RuntimeDeviceMode::SpecificDevice,
            device_id: Some("1".into()),
            ..Default::default()
        };
        place_llama_cpp_experts(
            &mut args,
            &specific,
            &facts,
            Some(4096),
            visible_devices(&devices, Some("1"), true),
            FIT,
        )
        .unwrap();
        let refusal = place_llama_cpp_experts(
            &mut Vec::new(),
            &specific,
            &facts,
            Some(4096),
            visible_devices(&devices[..1], Some("0"), true),
            FIT,
        )
        .unwrap_err();
        assert!(
            refusal.contains("GPU 0 (Test GPU 0) has 8192 MiB free"),
            "{refusal}"
        );
    }
}
