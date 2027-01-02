/**
 * Electron Preload Script
 *
 * Exposes a secure API to the renderer process via contextBridge.
 * Implements the canonical desktop bridge contract for the renderer process.
 */

import { contextBridge, ipcRenderer, webUtils, type IpcRendererEvent } from 'electron';
import {
  rpcMethodContract,
  withoutUndefinedFields,
  type RpcMethodContract,
  type RpcMethodName,
  type RpcResponse,
} from './rpc-method-registry';
import { decodeModelImportSelection, type ModelImportSelection } from './model-import-picker';
import {
  decodeS3SourceParams,
  type S3SourceConfig,
  type S3SourceImportParams,
} from './s3-sources-contract';
import type {
  LauncherRootSelectionResult,
  LauncherRootStartupState,
} from './launcher-root-recovery';
import type { LauncherRootCommittedPresentation } from './window-presentation';
import type { LibraryUpgradeConfirmation, LibraryUpgradeResult } from './library-upgrade-contract';
import type { LibraryVolumeOpenResult, StaleInstanceReleaseConfirmation, StaleInstanceReleaseResult } from './desktop-contract';
import {
  decodeS3TransferRetryParams, type S3TransferRetryParams,
  decodeS3DiscardParams,
  decodeS3DiscoveryParams, decodeS3AuthenticatedDiscoveryParams,
  type S3DiscoveryParams, type S3AuthenticatedDiscoveryParams,
  decodeS3ImportParams,
  decodeS3BundleImportParams,
  decodeS3AuthenticatedBundleImportParams,
  type S3BundleImportParams,
  type S3AuthenticatedBundleImportParams,
  decodeS3AuthenticatedImportParams,
  type S3AuthenticatedImportParams,
  decodeS3ImportStatusParams,
  decodeS3ImportCancelParams,
  type S3ImportParams,
  type S3CredentialParams,
  decodeStartBackendSetupParams,
  decodeGetBackendSetupParams,
  type ConversionDirection,
  type QuantBackend,
  decodeModelDownloadUpdateOutcome,
  decodeModelLibraryUpdateNotification,
  decodeRuntimeProfileUpdateFeed,
  decodeServingStatusUpdateFeed,
  decodeStatusTelemetryUpdateNotification,
  decodeConnectorStatus,
  decodeRemoteProvidersOutcome,
  decodeUpdateStreamError,
  decodeDownloadResolutionRequest,
  type DownloadResolutionRequest,
  decodeUpdateInferenceSettingsParams,
  decodeUpdateModelNotesParams,
  decodeSwitchVersionParams,
  decodeRuntimeLaunchParams,
  decodeSetDefaultVersionParams,
  decodeInstallVersionParams,
  decodePreviewTorchRuntimeParams,
  decodeGetTorchRuntimeProbeParams,
  decodeTrialTorchRuntimeParams,
  decodeStopRuntimeProfileGenerationParams,
  decodeGetHfDownloadDetailsParams,
  decodeRecoverDownloadParams,
  decodeSetHfTokenParams,
  decodeSetGitHubTokenParams,
  decodeModelIdParams,
  decodeModelPartsParams,
  decodeModelRunOptionsParams,
  decodeSetModelComponentsParams,
  decodeImportBatchParams,
  decodeLibraryUpgradeConfirmation,
  decodeLauncherRootSelectionResult as decodeGeneratedLauncherRootSelectionResult,
  decodeLauncherRootStartupState as decodeGeneratedLauncherRootStartupState,
  decodeLibraryUpgradeResult as decodeGeneratedLibraryUpgradeResult,
  decodeLibraryVolumeOpenResult,
  decodeStaleInstanceReleaseConfirmation,
  decodeStaleInstanceReleaseResult as decodeGeneratedStaleInstanceReleaseResult,
  type DecodeOutcome,
  type ModelDownloadUpdateOutcome,
  type ModelLibraryUpdateNotification,
  type RuntimeProfileUpdateFeed,
  type SearchHfModelsParams,
  type ServingStatusUpdateFeed,
  type StatusTelemetryUpdateNotification,
  type CheckAccessParams,
  type ConnectorStatus,
  type RemoteProvidersOutcome,
  type SetRemoteProviderParams,
  type SetAccessGrantParams,
  type SetAccessSettingsParams,
  type SetNetworkEndpointParams,
  type UseNetworkCertificateParams,
  type SetRequestSchedulerParams,
  type BudgetInput,
  type UsageReportQuery,
} from './desktop-contract';

const launcherRootPresentationTimeoutListeners = new Set<() => void>();
let launcherRootPresentationTimeoutLatched = false;

ipcRenderer.on('launcher-root:presentation-timeout', () => {
  launcherRootPresentationTimeoutLatched = true;
  for (const listener of launcherRootPresentationTimeoutListeners) {
    listener();
  }
});

class LauncherRootRecoveryContractError extends Error {
  readonly code = 'launcher_root_contract_invalid';

  constructor(message: string) {
    super(message);
    this.name = 'LauncherRootRecoveryContractError';
  }
}

/** Decode a renderer-facing result with its generated validator, or throw the stable contract error. */
function decodeOrThrow<T>(outcome: DecodeOutcome<T>, message: string): T {
  if (outcome.status === 'valid') return outcome.value;
  throw new LauncherRootRecoveryContractError(message);
}

function decodeLauncherRootStartupState(value: unknown): LauncherRootStartupState {
  return decodeOrThrow(decodeGeneratedLauncherRootStartupState(value), 'Invalid launcher-root startup state.');
}

function decodeLibraryUpgradeResult(value: unknown): LibraryUpgradeResult {
  return decodeOrThrow(decodeGeneratedLibraryUpgradeResult(value), 'Invalid library upgrade result.');
}

function decodeStaleInstanceReleaseResult(value: unknown): StaleInstanceReleaseResult {
  return decodeOrThrow(decodeGeneratedStaleInstanceReleaseResult(value), 'Invalid stale instance release result.');
}

function decodeLauncherRootSelectionResult(value: unknown): LauncherRootSelectionResult {
  return decodeOrThrow(decodeGeneratedLauncherRootSelectionResult(value), 'Invalid launcher-root selection result.');
}

class DesktopContractError extends Error {
  readonly status: Exclude<DecodeOutcome<never>, { status: 'valid' }>['status'];

  constructor(method: string, outcome: Exclude<DecodeOutcome<never>, { status: 'valid' }>) {
    super(`Desktop contract ${outcome.status} for ${method}: ${outcome.message}`);
    this.name = 'DesktopContractError';
    this.status = outcome.status;
  }
}

function requireDecoded<T>(result: DecodeOutcome<T>, method: string): T {
  if (result.status === 'valid') return result.value;
  throw new DesktopContractError(method, result);
}

/**
 * Electron wraps a rejection from main as `Error invoking remote method
 * '<channel>': Error: <reason>`. Only the reason is the user's to read, so the
 * wrapper is removed here, once, for every invoke: actions then show the
 * backend's sentence as it was written.
 */
const REMOTE_INVOKE_WRAPPER = /^Error invoking remote method '[^']*': (?:[A-Za-z0-9_$]*Error: )?/;

function remoteReason(error: unknown): unknown {
  // Duck-typed: the rejection can come from another realm's Error.
  const message = (error as { message?: unknown } | null)?.message;
  if (typeof message !== 'string') return error;
  const reason = message.replace(REMOTE_INVOKE_WRAPPER, '');
  return reason === message || reason.length === 0 ? error : new Error(reason, { cause: error });
}

function invokeMain(channel: string, ...args: unknown[]): Promise<unknown> {
  return ipcRenderer.invoke(channel, ...args).catch((error: unknown) => {
    throw remoteReason(error);
  });
}

/**
 * Call one backend RPC method through main. The request is decoded with the
 * method's declaration before IPC and the reply before the renderer sees it
 * (`rpc-method-registry.ts`); a value that fails either is a
 * `DesktopContractError`, never a fallback. A refusal from the backend
 * rejects with the backend's own reason (see {@link remoteReason}).
 */
function apiCall<M extends RpcMethodName>(
  method: M,
  params: Record<string, unknown> = {}
): Promise<RpcResponse<M>> {
  const contract: RpcMethodContract = rpcMethodContract(method);
  // An invalid request throws here, synchronously, and never reaches IPC.
  const request = requireDecoded(contract.request(withoutUndefinedFields(params)), `${method} request`);
  return invokeMain('api:call', method, request).then((reply: unknown) =>
    requireDecoded(contract.response(reply), method) as RpcResponse<M>);
}

function withoutUndefined<T extends Record<string, unknown>>(value: T): T {
  return Object.fromEntries(Object.entries(value).filter(([, field]) => field !== undefined)) as T;
}

type UpdateCallbacks<T> = {
  callback: (notification: T) => void;
  onError: (message: string) => void;
};

/**
 * Deliver decoded update-stream payloads. A payload that fails its contract is
 * never dropped silently: its reason goes to `onError`, and the renderer
 * resynchronizes from its RPC snapshot.
 */
function updateListener<T>(
  stream: string,
  decode: (value: unknown) => DecodeOutcome<T>,
  { callback, onError }: UpdateCallbacks<T>
): (event: IpcRendererEvent, payload: unknown) => void {
  return (_event, payload) => {
    const decoded = decode(payload);
    if (decoded.status === 'valid') {
      callback(decoded.value);
      return;
    }
    onError(`Desktop contract ${decoded.status} for ${stream} update: ${decoded.message}`);
  };
}

/**
 * Identifies this document to main's stream-subscription owner, created on the
 * first subscription. Preload runs once per document, so a reload or full-page
 * navigation gets a new identity; main releases the previous page's
 * subscriptions when the new page commits.
 */
let streamPageIdentity: string | null = null;

function streamPage(): string {
  streamPageIdentity ??= Array.from(
    globalThis.crypto.getRandomValues(new Uint8Array(16)),
    (byte) => byte.toString(16).padStart(2, '0')
  ).join('');
  return streamPageIdentity;
}

/**
 * Subscribe to one update stream: decoded payloads go to `callback`; an
 * undeliverable payload, a transport failure reported by main on
 * `<stream>:error`, or a refused subscribe or unsubscribe goes to `onError`.
 * Main counts each subscription for this window's current page and runs the
 * backend stream only while one is held.
 */
function subscribeUpdateStream<T>(
  stream: string,
  decode: (value: unknown) => DecodeOutcome<T>,
  callbacks: UpdateCallbacks<T>
): () => void {
  const listener = updateListener(stream, decode, callbacks);
  const errorListener = updateListener(`${stream} error`, decodeUpdateStreamError, {
    callback: (error) => callbacks.onError(error.message),
    onError: callbacks.onError,
  });
  const reportRefusal = (action: 'subscribe to' | 'unsubscribe from') => (error: unknown) => {
    const message = (error as { message?: unknown } | null)?.message;
    callbacks.onError(typeof message === 'string' && message.length > 0
      ? message
      : `Failed to ${action} ${stream} updates`);
  };
  ipcRenderer.on(`${stream}:update`, listener);
  ipcRenderer.on(`${stream}:error`, errorListener);
  const page = streamPage();
  void invokeMain(`${stream}:subscribe`, page).catch(reportRefusal('subscribe to'));
  return () => {
    ipcRenderer.removeListener(`${stream}:update`, listener);
    ipcRenderer.removeListener(`${stream}:error`, errorListener);
    void invokeMain(`${stream}:unsubscribe`, page).catch(reportRefusal('unsubscribe from'));
  };
}

/**
 * Electron API exposed to the renderer
 * Matches the canonical desktop bridge contract
 */
const electronAPI = {
  // ========================================
  // Status & System
  // ========================================
  // Pull snapshots decode like their push notifications (FE-02).
  get_status_telemetry_snapshot: () =>
    apiCall('get_status_telemetry_snapshot'),
  get_disk_space: () => apiCall('get_disk_space'),

  // ========================================
  // Version Management
  // ========================================
  get_available_versions: (forceRefresh: boolean | undefined, appId: string) =>
    apiCall('get_available_versions', { force_refresh: forceRefresh, app_id: appId }),
  get_installed_versions: (appId: string) => apiCall('get_installed_versions', { app_id: appId }),
  get_active_version: (appId: string) => apiCall('get_active_version', { app_id: appId }),
  install_version: (tag: string, appId?: string, previewId?: string) => {
    const params = requireDecoded(
      decodeInstallVersionParams({ tag, app_id: appId }),
      'install_version request'
    );
    if (previewId !== undefined) {
      if (appId !== 'torch' || typeof previewId !== 'string' || !/^[a-f0-9]{48}$/.test(previewId)) {
        throw new TypeError('Invalid Torch preview ID');
      }
      return apiCall('install_version', { ...params, preview_id: previewId });
    }
    return apiCall('install_version', params);
  },
  get_torch_runtime_options: () => apiCall('get_torch_runtime_options'),
  preview_torch_runtime: async (request: {
    tag: string; build: string; python: string; adapter?: string; extras?: string[]; verified_versions?: boolean;
  }) => {
    const params = requireDecoded(
      decodePreviewTorchRuntimeParams(withoutUndefined(request)), 'preview_torch_runtime request');
    return apiCall('preview_torch_runtime', params);
  },
  get_torch_runtime_probe: async (tag: string) => {
    const params = requireDecoded(decodeGetTorchRuntimeProbeParams({ tag }), 'get_torch_runtime_probe request');
    return apiCall('get_torch_runtime_probe', params);
  },
  trial_torch_runtime: async (tag: string, profileId: string) => {
    const params = requireDecoded(decodeTrialTorchRuntimeParams({ tag, profileId }), 'trial_torch_runtime request');
    return apiCall('trial_torch_runtime', params);
  },
  stop_runtime_profile_if_generation: (profileId: string, generation: string) => {
    if (!profileId || !/^[1-9]\d*$/.test(generation)) {
      throw new TypeError('Conditional profile stop requires a profile ID and valid generation');
    }
    const params = requireDecoded(decodeStopRuntimeProfileGenerationParams({ profileId, generation }), 'stop_runtime_profile_if_generation request');
    return apiCall('stop_runtime_profile_if_generation', params);
  },
  remove_version: (tag: string, appId: string) =>
    apiCall('remove_version', { tag, app_id: appId }),
  get_version_repair: (tag: string, appId: string) =>
    apiCall('get_version_repair', { tag, app_id: appId }),
  repair_version: (tag: string, appId: string) =>
    apiCall('repair_version', { tag, app_id: appId }),
  switch_version: (tag: string, appId?: string) => {
    const params = requireDecoded(
      decodeSwitchVersionParams({ tag, app_id: appId }),
      'switch_version request'
    );
    return apiCall('switch_version', params);
  },
  get_version_info: (tag: string, appId: string) =>
    apiCall('get_version_info', { tag, app_id: appId }),
  get_default_version: (appId: string) => apiCall('get_default_version', { app_id: appId }),
  set_default_version: (tag?: string | null, appId?: string) => {
    const params = requireDecoded(decodeSetDefaultVersionParams(
      tag === undefined ? { app_id: appId } : { tag, app_id: appId }
    ), 'set_default_version request');
    return apiCall('set_default_version', params);
  },
  get_version_status: (appId: string) => apiCall('get_version_status', { app_id: appId }),

  // ========================================
  // Installation & Progress
  // ========================================
  get_installation_progress: (appId: string) =>
    apiCall('get_installation_progress', { app_id: appId }),
  cancel_installation: (appId: string) =>
    apiCall('cancel_installation', { app_id: appId }),
  list_runtime_installs: () => apiCall('list_runtime_installs'),
  dismiss_runtime_install_failure: (appId: string, startedAt: string) =>
    apiCall('dismiss_runtime_install_failure', { app_id: appId, started_at: startedAt }),

  // ========================================
  // Cache & Background Fetch
  // ========================================
  get_github_cache_status: (appId: string) =>
    apiCall('get_github_cache_status', { app_id: appId }),

  // ========================================
  // Process Management
  // ========================================
  get_local_ollama_removal: () => apiCall('get_local_ollama_removal'),
  accept_local_ollama_proposal: (modelId: string) =>
    apiCall('accept_local_ollama_proposal', { model_id: modelId }),
  acknowledge_local_ollama_removal: () => apiCall('acknowledge_local_ollama_removal'),
  remove_local_ollama_versions: () => apiCall('remove_local_ollama_versions', { confirm: true }),
  get_runtime_providers: () =>
    apiCall('get_runtime_providers'),
  get_model_parts: (modelId: string, question: Record<string, unknown> = {}) =>
    apiCall('get_model_parts',
      requireDecoded(decodeModelPartsParams(withoutUndefined({ ...question, model_id: modelId })), 'get_model_parts request')),
  set_model_components: (modelId: string, components: Record<string, unknown>) =>
    apiCall('set_model_components',
      requireDecoded(decodeSetModelComponentsParams({ model_id: modelId, components }), 'set_model_components request')),
  clear_model_components: (modelId: string) =>
    apiCall('clear_model_components',
      requireDecoded(decodeModelIdParams({ model_id: modelId }), 'clear_model_components request')),
  get_model_run_options: (modelId: string, draft?: Record<string, unknown>) =>
    apiCall('get_model_run_options',
      requireDecoded(decodeModelRunOptionsParams({ ...draft, model_id: modelId }), 'get_model_run_options request')),
  get_runtime_profiles_snapshot: () =>
    apiCall('get_runtime_profiles_snapshot'),
  upsert_runtime_profile: (profile: Record<string, unknown>) =>
    apiCall('upsert_runtime_profile', { profile }),
  delete_runtime_profile: (profileId: string) =>
    apiCall('delete_runtime_profile', { profile_id: profileId }),
  set_model_runtime_route: (route: Record<string, unknown>) =>
    apiCall('set_model_runtime_route', { route }),
  clear_model_runtime_route: (provider: string, modelId: string) =>
    apiCall('clear_model_runtime_route', { provider, model_id: modelId }),
  launch_runtime_profile: (profileId: string, tag?: string | null, modelId?: string | null) =>
    apiCall('launch_runtime_profile', { profile_id: profileId, tag, model_id: modelId }),
  stop_runtime_profile: (profileId: string) =>
    apiCall('stop_runtime_profile', { profile_id: profileId }),
  get_serving_status: () => apiCall('get_serving_status'),
  validate_model_serving_config: (request: Record<string, unknown>) =>
    apiCall('validate_model_serving_config', { request }),
  serve_model: (request: Record<string, unknown>) =>
    apiCall('serve_model', { request }),
  unserve_model: (request: Record<string, unknown>) =>
    apiCall('unserve_model', { request }),

  // Torch Inference Server
  launch_torch: () => apiCall('launch_torch',
    requireDecoded(decodeRuntimeLaunchParams({}), 'launch_torch request')
  ),
  stop_torch: () => apiCall('stop_torch',
    requireDecoded(decodeRuntimeLaunchParams({}), 'stop_torch request')
  ),

  // ========================================
  // Model Management
  // ========================================
  get_models: () => apiCall('get_models'),
  scan_shared_storage: () => apiCall('scan_shared_storage'),
  search_hf_models: (
    query: string,
    kind?: string | null,
    limit?: number,
    hydrateLimit?: number,
    refresh?: boolean,
    options?: Pick<SearchHfModelsParams, 'local' | 'session'>
  ) =>
    apiCall('search_hf_models',
      withoutUndefined({
        query, kind, limit, hydrate_limit: hydrateLimit, refresh,
        local: options?.local, session: options?.session,
      })),
  get_card_media_settings: () => apiCall('get_card_media_settings', {}),
  set_card_media_settings: (maxBytes: number, maxFiles: number) =>
    apiCall('set_card_media_settings', { max_bytes: maxBytes, max_files: maxFiles }),
  get_hf_cache_settings: () => apiCall('get_hf_cache_settings', {}),
  set_hf_cache_settings: (maxBytes: number) =>
    apiCall('set_hf_cache_settings', { max_bytes: maxBytes }),
  get_hf_download_details: async (repoId: string, quants?: string[] | null) => {
    const params = requireDecoded(decodeGetHfDownloadDetailsParams({
      repo_id: repoId, ...(quants === undefined ? {} : { quants }),
    }), 'get_hf_download_details');
    return apiCall('get_hf_download_details', params);
  },
  get_related_models: (modelId: string, limit?: number) =>
    apiCall('get_related_models', { model_id: modelId, limit }),
  start_model_download_from_hf: (
    repoId: string,
    family: string,
    officialName: string,
    modelType?: string | null,
    pipelineTag?: string | null,
    releaseDate?: string | null,
    downloadUrl?: string | null,
    quant?: string | null,
    filenames?: string[] | null,
    volumeId?: string | null
  ) =>
    apiCall('start_model_download_from_hf', {
      repo_id: repoId,
      family,
      official_name: officialName,
      model_type: modelType,
      pipeline_tag: pipelineTag,
      release_date: releaseDate,
      download_url: downloadUrl,
      quant,
      filenames,
      volume_id: volumeId,
    }),
  cancel_model_download: (downloadId: string) =>
    apiCall('cancel_model_download', { download_id: downloadId }),
  pause_model_download: (downloadId: string) =>
    apiCall('pause_model_download', { download_id: downloadId }),
  resume_model_download: (downloadId: string) =>
    apiCall('resume_model_download', { download_id: downloadId }),
  inspect_retained_download: (downloadId:string) =>
    apiCall('inspect_retained_download',{download_id:downloadId}),
  resolve_retained_download: (request:DownloadResolutionRequest) =>
    apiCall('resolve_retained_download',
      requireDecoded(decodeDownloadResolutionRequest(request),'resolve_retained_download request')),
  list_model_downloads: () =>
    apiCall('list_model_downloads'),
  resume_partial_download: (modelId: string, recoveryToken: string) =>
    apiCall('resume_partial_download',
      requireDecoded(decodeRecoverDownloadParams({ modelId, recoveryToken }), 'resume_partial_download request')),
  get_library_model_metadata: (modelId: string) =>
    apiCall('get_library_model_metadata', { model_id: modelId }),
  refetch_model_metadata_from_hf: (modelId: string) =>
    apiCall('refetch_model_metadata_from_hf', { model_id: modelId }),
  get_model_documents: (modelId: string) =>
    apiCall('get_model_documents', { model_id: modelId }),
  get_model_prepared_files: (modelId: string) =>
    apiCall('get_model_prepared_files', { model_id: modelId }),
  remove_model_prepared_files: (modelId: string, provider: string, setId: string) =>
    apiCall('remove_model_prepared_files', { model_id: modelId, provider, set_id: setId }),
  backfill_model_companion_files: (modelId: string, dryRun: boolean) =>
    apiCall('backfill_model_companion_files', { model_id: modelId, dry_run: dryRun }),
  backfill_library_companion_files: (dryRun: boolean) =>
    apiCall('backfill_library_companion_files', { dry_run: dryRun }),
  resolve_model_package_facts: (modelId: string) =>
    apiCall('resolve_model_package_facts', { model_id: modelId }),

  // Inference Settings
  get_inference_settings: (modelId: string) =>
    apiCall('get_inference_settings', { model_id: modelId }),
  update_inference_settings: async (modelId: string, inferenceSettings: Record<string, unknown>[]) => {
    const params = requireDecoded(decodeUpdateInferenceSettingsParams({
      model_id: modelId, settings: inferenceSettings,
    }), 'update_inference_settings');
    const result = await apiCall('update_inference_settings', params);
    if (result.model_id !== modelId) {
      throw new DesktopContractError('update_inference_settings', { status: 'invalid', message: 'Response model identity does not match the request.' });
    }
    return result;
  },
  update_model_notes: async (modelId: string, notes?: string | null) => {
    const params = requireDecoded(decodeUpdateModelNotesParams({
      model_id: modelId, ...(notes === undefined ? {} : { notes }),
    }), 'update_model_notes');
    const result = await apiCall('update_model_notes', params);
    if (result.model_id !== modelId) {
      throw new DesktopContractError('update_model_notes', { status: 'invalid', message: 'Response model identity does not match the request.' });
    }
    return result;
  },
  /** Choose a model's category (`null` clears the choice and re-detects it). */
  set_model_category: async (modelId: string, category: string | null) => {
    const result = await apiCall('set_model_category', {
      model_id: modelId, category,
    });
    if (result.model_id !== modelId) {
      throw new DesktopContractError('set_model_category', { status: 'invalid', message: 'Response model identity does not match the request.' });
    }
    return result;
  },

  // HuggingFace Authentication
  set_hf_token: (token: string) =>
    apiCall('set_hf_token', requireDecoded(decodeSetHfTokenParams({ token }), 'set_hf_token request')),
  clear_hf_token: () => apiCall('clear_hf_token'),
  get_hf_auth_status: () => apiCall('get_hf_auth_status'),

  // GitHub API token (raises the release-listing rate limit)
  set_github_token: (token: string) =>
    apiCall('set_github_token', requireDecoded(decodeSetGitHubTokenParams({ token }), 'set_github_token request')),
  clear_github_token: () => apiCall('clear_github_token'),
  get_github_token_status: () => apiCall('get_github_token_status'),

  // ========================================
  // Model Library Import (Phase 1A)
  // ========================================
  search_models_fts: (
    query: string,
    limit?: number,
    offset?: number
  ) =>
    apiCall('search_models_fts', {
      query,
      limit,
      offset,
    }),
  import_batch: (importSpecs: Array<Record<string, unknown>>) =>
    apiCall('import_batch', requireDecoded(decodeImportBatchParams({
      imports: Array.isArray(importSpecs)
        ? importSpecs.map((spec) => (spec && typeof spec === 'object' ? withoutUndefined(spec) : spec))
        : importSpecs,
    }), 'import_batch request')),
  classify_model_import_paths: (paths: string[]) =>
    apiCall('classify_model_import_paths', { paths }),
  plan_model_import: (items: Array<{ path: string; repo_id?: string | null; paths?: string[] }>) =>
    apiCall('plan_model_import', { items }),
  start_source_import: (request: {
    path: string;
    repo_id: string;
    revision?: string | null;
    fetch_missing: boolean;
    paths?: string[];
  }) => apiCall('start_source_import', request),
  reidentify_imported_models: (
    modelIds: string[] | null,
    dryRun: boolean,
    claims?: Record<string, string>
  ) => apiCall('reidentify_imported_models', { model_ids: modelIds, dry_run: dryRun, claims }),
  get_source_lookup_status: () => apiCall('get_source_lookup_status', {}),

  // ========================================
  // Model Import (Phase 2)
  // ========================================
  get_s3_transfer_retry: (operationId?: string) => apiCall('get_s3_transfer_retry', requireDecoded(decodeS3ImportStatusParams({operation_id:operationId ?? null}), 'get_s3_transfer_retry')),
  retry_s3_model_transfer: (request: S3TransferRetryParams) => apiCall('retry_s3_model_transfer', requireDecoded(decodeS3TransferRetryParams(request), 'retry_s3_model_transfer')),
  inspect_persisted_s3_imports: () => apiCall('inspect_persisted_s3_imports', {}),
  list_s3_import_leftovers: () => apiCall('list_s3_import_leftovers', {}),
  discard_s3_import: (operationId: string) => apiCall('discard_s3_import', requireDecoded(decodeS3DiscardParams({operation_id: operationId}), 'discard_s3_import')),
  start_s3_prefix_discovery: (request: S3DiscoveryParams) =>
    apiCall('start_s3_prefix_discovery', requireDecoded(decodeS3DiscoveryParams(request), 'start_s3_prefix_discovery')),
  start_authenticated_s3_prefix_discovery: (request: S3AuthenticatedDiscoveryParams) =>
    apiCall('start_authenticated_s3_prefix_discovery', requireDecoded(decodeS3AuthenticatedDiscoveryParams(request), 'start_authenticated_s3_prefix_discovery')),
  get_s3_prefix_discovery: (operationId?: string) =>
    apiCall('get_s3_prefix_discovery', requireDecoded(decodeS3ImportStatusParams({operation_id: operationId ?? null}), 'get_s3_prefix_discovery')),
  cancel_s3_prefix_discovery: (operationId: string) =>
    apiCall('cancel_s3_prefix_discovery', requireDecoded(decodeS3ImportCancelParams({operation_id: operationId}), 'cancel_s3_prefix_discovery')),
  start_s3_model_bundle_import: (request: S3BundleImportParams) =>
    apiCall('start_s3_model_bundle_import',
      requireDecoded(decodeS3BundleImportParams(request), 'start_s3_model_bundle_import')),
  start_authenticated_s3_model_bundle_import: (request: S3AuthenticatedBundleImportParams) =>
    apiCall('start_authenticated_s3_model_bundle_import',
      requireDecoded(decodeS3AuthenticatedBundleImportParams(request), 'start_authenticated_s3_model_bundle_import')),
  get_s3_model_bundle_import: (operationId?: string) =>
    apiCall('get_s3_model_bundle_import',
      requireDecoded(decodeS3ImportStatusParams({operation_id: operationId ?? null}), 'get_s3_model_bundle_import')),
  start_s3_model_import: (request: S3ImportParams) =>
    apiCall('start_s3_model_import',
      requireDecoded(decodeS3ImportParams(request), 'start_s3_model_import')),
  start_authenticated_s3_model_import: (request: S3AuthenticatedImportParams) =>
    apiCall('start_authenticated_s3_model_import',
      requireDecoded(decodeS3AuthenticatedImportParams(request), 'start_authenticated_s3_model_import')),
  get_s3_model_import: (operationId?: string) =>
    apiCall('get_s3_model_import',
      requireDecoded(decodeS3ImportStatusParams({ operation_id: operationId ?? null }), 'get_s3_model_import')),
  cancel_s3_model_import: (operationId: string) =>
    apiCall('cancel_s3_model_import',
      requireDecoded(decodeS3ImportCancelParams({ operation_id: operationId }), 'cancel_s3_model_import')),
  // Saved S3 sources: main decodes the same closed shapes; a source never
  // carries a secret back, only `has_stored_secret`.
  list_s3_sources: () => apiCall('list_s3_sources', {}),
  create_s3_source: (config: S3SourceConfig, credentials?: S3CredentialParams | null) =>
    apiCall('create_s3_source',
      requireDecoded(decodeS3SourceParams('create_s3_source', withoutUndefined({ config, credentials })), 'create_s3_source')),
  update_s3_source: (id: string, config: S3SourceConfig, credentials?: S3CredentialParams | null) =>
    apiCall('update_s3_source',
      requireDecoded(decodeS3SourceParams('update_s3_source', withoutUndefined({ id, config, credentials })), 'update_s3_source')),
  delete_s3_source: (id: string) =>
    apiCall('delete_s3_source',
      requireDecoded(decodeS3SourceParams('delete_s3_source', { id }), 'delete_s3_source')),
  start_s3_source_import: (request: S3SourceImportParams) =>
    apiCall('start_s3_source_import',
      requireDecoded(decodeS3SourceParams('start_s3_source_import', withoutUndefined({ ...request })), 'start_s3_source_import')),

  // ========================================
  // Typed model operations and generated artifacts. The renderer decodes
  // these replies against the backend's model-operation contract.
  // ========================================
  run_model_operation: (request: Record<string, unknown>) => apiCall('run_model_operation', { request }),
  get_model_capabilities: (model: string, profile?: string | null) =>
    apiCall('get_model_capabilities', withoutUndefined({ model, profile: profile ?? undefined })),
  list_generated_artifacts: () => apiCall('list_generated_artifacts', {}),
  delete_generated_artifact: (id: string) => apiCall('delete_generated_artifact', { id }),
  save_generated_artifact: (id: string, name?: string | null) =>
    invokeMain('artifact:save', id, name ?? null),
  // The backend identifies the file by its path; `filename` is not sent.
  lookup_hf_metadata_for_file: (_filename: string, filePath?: string | null) =>
    apiCall('lookup_hf_metadata_for_file', { file_path: filePath }),
  lookup_hf_metadata_for_bundle_directory: (directoryPath: string) =>
    apiCall('lookup_hf_metadata_for_bundle_directory', { directory_path: directoryPath }),
  detect_sharded_sets: (filePaths: string[]) =>
    apiCall('detect_sharded_sets', { files: filePaths }),
  validate_file_type: (filePath: string) => apiCall('validate_file_type', { file_path: filePath }),
  get_embedded_metadata: (filePath: string) =>
    apiCall('get_embedded_metadata', { file_path: filePath }),

  // ========================================
  // Link Health (Phase 1B)
  // ========================================
  get_link_health: (versionTag?: string | null) =>
    apiCall('get_link_health', { version_tag: versionTag }),
  clean_broken_links: () => apiCall('clean_broken_links'),
  remove_orphaned_links: (versionTag: string) =>
    apiCall('remove_orphaned_links', { version_tag: versionTag }),
  delete_model_with_cascade: (modelId: string) =>
    apiCall('delete_model_with_cascade',
      requireDecoded(decodeModelIdParams({ model_id: modelId }), 'delete_model_with_cascade request')),
  finish_retained_import: (modelId: string) =>
    apiCall('finish_retained_import',
      requireDecoded(decodeModelIdParams({ model_id: modelId }), 'finish_retained_import request')),

  // Library volumes (ADR 0013)
  list_library_volumes: () => apiCall('list_library_volumes'),
  register_library_volume: (path: string, label?: string | null, takeOver?: boolean) =>
    apiCall('register_library_volume', {
      path,
      label: label ?? undefined,
      take_over: takeOver === true ? true : undefined,
    }),
  check_library_volume: (path: string) => apiCall('check_library_volume', { path }),
  unregister_library_volume: (volumeId: string) =>
    apiCall('unregister_library_volume', { volume_id: volumeId }),
  move_model_to_volume: async (modelId: string, volumeId: string) => {
    const result = await apiCall('move_model_to_volume', { model_id: modelId, volume_id: volumeId });
    if (result.result.outcome === 'accepted' && result.result.status.model_id !== modelId) {
      throw new DesktopContractError('move_model_to_volume', { status: 'invalid', message: 'Response model identity does not match the request.' });
    }
    return result;
  },
  cancel_model_move: (modelId: string) =>
    apiCall('cancel_model_move', { model_id: modelId }),
  forget_library_volume: (volumeId: string, confirmation?: string | null) =>
    apiCall('forget_library_volume', { volume_id: volumeId, confirmation: confirmation ?? undefined }),
  choose_library_volume_records: (volumeId: string, keep: 'volume' | 'library') =>
    apiCall('choose_library_volume_records', { volume_id: volumeId, keep }),
  find_library_volumes: () => apiCall('find_library_volumes'),
  open_found_library_volume: (foundId: string) =>
    apiCall('open_found_library_volume', { found_id: foundId }),
  dismiss_found_library_volume: (foundId: string, dismissed: boolean) =>
    apiCall('dismiss_found_library_volume', { found_id: foundId, dismissed }),

  set_model_link_exclusion: (modelId: string, appId: string, excluded: boolean) =>
    apiCall('set_model_link_exclusion', { model_id: modelId, app_id: appId, excluded }),
  get_link_exclusions: (appId: string) =>
    apiCall('get_link_exclusions', { app_id: appId }),
  generate_model_migration_dry_run_report: () =>
    apiCall('generate_model_migration_dry_run_report'),
  execute_model_migration: () => apiCall('execute_model_migration'),
  list_model_migration_reports: () => apiCall('list_model_migration_reports'),
  delete_model_migration_report: (reportPath: string) =>
    apiCall('delete_model_migration_report', { report_path: reportPath }),
  prune_model_migration_reports: (keepLatest: number) =>
    apiCall('prune_model_migration_reports', { keep_latest: keepLatest }),

  // ========================================
  // Model Format Conversion
  // ========================================
  start_model_conversion: (
    modelId: string,
    direction: ConversionDirection,
    targetQuant?: string | null,
    outputName?: string | null,
    imatrixCalibrationFile?: string | null,
    forceImatrix?: boolean | null
  ) =>
    apiCall('start_model_conversion', {
      model_id: modelId,
      direction,
      target_quant: targetQuant,
      output_name: outputName,
      imatrix_calibration_file: imatrixCalibrationFile,
      force_imatrix: forceImatrix,
    }),
  cancel_model_conversion: (conversionId: string) =>
    apiCall('cancel_model_conversion', { conversion_id: conversionId }),
  list_model_conversions: () => apiCall('list_model_conversions'),
  check_conversion_environment: () => apiCall('check_conversion_environment'),
  start_conversion_setup: (expectedPreviousOperationId?: string | null) => apiCall('start_conversion_setup', { expected_previous_operation_id: expectedPreviousOperationId ?? null }),
  get_conversion_setup: () => apiCall('get_conversion_setup'),
  start_backend_setup: (backend: QuantBackend, expectedPreviousOperationId?: string | null) =>
    apiCall('start_backend_setup',
      requireDecoded(decodeStartBackendSetupParams({ backend, expected_previous_operation_id: expectedPreviousOperationId ?? null }), 'start_backend_setup request')),
  get_backend_setup: (backend: QuantBackend) =>
    apiCall('get_backend_setup',
      requireDecoded(decodeGetBackendSetupParams({ backend }), 'get_backend_setup request')),
  get_backend_status: () => apiCall('get_backend_status'),

  // ========================================
  // Size Calculation
  // ========================================
  calculate_release_size: (tag: string) => apiCall('calculate_release_size', { tag }),

  // ========================================
  // Launcher Updates
  // ========================================
  get_launcher_version: () => apiCall('get_launcher_version'),
  check_launcher_updates: (forceRefresh?: boolean) =>
    apiCall('check_launcher_updates', { force_refresh: forceRefresh }),

  // ========================================
  // Utility - Electron-native implementations
  // ========================================
  open_url: async (url: string) => {
    await invokeMain('shell:openExternal', url);
    return { success: true };
  },

  open_path: async (path: string) => {
    return await apiCall('open_path', { path });
  },

  get_launcher_root_state: async () => {
    return decodeLauncherRootStartupState(
      await invokeMain('launcher:getRootState')
    );
  },

  get_launcher_root_bootstrap: () => {
    return decodeLauncherRootStartupState(
      ipcRenderer.sendSync('launcher:getRootBootstrap')
    );
  },

  notify_launcher_root_presentation_committed: async (
    presentation: LauncherRootCommittedPresentation
  ) => {
    await invokeMain('launcher-root:presentation-committed', presentation);
  },

  onLauncherRootPresentationTimeout: (callback: () => void): (() => void) => {
    launcherRootPresentationTimeoutListeners.add(callback);
    if (launcherRootPresentationTimeoutLatched) {
      callback();
    }
    return () => {
      launcherRootPresentationTimeoutListeners.delete(callback);
    };
  },

  upgrade_launcher_library: async (confirmation: LibraryUpgradeConfirmation) => {
    const confirmed = decodeOrThrow(
      decodeLibraryUpgradeConfirmation(confirmation),
      'Library upgrade requires both confirmations.'
    );
    return decodeLibraryUpgradeResult(await invokeMain('launcher:upgradeLibrary', confirmed));
  },

  release_stale_launcher_instance: async (confirmation: StaleInstanceReleaseConfirmation) => {
    const confirmed = decodeOrThrow(
      decodeStaleInstanceReleaseConfirmation(confirmation),
      'Releasing the library entry requires confirming that exact entry.'
    );
    return decodeStaleInstanceReleaseResult(await invokeMain('launcher:releaseStaleInstance', confirmed));
  },

  select_launcher_root: async () => {
    return decodeLauncherRootSelectionResult(
      await invokeMain('launcher:chooseLibraryRoot')
    );
  },

  open_library_volume: async (folder: string | null): Promise<LibraryVolumeOpenResult> =>
    decodeOrThrow(
      decodeLibraryVolumeOpenResult(await invokeMain('launcher:openLibraryVolume', folder)),
      'Invalid library volume result.'
    ),

  open_active_install: (appId: string) => apiCall('open_active_install', { app_id: appId }),

  close_window: async () => {
    await invokeMain('window:close');
    return { success: true };
  },

  // Model Import Dialog - uses Electron's native dialog
  open_model_import_dialog: async (): Promise<ModelImportSelection> => {
    try {
      const result: unknown = await invokeMain('dialog:openFile', {
        title: 'Select Model Files or Folders',
        properties: ['openFile', 'openDirectory', 'multiSelections'],
        filters: [
          {
            name: 'Model Files',
            extensions: ['safetensors', 'ckpt', 'gguf', 'pt', 'bin', 'pth', 'onnx'],
          },
          { name: 'All Files', extensions: ['*'] },
        ],
      });
      return decodeModelImportSelection(result);
    } catch {
      return { status: 'unavailable' };
    }
  },

  // ========================================
  // Plugin System
  // ========================================
  get_plugins: () => apiCall('get_plugins'),
  get_connectors: () => apiCall('get_connectors'),
  get_connector_status: (connectorId?: string) => apiCall('get_connector_status', connectorId ? { connector_id: connectorId } : {}),
  install_connector: (connectorId: string, version?: string, source?: string) => apiCall('install_connector', { connector_id: connectorId, ...(version ? { version } : {}), ...(source ? { source } : {}) }),
  restore_connector_install: (connectorId: string) => apiCall('restore_connector_install', { connector_id: connectorId }),
  list_connector_versions: (connectorId: string, forceRefresh = false) => apiCall('list_connector_versions', { connector_id: connectorId, force_refresh: forceRefresh }),
  list_connector_cloud_models: (connectorId: string) => apiCall('list_connector_cloud_models', { connector_id: connectorId }),
  read_connector_enrollment_code: (connectorId: string, inviteCode: string, server?: string) => apiCall('read_connector_enrollment_code', { connector_id: connectorId, invite_code: inviteCode, ...(server ? { server } : {}) }),
  start_connector_enrollment: (connectorId: string, inviteCode: string, server?: string) => apiCall('start_connector_enrollment', { connector_id: connectorId, invite_code: inviteCode, ...(server ? { server } : {}) }),
  cancel_connector_enrollment: (connectorId: string) => apiCall('cancel_connector_enrollment', { connector_id: connectorId }),
  accept_connector_notice: (connectorId: string, version: string) => apiCall('accept_connector_notice', { connector_id: connectorId, version }),
  set_connector_sharing: (connectorId: string, enabled: boolean, abort = false) => apiCall('set_connector_sharing', { connector_id: connectorId, enabled, abort }),
  set_connector_policy: (policy: { connector_id: string; picked_models?: { model_id: string; alias?: string }[]; allowed_endpoints?: string[]; allow_tools?: boolean; vouched_only?: boolean }) => apiCall('set_connector_policy', policy),
  remove_connector_enrollment: (connectorId: string) => apiCall('remove_connector_enrollment', { connector_id: connectorId }),
  get_remote_providers: () => apiCall('get_remote_providers'),
  set_remote_provider: (change: SetRemoteProviderParams) => apiCall('set_remote_provider', change),
  get_remote_catalog: (providerId: string) => apiCall('get_remote_catalog', { provider_id: providerId }),
  refresh_remote_catalog: (providerId: string) => apiCall('refresh_remote_catalog', { provider_id: providerId }),
  get_usage_report: (query: UsageReportQuery) => apiCall('get_usage_report', query),
  set_usage_settings: (settings: { retention_days: number | null }) => apiCall('set_usage_settings', settings),
  clear_usage_records: () => apiCall('clear_usage_records'),
  get_budgets: () => apiCall('get_budgets'),
  set_budget: (budget: BudgetInput) => apiCall('set_budget', budget),
  remove_budget: (id: string) => apiCall('remove_budget', { id }),
  get_access_policy: () => apiCall('get_access_policy'),
  set_access_grant: (grant: SetAccessGrantParams) => apiCall('set_access_grant', grant),
  remove_access_grant: (grantId: string) => apiCall('remove_access_grant', { grant_id: grantId }),
  check_access: (query: CheckAccessParams) => apiCall('check_access', query),
  set_access_settings: (settings: SetAccessSettingsParams) => apiCall('set_access_settings', settings),
  create_endpoint_key: (label: string, user?: string) => apiCall('create_endpoint_key', { label, ...(user ? { user } : {}) }),
  rotate_endpoint_key: (keyId: string) => apiCall('rotate_endpoint_key', { key_id: keyId }),
  revoke_endpoint_key: (keyId: string) => apiCall('revoke_endpoint_key', { key_id: keyId }),
  get_network_endpoint: () => apiCall('get_network_endpoint'),
  set_network_endpoint: (change: SetNetworkEndpointParams) => apiCall('set_network_endpoint', change),
  create_network_certificate: () => apiCall('create_network_certificate'),
  use_network_certificate: (certificate: UseNetworkCertificateParams) => apiCall('use_network_certificate', certificate),
  get_request_scheduler: () => apiCall('get_request_scheduler'),
  set_request_scheduler: (change: SetRequestSchedulerParams) => apiCall('set_request_scheduler', change),
  set_key_may_be_interactive: (keyId: string, may: boolean) => apiCall('set_key_may_be_interactive', { key_id: keyId, may_be_interactive: may }),
  set_key_may_load: (keyId: string, mayLoad: boolean) => apiCall('set_key_may_load', { key_id: keyId, may_load: mayLoad }),
  cancel_waiting_request: (id: number) => apiCall('cancel_waiting_request', { id }),
  set_model_pinned: (modelId: string, pinned: boolean) => apiCall('set_model_pinned', { model_id: modelId, pinned }),
  end_model_lease: (id: number) => apiCall('end_model_lease', { id }),
  forget_model_run: (modelId: string, profileId: string) => apiCall('forget_model_run', { model_id: modelId, profile_id: profileId }),

  // ========================================
  // Window Controls (Electron-specific)
  // ========================================
  minimizeWindow: () => invokeMain('window:minimize'),
  maximizeWindow: () => invokeMain('window:maximize'),
  getTheme: () => invokeMain('theme:get'),
  onModelLibraryUpdate: (
    callback: (notification: ModelLibraryUpdateNotification) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('model-library', decodeModelLibraryUpdateNotification,
    { callback, onError }),
  onModelDownloadUpdate: (
    callback: (notification: ModelDownloadUpdateOutcome) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('model-download', decodeModelDownloadUpdateOutcome,
    { callback, onError }),
  onRuntimeProfileUpdate: (
    callback: (notification: RuntimeProfileUpdateFeed) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('runtime-profile', decodeRuntimeProfileUpdateFeed,
    { callback, onError }),
  onServingStatusUpdate: (
    callback: (notification: ServingStatusUpdateFeed) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('serving-status', decodeServingStatusUpdateFeed,
    { callback, onError }),
  onStatusTelemetryUpdate: (
    callback: (notification: StatusTelemetryUpdateNotification) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('status-telemetry', decodeStatusTelemetryUpdateNotification,
    { callback, onError }),
  onConnectorUpdate: (
    callback: (status: ConnectorStatus) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('connector', decodeConnectorStatus,
    { callback, onError }),
  onRemoteProviderUpdate: (
    callback: (providers: RemoteProvidersOutcome) => void,
    onError: (message: string) => void
  ): (() => void) => subscribeUpdateStream('remote-provider', decodeRemoteProvidersOutcome,
    { callback, onError }),

  // ========================================
  // File Utilities (for drag-and-drop)
  // ========================================
  /**
   * Get the filesystem path for a dropped file.
   * Required for sandboxed renderer to access file paths.
   */
  getPathForFile: (file: File): string => {
    return webUtils.getPathForFile(file);
  },
};

// Expose the API to the renderer process
contextBridge.exposeInMainWorld('electronAPI', electronAPI);


// Type declaration for the exposed API
export type ElectronAPI = typeof electronAPI;
