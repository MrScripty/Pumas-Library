// The serving validation reply is declared by the backend and generated.
import type { ModelServeValidationResponse as DesktopModelServeValidationResponse } from '@pumas/desktop-contract';
import type {
  ServingStatusEvent as DesktopServingStatusEvent,
  ServingStatusEventKind as DesktopServingStatusEventKind,
  ServingStatusUpdateFeed as DesktopServingStatusUpdateFeed,
} from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';
import type { RuntimeDeviceMode, RuntimeProviderId } from './api-runtime-profiles';
import type { RouterProfileSyncStatus } from '@pumas/desktop-contract';

export type { RouterProfileSyncStatus } from '@pumas/desktop-contract';

export type ServingEndpointMode = 'not_configured' | 'provider_endpoint' | 'pumas_gateway';

export type ServedModelLoadState =
  | 'requested'
  | 'loading'
  | 'loaded'
  | 'unloading'
  | 'unloaded'
  | 'failed';

export type ModelServeErrorSeverity = 'non_critical' | 'critical';

export type ModelServeErrorCode =
  | 'invalid_request'
  | 'model_not_found'
  | 'model_not_executable'
  | 'profile_not_found'
  | 'profile_stopped'
  | 'unsupported_provider'
  | 'unsupported_placement'
  | 'device_unavailable'
  | 'insufficient_memory'
  | 'provider_load_failed'
  | 'missing_runtime'
  | 'invalid_format'
  | 'unsupported_task'
  | 'endpoint_unavailable'
  | 'duplicate_model_alias'
  | 'ambiguous_model_routing'
  | 'unknown';

export interface ModelServeError {
  code: ModelServeErrorCode;
  severity: ModelServeErrorSeverity;
  message: string;
  model_id?: string | null;
  profile_id?: string | null;
  provider?: RuntimeProviderId | null;
}

export interface ModelServingConfig {
  provider: RuntimeProviderId;
  profile_id: string;
  device_mode: RuntimeDeviceMode;
  device_id?: string | null;
  gpu_layers?: number | null;
  tensor_split?: number[] | null;
  context_size?: number | null;
  /** Requests served at once, where the provider mode takes them per run. */
  parallel_requests?: number | null;
  keep_loaded: boolean;
  model_alias?: string | null;
}

export interface ServeModelRequest {
  model_id: string;
  config: ModelServingConfig;
}

export interface UnserveModelRequest {
  model_id: string;
  provider?: RuntimeProviderId | null;
  profile_id?: string | null;
  model_alias?: string | null;
  /** End the responses that run on the model instead of waiting for them. */
  force?: boolean;
}

export type ModelServeValidationResponse = DesktopModelServeValidationResponse;

export interface ServingEndpointStatus {
  endpoint_mode: ServingEndpointMode;
  endpoint_url?: string | null;
  model_count: number;
  message?: string | null;
}

export interface ServedModelStatus {
  model_id: string;
  model_alias?: string | null;
  provider: RuntimeProviderId;
  profile_id: string;
  load_state: ServedModelLoadState;
  device_mode: RuntimeDeviceMode;
  device_id?: string | null;
  gpu_layers?: number | null;
  tensor_split?: number[] | null;
  context_size?: number | null;
  keep_loaded: boolean;
  endpoint_url?: string | null;
  memory_bytes?: number | null;
  loaded_at?: string | null;
  last_error?: ModelServeError | null;
  /** Whether the server returns the model's tool calls as OpenAI `tool_calls`. */
  tool_calls?: ServedOutputParsing | null;
  /** Whether the server returns the model's thinking apart from its answer. */
  reasoning?: ServedOutputParsing | null;
}

/**
 * Whether a serving's server parses one kind of model output, with the parser
 * and what chose it, or why it parses none. Reported for runtimes where Pumas
 * chooses the parser (vLLM, SGLang).
 */
export type ServedOutputParsing =
  | { state: 'available'; parser: string; chosen_by: 'model' | 'preset' }
  | {
      state: 'unavailable';
      reason: 'no_matching_rule' | 'preset_off' | 'not_declared';
      detail: string;
    };

export interface ServingStatusSnapshot {
  schema_version: number;
  cursor: string;
  endpoint: ServingEndpointStatus;
  served_models: ServedModelStatus[];
  last_errors: ModelServeError[];
  router_profiles?: RouterProfileSyncStatus[];
  /** The starts Pumas is busy with now. */
  loads?: LoadInProgress[];
  /** The unloads Pumas is busy with now. */
  unloads?: UnloadInProgress[];
  /** Loaded models that the owner wanted to unload, and that stayed. */
  failed_unloads?: FailedUnload[];
}

/** A model start that is under way. It can take as long as its engine says that it goes on. */
export interface LoadInProgress {
  model_id: string;
  profile_id: string;
  started_at: string;
  /** `unserve_model` ends it. */
  can_be_stopped: boolean;
}

/** The owner's last unload of a model that is still loaded. */
export interface FailedUnload {
  model_id: string;
  profile_id: string;
  failed_at: string;
  reason: string;
  /** A forced unload ends the engine, and these models with it. */
  force_also_stops?: string[];
}

/** An unload that waits for the responses that run on the model. */
export interface UnloadInProgress {
  model_id: string;
  profile_id: string;
  started_at: string;
  waits_for: number;
  /** The other models in the same engine process, which a forced unload can end too. */
  also_stops?: string[];
  forced: boolean;
}

/** How many requests one served model's runtime takes at once, and from where that is known. */
export interface ServedRequestCapacity {
  model_id: string;
  profile_id: string;
  model_alias?: string | null;
  slots?: number | null;
  busy?: number | null;
  context_per_request?: number | null;
  source: 'runtime' | 'launch' | 'runtime_design' | 'unknown';
}

export interface ServingStatusResponse extends BaseResponse {
  snapshot: ServingStatusSnapshot;
  /** Read when the status is requested; update events carry none. */
  request_capacity?: ServedRequestCapacity[];
}

// Declared once by the backend (`/events/serving-status-updates`) and generated.
export type ServingStatusEventKind = DesktopServingStatusEventKind;
export type ServingStatusEvent = DesktopServingStatusEvent;
export type ServingStatusUpdateFeed = DesktopServingStatusUpdateFeed;

export interface ServingStatusUpdateFeedResponse extends BaseResponse {
  feed: ServingStatusUpdateFeed;
}

export interface ServeModelResponse extends BaseResponse {
  loaded: boolean;
  loaded_models_unchanged: boolean;
  status?: ServedModelStatus | null;
  load_error?: ModelServeError | null;
  snapshot?: ServingStatusSnapshot | null;
}

export interface UnserveModelResponse extends BaseResponse {
  unloaded: boolean;
  /** The engine kept the model; with `force` it ends, and these models with it. */
  force_also_stops?: string[];
  snapshot?: ServingStatusSnapshot | null;
}
