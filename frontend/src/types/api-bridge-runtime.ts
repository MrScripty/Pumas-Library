import type { BaseResponse } from './api-common';
import type {
  DeleteGeneratedArtifactReply,
  GeneratedArtifactsReply,
  ModelCapabilitiesReply,
  ModelOperationReply,
  RuntimeProfileStopOutcome,
} from '@pumas/desktop-contract';
import type { TorchRuntimeOptions, TorchRuntimePreviewOutcome, TorchRuntimePreviewRequest, TorchRuntimeProbeReport, TorchStartupTrialOutcome } from './torch-install';
import type {
  LaunchResponse,
  RuntimeLaunchResponse,
  RuntimeStopResponse,
  OllamaCreateModelResponse,
  OllamaListModelsResponse,
  OllamaListRunningResponse,
} from './api-processes';
import type {
  DiskSpaceResponse,
  StatusTelemetrySnapshot,
} from './api-system';
import type {
  ModelRuntimeRoute,
  RuntimeProfileConfig,
  RuntimeProfileMutationResponse,
  RuntimeProviderId,
  RuntimeProfilesSnapshotResponse,
  RuntimeProvidersResponse,
  ClearModelComponentsResponse,
  ModelComponents,
  ModelComponentsResponse,
  ModelPartsResponse,
  ModelRunOptionsDraft,
  ModelRunOptionsResponse,
} from './api-runtime-profiles';
import type {
  ModelServeValidationResponse,
  ServeModelRequest,
  ServeModelResponse,
  ServingStatusResponse,
  UnserveModelRequest,
  UnserveModelResponse,
} from './api-serving';
import type {
  CacheStatusResponse,
  CancelInstallationResponse,
  DismissRuntimeInstallFailureResponse,
  GetActiveVersionResponse,
  GetAvailableVersionsResponse,
  GetDefaultVersionResponse,
  GetInstalledVersionsResponse,
  GetVersionInfoResponse,
  InstallationProgressResponse,
  RemoveVersionResponse,
  RepairVersionResponse,
  RuntimeInstallsResponse,
  SetDefaultVersionResponse,
  SwitchVersionResponse,
  VersionActionResponse,
  VersionRepairResponse,
  VersionStatusResponse,
} from './api-versions';

export interface DesktopBridgeRuntimeAPI {
  // ========================================
  // Status & System
  // ========================================
  get_disk_space(): Promise<DiskSpaceResponse>;
  get_status_telemetry_snapshot(): Promise<StatusTelemetrySnapshot>;

  // ========================================
  // Version Management
  // ========================================
  get_available_versions(
    forceRefresh: boolean | undefined,
    appId: string
  ): Promise<GetAvailableVersionsResponse>;
  get_installed_versions(appId: string): Promise<GetInstalledVersionsResponse>;
  get_active_version(appId: string): Promise<GetActiveVersionResponse>;
  install_version(tag: string, appId?: string, previewId?: string): Promise<VersionActionResponse>;
  get_torch_runtime_options(): Promise<TorchRuntimeOptions>;
  preview_torch_runtime(request: TorchRuntimePreviewRequest): Promise<TorchRuntimePreviewOutcome>;
  get_torch_runtime_probe(tag: string): Promise<TorchRuntimeProbeReport>;
  trial_torch_runtime(tag: string, profileId: string): Promise<TorchStartupTrialOutcome>;
  remove_version(tag: string, appId: string): Promise<RemoveVersionResponse>;
  get_version_repair(tag: string, appId: string): Promise<VersionRepairResponse>;
  repair_version(tag: string, appId: string): Promise<RepairVersionResponse>;
  switch_version(tag: string, appId?: string): Promise<SwitchVersionResponse>;
  get_version_info(tag: string, appId: string): Promise<GetVersionInfoResponse>;
  get_default_version(appId: string): Promise<GetDefaultVersionResponse>;
  set_default_version(tag?: string | null, appId?: string): Promise<SetDefaultVersionResponse>;
  get_version_status(appId: string): Promise<VersionStatusResponse>;

  // ========================================
  // Installation & Progress
  // ========================================
  get_installation_progress(appId: string): Promise<InstallationProgressResponse | null>;
  cancel_installation(appId: string): Promise<CancelInstallationResponse>;
  /**
   * Runtime installations in progress across every version-managed app, and
   * each app's last failed attempt.
   */
  list_runtime_installs(): Promise<RuntimeInstallsResponse>;
  /** Forget the failed attempt of `appId` that started at `startedAt`. */
  dismiss_runtime_install_failure(appId: string, startedAt: string): Promise<DismissRuntimeInstallFailureResponse>;

  // ========================================
  // Cache & Background Fetch
  // ========================================
  get_github_cache_status(appId: string): Promise<CacheStatusResponse>;

  // ========================================
  // Process Management
  // ========================================
  launch_ollama(): Promise<RuntimeLaunchResponse>;
  stop_ollama(): Promise<RuntimeStopResponse>;

  // Local Runtime Profiles
  get_runtime_providers(): Promise<RuntimeProvidersResponse>;
  /** The files a model's runtimes load it from; `recipe` asks about another recipe of `runtime`. */
  get_model_parts(modelId: string, runtime?: string | null, recipe?: string | null): Promise<ModelPartsResponse>;
  set_model_components(modelId: string, components: ModelComponents): Promise<ModelComponentsResponse>;
  clear_model_components(modelId: string): Promise<ClearModelComponentsResponse>;
  /** With a draft, the draft's provider also answers for its context and parallel requests. */
  get_model_run_options(modelId: string, draft?: ModelRunOptionsDraft): Promise<ModelRunOptionsResponse>;

  // Typed model operations and generated artifacts. Preload decodes each
  // reply with its generated declaration; `frontend/src/api/modelOperations.ts`
  // projects them for the views.
  run_model_operation(request: Record<string, unknown>): Promise<ModelOperationReply>;
  get_model_capabilities(model: string, profile?: string | null): Promise<ModelCapabilitiesReply>;
  list_generated_artifacts(): Promise<GeneratedArtifactsReply>;
  delete_generated_artifact(id: string): Promise<DeleteGeneratedArtifactReply>;
  save_generated_artifact(id: string, name?: string | null): Promise<unknown>;
  get_runtime_profiles_snapshot(): Promise<RuntimeProfilesSnapshotResponse>;
  upsert_runtime_profile(
    profile: RuntimeProfileConfig
  ): Promise<RuntimeProfileMutationResponse>;
  delete_runtime_profile(profileId: string): Promise<RuntimeProfileMutationResponse>;
  set_model_runtime_route(route: ModelRuntimeRoute): Promise<RuntimeProfileMutationResponse>;
  clear_model_runtime_route(
    provider: RuntimeProviderId,
    modelId: string
  ): Promise<RuntimeProfileMutationResponse>;
  launch_runtime_profile(
    profileId: string,
    tag?: string | null,
    modelId?: string | null
  ): Promise<LaunchResponse>;
  stop_runtime_profile(profileId: string): Promise<RuntimeProfileStopOutcome>;
  stop_runtime_profile_if_generation(profileId: string, generation: string): Promise<{ success: boolean; stopped: boolean; error?: string }>;
  get_serving_status(): Promise<ServingStatusResponse>;
  validate_model_serving_config(
    request: ServeModelRequest
  ): Promise<ModelServeValidationResponse>;
  serve_model(request: ServeModelRequest): Promise<ServeModelResponse>;
  unserve_model(request: UnserveModelRequest): Promise<UnserveModelResponse>;

  // Ollama Model Management
  ollama_list_models(connectionUrl?: string): Promise<OllamaListModelsResponse>;
  ollama_create_model(
    modelId: string,
    modelName?: string,
    connectionUrl?: string
  ): Promise<OllamaCreateModelResponse>;
  ollama_delete_model(
    modelName: string,
    connectionUrl?: string
  ): Promise<BaseResponse>;
  ollama_load_model(
    modelName: string,
    connectionUrl?: string
  ): Promise<BaseResponse>;
  ollama_unload_model(
    modelName: string,
    connectionUrl?: string
  ): Promise<BaseResponse>;
  ollama_list_running(
    connectionUrl?: string
  ): Promise<OllamaListRunningResponse>;

  // Torch Inference Server
  launch_torch(): Promise<RuntimeLaunchResponse>;
  stop_torch(): Promise<RuntimeStopResponse>;
}
