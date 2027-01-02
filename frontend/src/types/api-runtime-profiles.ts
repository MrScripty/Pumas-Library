import type { RuntimeProfileMutationResponse as DesktopRuntimeProfileMutationResponse } from '@pumas/desktop-contract';
import type {
  RuntimeProfileConfig as DesktopRuntimeProfileConfig,
  RuntimeProfileStatus as DesktopRuntimeProfileStatus,
  RuntimeProfileEvent as DesktopRuntimeProfileEvent,
  RuntimeProfileEventKind as DesktopRuntimeProfileEventKind,
  RuntimeProfileUpdateFeed as DesktopRuntimeProfileUpdateFeed,
  RuntimeProviderDescriptor as DesktopRuntimeProviderDescriptor,
  RuntimeProvidersOutcome as DesktopRuntimeProvidersOutcome,
  RuntimeProviderId as DesktopRuntimeProviderId,
  RuntimeProviderMode as DesktopRuntimeProviderMode,
  ModelRunOptionsOutcome as DesktopModelRunOptionsOutcome,
  ModelRunOptions as DesktopModelRunOptions,
  ProviderRunOption as DesktopProviderRunOption,
  ModelPartsOutcome as DesktopModelPartsOutcome,
  ModelPartsParams as DesktopModelPartsParams,
  ModelComponentsOutcome as DesktopModelComponentsOutcome,
  ClearedModelComponentsOutcome as DesktopClearedModelComponentsOutcome,
  PlacementEstimate as DesktopPlacementEstimate,
  PlacementFit as DesktopPlacementFit,
  ServingRequestControl as DesktopServingRequestControl,
} from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';

// Declared once by the backend (`RuntimeProviderId`, `RuntimeProviderMode`) and
// generated, so a provider the backend adds reaches every exhaustive table here.
export type RuntimeProviderId = DesktopRuntimeProviderId;

export type RuntimeProviderMode = DesktopRuntimeProviderMode;

export type RuntimeManagementMode = 'managed' | 'external';

export type RuntimeDeviceMode = 'auto' | 'cpu' | 'gpu' | 'hybrid' | 'specific_device';

export type LlamaCppProfileMode = 'router' | 'dedicated';

// Declared once by the backend provider registry (`get_runtime_providers`) and
// generated: each provider's runtime app id, whether that app is version
// managed, and the modes its profiles may use.
export type RuntimeProviderInfo = DesktopRuntimeProviderDescriptor;
export type RuntimeProvidersResponse = DesktopRuntimeProvidersOutcome;

// Declared by the backend (`get_model_run_options`) and generated: for one
// library model, every engine's verdict with its refusal reason, and the
// memory each placement would add against the free memory sampled now.
export type ModelRunOptionsResponse = DesktopModelRunOptionsOutcome;
export type ModelRunOptions = DesktopModelRunOptions;
export type ProviderRunOption = DesktopProviderRunOption;
export type PlacementEstimate = DesktopPlacementEstimate;
export type PlacementFit = DesktopPlacementFit;
export type ParallelRequestsPlan = NonNullable<ProviderRunOption['parallel_requests']>;

// Declared by the backend (`get_model_parts`) and generated: the files a
// model's runtimes load it from, what is connected and what could be.
export type ModelPartsResponse = DesktopModelPartsOutcome;
export type ModelParts = ModelPartsResponse['parts'];
/** What to ask beside the model; `candidates: false` leaves out the search for files that fit. */
export type ModelPartsQuestion = Omit<DesktopModelPartsParams, 'model_id'>;
export type RuntimeParts = ModelParts['runtimes'][number];
export type ModelPart = RuntimeParts['parts'][number];
export type PartFile = ModelParts['files'][number];
export type PartFit = ModelPart['candidates'][number]['fit'];
export type ModelComponentsResponse = DesktopModelComponentsOutcome;
export type ModelComponents = NonNullable<ModelComponentsResponse['components']>;
export type ClearModelComponentsResponse = DesktopClearedModelComponentsOutcome;

/** The run being set up, sent with `get_model_run_options`. */
export interface ModelRunOptionsDraft {
  profile_id?: string | null;
  device_mode?: RuntimeDeviceMode | null;
  context_size?: number | null;
  parallel_requests?: number | null;
}
export type ServingRequestControl = DesktopServingRequestControl;

export type RuntimeLifecycleState =
  | 'unknown'
  | 'stopped'
  | 'starting'
  | 'running'
  | 'stopping'
  | 'failed'
  | 'external';

export interface RuntimeDeviceSettings {
  mode: RuntimeDeviceMode;
  device_id?: string | null;
  gpu_layers?: number | null;
  tensor_split?: number[] | null;
}

export interface RuntimeSchedulerSettings {
  auto_load: boolean;
  max_concurrent_models?: number | null;
  keep_alive_seconds?: number | null;
  parallel_requests?: number | null;
}

// Declared once by the backend (`RuntimeProfileConfig`) and generated. A managed
// profile's `runtime_version` pins the installed runtime version it launches;
// absent or null follows the runtime's active version.
export type RuntimeProfileConfig = DesktopRuntimeProfileConfig;

export interface ModelRuntimeRoute {
  provider: RuntimeProviderId;
  model_id: string;
  profile_id?: string | null;
  auto_load: boolean;
  /** The name clients call the model by when a serve request gives none. */
  model_alias?: string | null;
}

// Declared once by the backend (`RuntimeProfileStatus`) and generated.
// `runtime_version` is the installed version a running instance launched from.
export type RuntimeProfileStatus = DesktopRuntimeProfileStatus;

export interface RuntimeProfilesSnapshot {
  schema_version: number;
  cursor: string;
  profiles: RuntimeProfileConfig[];
  routes: ModelRuntimeRoute[];
  statuses: RuntimeProfileStatus[];
  default_profile_id?: string | null;
}

// Declared once by the backend (`/events/runtime-profile-updates`) and generated.
export type RuntimeProfileEventKind = DesktopRuntimeProfileEventKind;
export type RuntimeProfileEvent = DesktopRuntimeProfileEvent;
export type RuntimeProfileUpdateFeed = DesktopRuntimeProfileUpdateFeed;

export interface RuntimeProfilesSnapshotResponse extends BaseResponse {
  snapshot: RuntimeProfilesSnapshot;
}

export interface RuntimeProfileUpdateFeedResponse extends BaseResponse {
  feed: RuntimeProfileUpdateFeed;
}

// Declared by the backend (profile and route mutations) and generated.
export type RuntimeProfileMutationResponse = DesktopRuntimeProfileMutationResponse;
