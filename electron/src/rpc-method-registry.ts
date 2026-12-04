/**
 * The renderer's RPC contract: every method the desktop bridge may call, with
 * the decoders for its request and its reply.
 *
 * A method is here only while a preload bridge method calls it; main refuses
 * any other method. Each decoder is generated from the Rust-exported
 * declaration (`@pumas/desktop-contract`), except saved S3 sources, whose
 * closed Electron decoders live in `s3-sources-contract.ts`. Preload decodes the
 * request before IPC and the reply before the renderer sees it; main decodes the
 * request again, because a renderer can bypass preload.
 *
 * SF-01 (standards follow-ups) tracks the methods that still lack an exported
 * declaration: `shapeOnly` requests and `null` replies. They are listed by
 * `undeclaredRpcContracts()` and shrink to none as declarations are exported.
 */
import {
  decodeAppIdParams,
  decodeAvailableVersionsOutcome,
  decodeBackendStatusOutcome,
  decodeBackfillLibraryCompanionFilesParams,
  decodeBackfillModelCompanionFilesParams,
  decodeBaseResponse,
  decodeCancelInstallationOutcome,
  decodeCatalogSearchOutcome,
  decodeCleanBrokenLinksResponse,
  decodeCompanionBackfillReport,
  decodeConversionCancelledOutcome,
  decodeConversionEnvironmentOutcome,
  decodeConversionListOutcome,
  decodeConversionSetupStartedOutcome,
  decodeConversionSetupStatusOutcome,
  decodeConversionStartedOutcome,
  decodeDeleteModelMigrationReportParams,
  decodeDeleteModelResponse,
  decodeDownloadIdParams,
  decodeDownloadListOutcome,
  decodeDownloadLocationReport,
  decodeDownloadMutationOutcome,
  decodeDownloadResolutionRequest,
  decodeDownloadStartedOutcome,
  decodeDownloadStatusOutcome,
  decodeEmptyParams,
  decodeFileLinkCountOutcome,
  decodeFilePathParams,
  decodeFilePathsParams,
  decodeFilesWritableOutcome,
  decodeFinishRetainedImportOutcome,
  decodeGetBackendSetupParams,
  decodeGetHfDownloadDetailsParams,
  decodeGetLinkHealthParams,
  decodeGetRelatedModelsParams,
  decodeGetTorchRuntimeProbeParams,
  decodeGithubCacheStatusOutcome,
  decodeHfDownloadDetailsOutcome,
  decodeHfModelSearchOutcome,
  decodeImportBatchParams,
  decodeInferenceSettingsOutcome,
  decodeInstallationProgressOutcome,
  decodeInstalledVersionsOutcome,
  decodeInstallVersionOutcome,
  decodeInstallVersionParams,
  decodeLibraryModelMetadataOutcome,
  decodeLibraryStatusResponse,
  decodeLinkExclusionsResponse,
  decodeLinkHealthOutcome,
  decodeMigrationDryRunOutcome,
  decodeMigrationExecutionOutcome,
  decodeMigrationReportDeletedOutcome,
  decodeMigrationReportsOutcome,
  decodeMigrationReportsPrunedOutcome,
  decodeModelCategoryOutcome,
  decodeModelDocumentsResponse,
  decodeModelIdParams,
  decodeModelLibraryUpdateNotification,
  decodeModelLibraryUpdatesSinceParams,
  decodeModelPackageFactsSummaryResult,
  decodeModelPackageFactsSummarySnapshot,
  decodeModelPackageFactsSummarySnapshotParams,
  decodeModelRunOptionsOutcome,
  decodeModelsOutcome,
  decodeNetworkStatusResponse,
  decodePartialDownloadOutcome,
  decodePreviewTorchRuntimeParams,
  decodePruneModelMigrationReportsParams,
  decodePumasModelRef,
  decodeRecoverDownloadParams,
  decodeRefetchModelMetadataOutcome,
  decodeRelatedModelsOutcome,
  decodeRemoveOrphanedLinksOutcome,
  decodeRemoveVersionOutcome,
  decodeResolvedModelPackageFacts,
  decodeResolvePumasModelRefParams,
  decodeRuntimeLaunchOutcome,
  decodeRuntimeLaunchParams,
  decodeRuntimeProfilesSnapshotResponse,
  decodeRuntimeProvidersOutcome,
  decodeRuntimeStopOutcome,
  decodeS3AuthenticatedBundleImportParams,
  decodeS3AuthenticatedDiscoveryParams,
  decodeS3AuthenticatedImportParams,
  decodeS3BundleImportObservation,
  decodeS3BundleImportParams,
  decodeS3DiscoveryOutcome,
  decodeS3DiscoveryParams,
  decodeS3ImportCancelOutcome,
  decodeS3ImportCancelParams,
  decodeS3ImportOutcome,
  decodeS3ImportParams,
  decodeS3ImportStatusParams,
  decodeS3PersistedImportsWire,
  decodeS3TransferRetryParams,
  decodeS3TransferRetryState,
  decodeSearchCatalogParams,
  decodeSelectedVersionOutcome,
  decodeServingStatusResponse,
  decodeSetDefaultVersionOutcome,
  decodeSetDefaultVersionParams,
  decodeSetHfTokenParams,
  decodeSetModelCategoryParams,
  decodeSetModelLinkExclusionParams,
  decodeSharedStorageScanOutcome,
  decodeStartBackendSetupParams,
  decodeStartConversionSetupParams,
  decodeStatusTelemetrySnapshot,
  decodeStopRuntimeProfileGenerationOutcome,
  decodeStopRuntimeProfileGenerationParams,
  decodeSwitchVersionOutcome,
  decodeSwitchVersionParams,
  decodeTorchRuntimeOptionsOutcome,
  decodeTorchRuntimePreviewOutcome,
  decodeTorchRuntimeProbeOutcome,
  decodeTrialTorchRuntimeOutcome,
  decodeTrialTorchRuntimeParams,
  decodeUpdateInferenceSettingsOutcome,
  decodeUpdateInferenceSettingsParams,
  decodeUpdateModelNotesOutcome,
  decodeUpdateModelNotesParams,
  decodeVersionInfoOutcome,
  decodeVersionStatusOutcome,
  decodeVersionTagParams,
  type DecodeOutcome,
} from './desktop-contract';
import { decodeS3SourceParams, decodeS3SourcesOutcome, type S3SourceMethod } from './s3-sources-contract';

export type RpcDecoder<T = unknown> = (value: unknown) => DecodeOutcome<T>;

export interface RpcMethodContract<Request = unknown, Response = unknown> {
  /** Decodes the request the renderer sends. */
  readonly request: RpcDecoder<Request>;
  /** Decodes the backend's reply; `null` while SF-01 leaves it undeclared. */
  readonly response: RpcDecoder<Response> | null;
}

function contract<Request, Reply extends RpcDecoder | null>(
  request: RpcDecoder<Request>,
  response: Reply
): { readonly request: RpcDecoder<Request>; readonly response: Reply } {
  return { request, response };
}

/** A decoded request whose field must also be non-blank, as Rust requires. */
function nonBlank<T extends Record<string, unknown>>(decode: RpcDecoder<T>, field: keyof T & string): RpcDecoder<T> {
  return (value) => {
    const decoded = decode(value);
    if (decoded.status !== 'valid') return decoded;
    const text = decoded.value[field];
    return typeof text === 'string' && text.trim().length > 0
      ? decoded
      : { status: 'invalid', message: `Invalid desktop contract payload at /${field}: must not be blank.` };
  };
}

function s3Source(method: S3SourceMethod): RpcDecoder<Record<string, unknown>> {
  return (value) => decodeS3SourceParams(method, value);
}

// ---------------------------------------------------------------------------
// Shape-only requests (SF-01 open): field names and JSON types only, until the
// Rust request type is exported.
// ---------------------------------------------------------------------------

type ShapeField = 'boolean' | 'number' | 'string' | 'string-array' | 'unknown-record' | 'unknown-array';
interface RequestShape {
  readonly required?: Readonly<Record<string, ShapeField>>;
  readonly optional?: Readonly<Record<string, ShapeField>>;
  readonly nullable?: Readonly<Record<string, ShapeField>>;
}

const SHAPE_ONLY = new WeakSet<RpcDecoder>();

/**
 * Drop undefined-valued fields from plain objects, recursively (JSON omits
 * them). Anything that is not plain JSON data (symbol keys, accessors, hidden
 * properties) is returned unchanged, so the decoder refuses it.
 */
export function withoutUndefinedFields(value: unknown): unknown {
  if (typeof value !== 'object' || value === null) return value;
  if (Object.getOwnPropertySymbols(value).length > 0) return value;
  const descriptors = Object.entries(Object.getOwnPropertyDescriptors(value));
  if (descriptors.some(([key, descriptor]) =>
    !('value' in descriptor) || (!descriptor.enumerable && !(Array.isArray(value) && key === 'length')))) {
    return value;
  }
  if (Array.isArray(value)) return value.map(withoutUndefinedFields);
  if (!isPlainRecord(value)) return value;
  const result: Record<string, unknown> = {};
  for (const [key, descriptor] of descriptors) {
    const field: unknown = descriptor.value;
    if (field !== undefined) result[key] = withoutUndefinedFields(field);
  }
  return result;
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function fieldMatches(value: unknown, type: ShapeField): boolean {
  switch (type) {
    case 'boolean':
      return typeof value === 'boolean';
    case 'number':
      return typeof value === 'number' && Number.isFinite(value);
    case 'string':
      return typeof value === 'string' && value.length > 0;
    case 'string-array':
      return Array.isArray(value) && value.every((item) => typeof item === 'string');
    case 'unknown-record':
      return isPlainRecord(value);
    case 'unknown-array':
      return Array.isArray(value);
  }
}

function shapeOnly(shape: RequestShape | 'any-record'): RpcDecoder<Record<string, unknown>> {
  const decode: RpcDecoder<Record<string, unknown>> = (value) => {
    const invalid = (where: string, rule: string): DecodeOutcome<never> => ({
      status: 'invalid',
      message: `Invalid desktop contract payload at /${where}: ${rule}.`,
    });
    if (!isPlainRecord(value)) return invalid('', 'must be an object');
    if (shape === 'any-record') return { status: 'valid', value };
    const required = shape.required ?? {};
    const optional = shape.optional ?? {};
    const nullable = shape.nullable ?? {};
    for (const [field, type] of Object.entries(required)) {
      if (!Object.hasOwn(value, field)) return invalid(field, 'is required');
      if (!fieldMatches(value[field], type)) return invalid(field, `must be ${type}`);
    }
    for (const [field, fieldValue] of Object.entries(value)) {
      if (required[field]) continue;
      const optionalType = optional[field];
      const nullableType = nullable[field];
      if (optionalType) {
        if (!fieldMatches(fieldValue, optionalType)) return invalid(field, `must be ${optionalType}`);
      } else if (nullableType) {
        if (fieldValue !== null && !fieldMatches(fieldValue, nullableType)) {
          return invalid(field, `must be ${nullableType} or null`);
        }
      } else {
        return invalid(field.slice(0, 64), 'is not an expected field');
      }
    }
    return { status: 'valid', value };
  };
  SHAPE_ONLY.add(decode);
  return decode;
}

const OPTIONAL_APP_ID = shapeOnly({ optional: { app_id: 'string' } });
const REQUIRED_TAG_OPTIONAL_APP_ID = shapeOnly({ required: { tag: 'string' }, optional: { app_id: 'string' } });
const ANY_RECORD = shapeOnly('any-record');
const downloadId = nonBlank(decodeDownloadIdParams, 'download_id');

export const RPC_METHOD_CONTRACTS = {
  // Status and system
  get_status_telemetry_snapshot: contract(decodeEmptyParams, decodeStatusTelemetrySnapshot),
  get_disk_space: contract(decodeEmptyParams, null),
  get_launcher_version: contract(decodeEmptyParams, null),
  check_launcher_updates: contract(ANY_RECORD, null),
  get_network_status: contract(decodeEmptyParams, decodeNetworkStatusResponse),
  get_library_status: contract(decodeEmptyParams, decodeLibraryStatusResponse),
  get_plugins: contract(decodeEmptyParams, null),
  open_path: contract(shapeOnly({ required: { path: 'string' } }), null),
  open_active_install: contract(OPTIONAL_APP_ID, null),

  // Runtime profiles, serving and model operations
  get_runtime_providers: contract(decodeEmptyParams, decodeRuntimeProvidersOutcome),
  get_model_run_options: contract(decodeModelIdParams, decodeModelRunOptionsOutcome),
  get_runtime_profiles_snapshot: contract(decodeEmptyParams, decodeRuntimeProfilesSnapshotResponse),
  upsert_runtime_profile: contract(shapeOnly({ required: { profile: 'unknown-record' } }), null),
  delete_runtime_profile: contract(shapeOnly({ required: { profile_id: 'string' } }), null),
  set_model_runtime_route: contract(shapeOnly({ required: { route: 'unknown-record' } }), null),
  clear_model_runtime_route: contract(shapeOnly({ required: { provider: 'string', model_id: 'string' } }), null),
  launch_runtime_profile: contract(
    shapeOnly({ required: { profile_id: 'string' }, optional: { tag: 'string', model_id: 'string' } }),
    null
  ),
  stop_runtime_profile: contract(shapeOnly({ required: { profile_id: 'string' } }), null),
  stop_runtime_profile_if_generation: contract(
    decodeStopRuntimeProfileGenerationParams,
    decodeStopRuntimeProfileGenerationOutcome
  ),
  get_serving_status: contract(decodeEmptyParams, decodeServingStatusResponse),
  validate_model_serving_config: contract(shapeOnly({ required: { request: 'unknown-record' } }), null),
  serve_model: contract(shapeOnly({ required: { request: 'unknown-record' } }), null),
  unserve_model: contract(shapeOnly({ required: { request: 'unknown-record' } }), null),
  run_model_operation: contract(shapeOnly({ required: { request: 'unknown-record' } }), null),
  get_model_capabilities: contract(shapeOnly({ required: { model: 'string' }, optional: { profile: 'string' } }), null),
  list_generated_artifacts: contract(decodeEmptyParams, null),
  delete_generated_artifact: contract(shapeOnly({ required: { id: 'string' } }), null),
  launch_ollama: contract(decodeRuntimeLaunchParams, decodeRuntimeLaunchOutcome),
  stop_ollama: contract(decodeRuntimeLaunchParams, decodeRuntimeStopOutcome),
  launch_torch: contract(decodeRuntimeLaunchParams, decodeRuntimeLaunchOutcome),
  stop_torch: contract(decodeRuntimeLaunchParams, decodeRuntimeStopOutcome),
  ollama_list_models: contract(ANY_RECORD, null),
  ollama_create_model: contract(ANY_RECORD, null),
  ollama_delete_model: contract(ANY_RECORD, null),
  ollama_load_model: contract(ANY_RECORD, null),
  ollama_unload_model: contract(ANY_RECORD, null),
  ollama_list_running: contract(ANY_RECORD, null),

  // Runtime versions
  get_available_versions: contract(
    shapeOnly({ optional: { force_refresh: 'boolean', app_id: 'string' } }),
    decodeAvailableVersionsOutcome
  ),
  get_installed_versions: contract(OPTIONAL_APP_ID, decodeInstalledVersionsOutcome),
  get_active_version: contract(OPTIONAL_APP_ID, decodeSelectedVersionOutcome),
  get_default_version: contract(OPTIONAL_APP_ID, decodeSelectedVersionOutcome),
  set_default_version: contract(decodeSetDefaultVersionParams, decodeSetDefaultVersionOutcome),
  switch_version: contract(decodeSwitchVersionParams, decodeSwitchVersionOutcome),
  install_version: contract(decodeInstallVersionParams, decodeInstallVersionOutcome),
  remove_version: contract(REQUIRED_TAG_OPTIONAL_APP_ID, decodeRemoveVersionOutcome),
  cancel_installation: contract(OPTIONAL_APP_ID, decodeCancelInstallationOutcome),
  get_installation_progress: contract(OPTIONAL_APP_ID, decodeInstallationProgressOutcome),
  get_version_status: contract(OPTIONAL_APP_ID, decodeVersionStatusOutcome),
  get_version_info: contract(REQUIRED_TAG_OPTIONAL_APP_ID, decodeVersionInfoOutcome),
  get_github_cache_status: contract(OPTIONAL_APP_ID, decodeGithubCacheStatusOutcome),
  calculate_release_size: contract(ANY_RECORD, null),
  get_torch_runtime_options: contract(decodeEmptyParams, decodeTorchRuntimeOptionsOutcome),
  preview_torch_runtime: contract(decodePreviewTorchRuntimeParams, decodeTorchRuntimePreviewOutcome),
  get_torch_runtime_probe: contract(decodeGetTorchRuntimeProbeParams, decodeTorchRuntimeProbeOutcome),
  trial_torch_runtime: contract(decodeTrialTorchRuntimeParams, decodeTrialTorchRuntimeOutcome),

  // Model library
  get_models: contract(decodeEmptyParams, decodeModelsOutcome),
  get_related_models: contract(decodeGetRelatedModelsParams, decodeRelatedModelsOutcome),
  search_models_fts: contract(decodeSearchCatalogParams, decodeCatalogSearchOutcome),
  get_library_model_metadata: contract(decodeModelIdParams, decodeLibraryModelMetadataOutcome),
  get_inference_settings: contract(decodeModelIdParams, decodeInferenceSettingsOutcome),
  update_inference_settings: contract(decodeUpdateInferenceSettingsParams, decodeUpdateInferenceSettingsOutcome),
  update_model_notes: contract(decodeUpdateModelNotesParams, decodeUpdateModelNotesOutcome),
  set_model_category: contract(decodeSetModelCategoryParams, decodeModelCategoryOutcome),
  resolve_model_package_facts: contract(decodeModelIdParams, decodeResolvedModelPackageFacts),
  resolve_model_package_facts_summary: contract(decodeModelIdParams, decodeModelPackageFactsSummaryResult),
  model_package_facts_summary_snapshot: contract(
    decodeModelPackageFactsSummarySnapshotParams,
    decodeModelPackageFactsSummarySnapshot
  ),
  list_model_library_updates_since: contract(
    decodeModelLibraryUpdatesSinceParams,
    decodeModelLibraryUpdateNotification
  ),
  resolve_pumas_model_ref: contract(decodeResolvePumasModelRefParams, decodePumasModelRef),
  refetch_model_metadata_from_hf: contract(decodeModelIdParams, decodeRefetchModelMetadataOutcome),
  get_model_documents: contract(decodeModelIdParams, decodeModelDocumentsResponse),
  backfill_model_companion_files: contract(decodeBackfillModelCompanionFilesParams, decodeCompanionBackfillReport),
  backfill_library_companion_files: contract(decodeBackfillLibraryCompanionFilesParams, decodeCompanionBackfillReport),
  scan_shared_storage: contract(decodeEmptyParams, decodeSharedStorageScanOutcome),
  generate_model_migration_dry_run_report: contract(decodeEmptyParams, decodeMigrationDryRunOutcome),
  execute_model_migration: contract(decodeEmptyParams, decodeMigrationExecutionOutcome),
  list_model_migration_reports: contract(decodeEmptyParams, decodeMigrationReportsOutcome),
  delete_model_migration_report: contract(
    decodeDeleteModelMigrationReportParams,
    decodeMigrationReportDeletedOutcome
  ),
  prune_model_migration_reports: contract(
    decodePruneModelMigrationReportsParams,
    decodeMigrationReportsPrunedOutcome
  ),
  delete_model_with_cascade: contract(nonBlank(decodeModelIdParams, 'model_id'), decodeDeleteModelResponse),
  finish_retained_import: contract(nonBlank(decodeModelIdParams, 'model_id'), decodeFinishRetainedImportOutcome),

  // Links
  get_link_health: contract(decodeGetLinkHealthParams, decodeLinkHealthOutcome),
  clean_broken_links: contract(decodeEmptyParams, decodeCleanBrokenLinksResponse),
  remove_orphaned_links: contract(decodeVersionTagParams, decodeRemoveOrphanedLinksOutcome),
  get_file_link_count: contract(decodeFilePathParams, decodeFileLinkCountOutcome),
  check_files_writable: contract(decodeFilePathsParams, decodeFilesWritableOutcome),
  set_model_link_exclusion: contract(decodeSetModelLinkExclusionParams, decodeBaseResponse),
  get_link_exclusions: contract(decodeAppIdParams, decodeLinkExclusionsResponse),

  // Import
  import_batch: contract(decodeImportBatchParams, null),
  import_external_diffusers_directory: contract(ANY_RECORD, null),
  classify_model_import_paths: contract(ANY_RECORD, null),
  plan_model_import: contract(ANY_RECORD, null),
  start_source_import: contract(ANY_RECORD, null),
  reidentify_imported_models: contract(ANY_RECORD, null),
  get_source_lookup_status: contract(ANY_RECORD, null),
  lookup_hf_metadata_for_file: contract(ANY_RECORD, null),
  lookup_hf_metadata_for_bundle_directory: contract(ANY_RECORD, null),
  detect_sharded_sets: contract(ANY_RECORD, null),
  validate_file_type: contract(ANY_RECORD, null),
  get_embedded_metadata: contract(ANY_RECORD, null),

  // Hugging Face
  search_hf_models: contract(ANY_RECORD, decodeHfModelSearchOutcome),
  get_hf_download_details: contract(decodeGetHfDownloadDetailsParams, decodeHfDownloadDetailsOutcome),
  set_hf_token: contract(nonBlank(decodeSetHfTokenParams, 'token'), null),
  clear_hf_token: contract(decodeEmptyParams, null),
  get_hf_auth_status: contract(decodeEmptyParams, null),

  // Downloads
  start_model_download_from_hf: contract(ANY_RECORD, decodeDownloadStartedOutcome),
  get_model_download_status: contract(downloadId, decodeDownloadStatusOutcome),
  cancel_model_download: contract(downloadId, decodeDownloadMutationOutcome),
  pause_model_download: contract(downloadId, decodeDownloadMutationOutcome),
  resume_model_download: contract(downloadId, decodeDownloadMutationOutcome),
  inspect_retained_download: contract(downloadId, decodeDownloadLocationReport),
  resolve_retained_download: contract(decodeDownloadResolutionRequest, decodeDownloadLocationReport),
  list_model_downloads: contract(decodeEmptyParams, decodeDownloadListOutcome),
  resume_partial_download: contract(decodeRecoverDownloadParams, decodePartialDownloadOutcome),

  // S3 acquisition
  inspect_persisted_s3_imports: contract(decodeEmptyParams, decodeS3PersistedImportsWire),
  get_s3_transfer_retry: contract(decodeS3ImportStatusParams, decodeS3TransferRetryState),
  retry_s3_model_transfer: contract(decodeS3TransferRetryParams, decodeS3ImportOutcome),
  start_s3_prefix_discovery: contract(decodeS3DiscoveryParams, decodeS3DiscoveryOutcome),
  start_authenticated_s3_prefix_discovery: contract(decodeS3AuthenticatedDiscoveryParams, decodeS3DiscoveryOutcome),
  get_s3_prefix_discovery: contract(decodeS3ImportStatusParams, decodeS3DiscoveryOutcome),
  cancel_s3_prefix_discovery: contract(decodeS3ImportCancelParams, decodeS3DiscoveryOutcome),
  start_s3_model_import: contract(decodeS3ImportParams, decodeS3ImportOutcome),
  start_authenticated_s3_model_import: contract(decodeS3AuthenticatedImportParams, decodeS3ImportOutcome),
  start_s3_model_bundle_import: contract(decodeS3BundleImportParams, decodeS3ImportOutcome),
  start_authenticated_s3_model_bundle_import: contract(decodeS3AuthenticatedBundleImportParams, decodeS3ImportOutcome),
  get_s3_model_bundle_import: contract(decodeS3ImportStatusParams, decodeS3BundleImportObservation),
  get_s3_model_import: contract(decodeS3ImportStatusParams, decodeS3ImportOutcome),
  cancel_s3_model_import: contract(decodeS3ImportCancelParams, decodeS3ImportCancelOutcome),
  list_s3_sources: contract(s3Source('list_s3_sources'), decodeS3SourcesOutcome),
  create_s3_source: contract(s3Source('create_s3_source'), decodeS3SourcesOutcome),
  update_s3_source: contract(s3Source('update_s3_source'), decodeS3SourcesOutcome),
  delete_s3_source: contract(s3Source('delete_s3_source'), decodeS3SourcesOutcome),
  start_s3_source_import: contract(s3Source('start_s3_source_import'), decodeS3ImportOutcome),

  // Conversion and backend setup
  start_model_conversion: contract(ANY_RECORD, decodeConversionStartedOutcome),
  cancel_model_conversion: contract(ANY_RECORD, decodeConversionCancelledOutcome),
  list_model_conversions: contract(decodeEmptyParams, decodeConversionListOutcome),
  check_conversion_environment: contract(decodeEmptyParams, decodeConversionEnvironmentOutcome),
  start_conversion_setup: contract(decodeStartConversionSetupParams, decodeConversionSetupStartedOutcome),
  get_conversion_setup: contract(decodeEmptyParams, decodeConversionSetupStatusOutcome),
  start_backend_setup: contract(decodeStartBackendSetupParams, decodeConversionSetupStartedOutcome),
  get_backend_setup: contract(decodeGetBackendSetupParams, decodeConversionSetupStatusOutcome),
  get_backend_status: contract(decodeEmptyParams, decodeBackendStatusOutcome),
} as const satisfies Record<string, RpcMethodContract>;

export type RpcMethodName = keyof typeof RPC_METHOD_CONTRACTS;
type ContractOf<M extends RpcMethodName> = (typeof RPC_METHOD_CONTRACTS)[M];
export type RpcRequest<M extends RpcMethodName> = ContractOf<M>['request'] extends RpcDecoder<infer R> ? R : never;
/** The decoded reply type, or `unknown` while the reply is undeclared. */
export type RpcResponse<M extends RpcMethodName> =
  ContractOf<M>['response'] extends RpcDecoder<infer T> ? T : unknown;

export const RPC_METHOD_NAMES = Object.keys(RPC_METHOD_CONTRACTS) as readonly RpcMethodName[];

/** Retained for existing consumers: the allowlisted method names. */
export const RPC_METHOD_REGISTRY = { version: 2, methods: RPC_METHOD_NAMES } as const;

export function isRpcMethodName(value: unknown): value is RpcMethodName {
  return typeof value === 'string' && Object.hasOwn(RPC_METHOD_CONTRACTS, value);
}

export function rpcMethodContract<M extends RpcMethodName>(method: M): ContractOf<M> {
  return RPC_METHOD_CONTRACTS[method];
}

/** Methods whose request or reply still lacks an exported declaration (SF-01). */
export function undeclaredRpcContracts(): { request: RpcMethodName[]; response: RpcMethodName[] } {
  const entries = Object.entries(RPC_METHOD_CONTRACTS) as [RpcMethodName, RpcMethodContract][];
  return {
    request: entries.filter(([, value]) => SHAPE_ONLY.has(value.request)).map(([name]) => name),
    response: entries.filter(([, value]) => value.response === null).map(([name]) => name),
  };
}
