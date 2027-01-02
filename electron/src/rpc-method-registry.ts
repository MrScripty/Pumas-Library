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
 * There is no undecoded path: every request and every reply has a decoder
 * (SF-01). A new bridge method needs both before it can be registered.
 */
import {
  decodeAppIdParams,
  decodeAvailableVersionsOutcome,
  decodeBackendStatusOutcome,
  decodeBackfillLibraryCompanionFilesParams,
  decodeBackfillModelCompanionFilesParams,
  decodeBaseResponse,
  decodeBundleDirectoryParams,
  decodeCalculateReleaseSizeParams,
  decodeCancelInstallationOutcome,
  decodeCatalogSearchOutcome,
  decodeCheckLauncherUpdatesParams,
  decodeClassifyModelImportPathsParams,
  decodeCleanBrokenLinksResponse,
  decodeClearModelRuntimeRouteParams,
  decodeCompanionBackfillReport,
  decodeClearUsageOutcome,
  decodeBudgetInput,
  decodeBudgetsOutcome,
  decodeRemoveBudgetParams,
  decodeSetUsageSettingsParams,
  decodeUsageReportOutcome,
  decodeUsageReportQuery,
  decodeUsageSettingsOutcome,
  decodeAccessGrantOutcome,
  decodeAccessPolicyOutcome,
  decodeAccessSettingsOutcome,
  decodeCheckAccessOutcome,
  decodeCheckAccessParams,
  decodeCreateEndpointKeyParams,
  decodeEndpointKeyOutcome,
  decodeEndpointKeyParams,
  decodeRemoveAccessGrantParams,
  decodeSetAccessGrantParams,
  decodeSetAccessSettingsParams,
  decodeNetworkEndpointOutcome,
  decodeSetNetworkEndpointParams,
  decodeUseNetworkCertificateParams,
  decodeCancelWaitingRequestParams,
  decodeForgetModelRunParams,
  decodeEndModelLeaseParams,
  decodeSetModelPinnedParams,
  decodeRequestSchedulerOutcome,
  decodeSetKeyMayBeInteractiveParams,
  decodeSetKeyMayLoadParams,
  decodeSetRequestSchedulerParams,
  decodeConnectorsOutcome,
  decodeAcceptConnectorNoticeParams,
  decodeConnectorCommandOutcome,
  decodeConnectorIdParams,
  decodeConnectorCloudModelsOutcome,
  decodeConnectorEnrollmentCodeOutcome,
  decodeReadConnectorEnrollmentCodeParams,
  decodeConnectorVersionsOutcome,
  decodeConnectorVersionsParams,
  decodeInstallConnectorParams,
  decodeConnectorStatusOutcome,
  decodeConnectorStatusParams,
  decodeRemoteCatalogOutcome,
  decodeRemoteProviderIdParams,
  decodeRemoteProviderOutcome,
  decodeRemoteProvidersOutcome,
  decodeSetRemoteProviderParams,
  decodeSetConnectorPolicyParams,
  decodeSetConnectorSharingParams,
  decodeStartConnectorEnrollmentParams,
  decodeConversionCancelledOutcome,
  decodeConversionEnvironmentOutcome,
  decodeConversionIdParams,
  decodeConversionListOutcome,
  decodeConversionSetupStartedOutcome,
  decodeConversionSetupStatusOutcome,
  decodeConversionStartedOutcome,
  decodeDeleteGeneratedArtifactParams,
  decodeDeleteGeneratedArtifactReply,
  decodeDeleteModelMigrationReportParams,
  decodeDeleteModelResponse,
  decodeDeleteRuntimeProfileParams,
  decodeDetectShardedSetsParams,
  decodeDiskSpaceResponse,
  decodeDownloadIdParams,
  decodeDownloadListOutcome,
  decodeDownloadLocationReport,
  decodeDownloadModelFromHfParams,
  decodeDownloadMutationOutcome,
  decodeDownloadResolutionRequest,
  decodeDownloadStartedOutcome,
  decodeEmbeddedMetadataOutcome,
  decodeEmptyParams,
  decodeFileTypeValidationResponse,
  decodeFinishRetainedImportOutcome,
  decodeLibraryVolumesOutcome,
  decodeRegisterLibraryVolumeParams,
  decodeRegisterLibraryVolumeOutcome,
  decodeLibraryVolumeIdParams,
  decodeUnregisterLibraryVolumeOutcome,
  decodeCheckLibraryVolumeParams,
  decodeCheckLibraryVolumeOutcome,
  decodeMoveModelToVolumeParams,
  decodeCancelModelMoveParams,
  decodeModelMoveRequestOutcome,
  decodeForgetLibraryVolumeParams,
  decodeForgetLibraryVolumeOutcome,
  decodeChooseLibraryVolumeRecordsParams,
  decodeChooseLibraryVolumeRecordsOutcome,
  decodeOpenFoundLibraryVolumeParams,
  decodeOpenFoundLibraryVolumeOutcome,
  decodeDismissFoundLibraryVolumeParams,
  decodeDismissFoundLibraryVolumeOutcome,
  decodeGeneratedArtifactsReply,
  decodeGetAvailableVersionsParams,
  decodeGetBackendSetupParams,
  decodeGetHfDownloadDetailsParams,
  decodeGetLinkHealthParams,
  decodeGetModelCapabilitiesParams,
  decodeGetRelatedModelsParams,
  decodeGetTorchRuntimeProbeParams,
  decodeGithubCacheStatusOutcome,
  decodeGitHubTokenOutcome,
  decodeHfAuthOutcome,
  decodeCardMediaSettingsOutcome,
  decodeHfCacheSettingsOutcome,
  decodeHfDownloadDetailsOutcome,
  decodeHfMetadataLookupOutcome,
  decodeHfModelSearchOutcome,
  decodeImportBatchOutcome,
  decodeImportBatchParams,
  decodeImportPathClassificationsOutcome,
  decodeInferenceSettingsOutcome,
  decodeInstallationProgressOutcome,
  decodeInstalledVersionsOutcome,
  decodeInstallVersionOutcome,
  decodeInstallVersionParams,
  decodeLauncherVersionOutcome,
  decodeLaunchResponse,
  decodeLaunchRuntimeProfileParams,
  decodeLibraryModelMetadataOutcome,
  decodeLinkExclusionsResponse,
  decodeLinkHealthOutcome,
  decodeAcceptLocalOllamaProposalParams,
  decodeLocalOllamaRemovalOutcome,
  decodeLocalOllamaVersionsRemovedOutcome,
  decodeRemoveLocalOllamaVersionsParams,
  decodeMigrationDryRunOutcome,
  decodeMigrationExecutionOutcome,
  decodeMigrationReportDeletedOutcome,
  decodeMigrationReportsOutcome,
  decodeMigrationReportsPrunedOutcome,
  decodeModelCapabilitiesReply,
  decodeModelCategoryOutcome,
  decodeModelDocumentsResponse,
  decodeModelPreparedFilesResponse,
  decodeRemoveModelPreparedFilesParams,
  decodeRemovePreparedFilesResponse,
  decodeModelFileParams,
  decodeModelIdParams,
  decodeModelImportPlansOutcome,
  decodeModelOperationReply,
  decodeModelPartsOutcome,
  decodeModelPartsParams,
  decodeModelComponentsOutcome,
  decodeClearedModelComponentsOutcome,
  decodeSetModelComponentsParams,
  decodeModelRunOptionsOutcome,
  decodeModelRunOptionsParams,
  decodeModelServeValidationResponse,
  decodeModelsOutcome,
  decodeOpenPathParams,
  decodeOperationStatusOutcome,
  decodePartialDownloadOutcome,
  decodePlanModelImportParams,
  decodePluginsOutcome,
  decodePreviewTorchRuntimeParams,
  decodePruneModelMigrationReportsParams,
  decodeRecoverDownloadParams,
  decodeRefetchModelMetadataOutcome,
  decodeReidentificationOutcome,
  decodeReidentifyImportedModelsParams,
  decodeRelatedModelsOutcome,
  decodeReleaseSize,
  decodeRemoveOrphanedLinksOutcome,
  decodeRemoveVersionOutcome,
  decodeRepairVersionOutcome,
  decodeResolvedModelPackageFacts,
  decodeRunModelOperationParams,
  decodeRuntimeAppParams,
  decodeRuntimeLaunchOutcome,
  decodeRuntimeLaunchParams,
  decodeRuntimeProfileMutationResponse,
  decodeRuntimeProfilesSnapshotResponse,
  decodeRuntimeProfileStopOutcome,
  decodeRuntimeInstallsOutcome,
  decodeDismissRuntimeInstallFailureOutcome,
  decodeDismissRuntimeInstallFailureParams,
  decodeRuntimeProvidersOutcome,
  decodeRuntimeStopOutcome,
  decodeRuntimeVersionParams,
  decodeVersionRepairOutcome,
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
  decodeS3DiscardParams,
  decodeS3LeftoversOutcome,
  decodeS3DiscardOutcomeWire,
  decodeS3TransferRetryParams,
  decodeS3TransferRetryState,
  decodeSearchCatalogParams,
  decodeSearchHfModelsParams,
  decodeSetCardMediaSettingsParams,
  decodeSetHfCacheSettingsParams,
  decodeSelectedVersionOutcome,
  decodeServeModelParams,
  decodeServeModelResponse,
  decodeServingStatusResponse,
  decodeSetDefaultVersionOutcome,
  decodeSetDefaultVersionParams,
  decodeSetGitHubTokenParams,
  decodeSetHfTokenParams,
  decodeSetModelCategoryParams,
  decodeSetModelLinkExclusionParams,
  decodeSetModelRuntimeRouteParams,
  decodeShardedSetsOutcome,
  decodeSharedStorageScanOutcome,
  decodeSourceImportStartedOutcome,
  decodeSourceLookupStatusOutcome,
  decodeStartBackendSetupParams,
  decodeStartConversionSetupParams,
  decodeStartModelConversionParams,
  decodeStartSourceImportParams,
  decodeStatusTelemetrySnapshot,
  decodeStopRuntimeProfileGenerationOutcome,
  decodeStopRuntimeProfileGenerationParams,
  decodeStopRuntimeProfileParams,
  decodeSuccessOutcome,
  decodeSwitchVersionOutcome,
  decodeSwitchVersionParams,
  decodeTorchRuntimeOptionsOutcome,
  decodeTorchRuntimePreviewOutcome,
  decodeTorchRuntimeProbeOutcome,
  decodeTrialTorchRuntimeOutcome,
  decodeTrialTorchRuntimeParams,
  decodeUnserveModelParams,
  decodeUnserveModelResponse,
  decodeUpdateCheckResult,
  decodeUpdateInferenceSettingsOutcome,
  decodeUpdateInferenceSettingsParams,
  decodeUpdateModelNotesOutcome,
  decodeUpdateModelNotesParams,
  decodeUpsertRuntimeProfileParams,
  decodeValidateModelServingConfigParams,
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
  /** Decodes the backend's reply before the renderer sees it. */
  readonly response: RpcDecoder<Response>;
}

function contract<Request, Response>(
  request: RpcDecoder<Request>,
  response: RpcDecoder<Response>
): RpcMethodContract<Request, Response> {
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

const downloadId = nonBlank(decodeDownloadIdParams, 'download_id');

export const RPC_METHOD_CONTRACTS = {
  // Status and system
  get_status_telemetry_snapshot: contract(decodeEmptyParams, decodeStatusTelemetrySnapshot),
  get_disk_space: contract(decodeEmptyParams, decodeDiskSpaceResponse),
  get_launcher_version: contract(decodeEmptyParams, decodeLauncherVersionOutcome),
  check_launcher_updates: contract(decodeCheckLauncherUpdatesParams, decodeUpdateCheckResult),
  get_plugins: contract(decodeEmptyParams, decodePluginsOutcome),
  get_connectors: contract(decodeEmptyParams, decodeConnectorsOutcome),
  get_connector_status: contract(decodeConnectorStatusParams, decodeConnectorStatusOutcome),
  install_connector: contract(decodeInstallConnectorParams, decodeConnectorCommandOutcome),
  restore_connector_install: contract(decodeConnectorIdParams, decodeConnectorCommandOutcome),
  list_connector_versions: contract(decodeConnectorVersionsParams, decodeConnectorVersionsOutcome),
  list_connector_cloud_models: contract(decodeConnectorIdParams, decodeConnectorCloudModelsOutcome),
  read_connector_enrollment_code: contract(decodeReadConnectorEnrollmentCodeParams, decodeConnectorEnrollmentCodeOutcome),
  start_connector_enrollment: contract(decodeStartConnectorEnrollmentParams, decodeConnectorCommandOutcome),
  cancel_connector_enrollment: contract(decodeConnectorIdParams, decodeConnectorCommandOutcome),
  accept_connector_notice: contract(decodeAcceptConnectorNoticeParams, decodeConnectorCommandOutcome),
  set_connector_sharing: contract(decodeSetConnectorSharingParams, decodeConnectorCommandOutcome),
  set_connector_policy: contract(decodeSetConnectorPolicyParams, decodeConnectorCommandOutcome),
  remove_connector_enrollment: contract(decodeConnectorIdParams, decodeConnectorCommandOutcome),
  get_remote_providers: contract(decodeEmptyParams, decodeRemoteProvidersOutcome),
  set_remote_provider: contract(decodeSetRemoteProviderParams, decodeRemoteProviderOutcome),
  get_remote_catalog: contract(decodeRemoteProviderIdParams, decodeRemoteCatalogOutcome),
  refresh_remote_catalog: contract(decodeRemoteProviderIdParams, decodeRemoteProviderOutcome),
  get_usage_report: contract(decodeUsageReportQuery, decodeUsageReportOutcome),
  set_usage_settings: contract(decodeSetUsageSettingsParams, decodeUsageSettingsOutcome),
  clear_usage_records: contract(decodeEmptyParams, decodeClearUsageOutcome),
  get_budgets: contract(decodeEmptyParams, decodeBudgetsOutcome),
  set_budget: contract(decodeBudgetInput, decodeBudgetsOutcome),
  remove_budget: contract(decodeRemoveBudgetParams, decodeBudgetsOutcome),
  get_access_policy: contract(decodeEmptyParams, decodeAccessPolicyOutcome),
  set_access_grant: contract(decodeSetAccessGrantParams, decodeAccessGrantOutcome),
  remove_access_grant: contract(decodeRemoveAccessGrantParams, decodeAccessGrantOutcome),
  check_access: contract(decodeCheckAccessParams, decodeCheckAccessOutcome),
  set_access_settings: contract(decodeSetAccessSettingsParams, decodeAccessSettingsOutcome),
  create_endpoint_key: contract(decodeCreateEndpointKeyParams, decodeEndpointKeyOutcome),
  rotate_endpoint_key: contract(decodeEndpointKeyParams, decodeEndpointKeyOutcome),
  revoke_endpoint_key: contract(decodeEndpointKeyParams, decodeEndpointKeyOutcome),
  get_network_endpoint: contract(decodeEmptyParams, decodeNetworkEndpointOutcome),
  set_network_endpoint: contract(decodeSetNetworkEndpointParams, decodeNetworkEndpointOutcome),
  create_network_certificate: contract(decodeEmptyParams, decodeNetworkEndpointOutcome),
  use_network_certificate: contract(decodeUseNetworkCertificateParams, decodeNetworkEndpointOutcome),
  get_request_scheduler: contract(decodeEmptyParams, decodeRequestSchedulerOutcome),
  set_request_scheduler: contract(decodeSetRequestSchedulerParams, decodeRequestSchedulerOutcome),
  set_key_may_be_interactive: contract(decodeSetKeyMayBeInteractiveParams, decodeRequestSchedulerOutcome),
  set_key_may_load: contract(decodeSetKeyMayLoadParams, decodeRequestSchedulerOutcome),
  cancel_waiting_request: contract(decodeCancelWaitingRequestParams, decodeRequestSchedulerOutcome),
  set_model_pinned: contract(decodeSetModelPinnedParams, decodeRequestSchedulerOutcome),
  end_model_lease: contract(decodeEndModelLeaseParams, decodeRequestSchedulerOutcome),
  forget_model_run: contract(decodeForgetModelRunParams, decodeRequestSchedulerOutcome),
  open_path: contract(nonBlank(decodeOpenPathParams, 'path'), decodeOperationStatusOutcome),
  open_active_install: contract(decodeRuntimeAppParams, decodeOperationStatusOutcome),

  // Runtime profiles, serving and model operations
  get_runtime_providers: contract(decodeEmptyParams, decodeRuntimeProvidersOutcome),
  get_model_parts: contract(decodeModelPartsParams, decodeModelPartsOutcome),
  set_model_components: contract(decodeSetModelComponentsParams, decodeModelComponentsOutcome),
  clear_model_components: contract(decodeModelIdParams, decodeClearedModelComponentsOutcome),
  get_model_run_options: contract(decodeModelRunOptionsParams, decodeModelRunOptionsOutcome),
  get_runtime_profiles_snapshot: contract(decodeEmptyParams, decodeRuntimeProfilesSnapshotResponse),
  upsert_runtime_profile: contract(decodeUpsertRuntimeProfileParams, decodeRuntimeProfileMutationResponse),
  delete_runtime_profile: contract(decodeDeleteRuntimeProfileParams, decodeRuntimeProfileMutationResponse),
  set_model_runtime_route: contract(decodeSetModelRuntimeRouteParams, decodeRuntimeProfileMutationResponse),
  clear_model_runtime_route: contract(decodeClearModelRuntimeRouteParams, decodeRuntimeProfileMutationResponse),
  launch_runtime_profile: contract(decodeLaunchRuntimeProfileParams, decodeLaunchResponse),
  stop_runtime_profile: contract(decodeStopRuntimeProfileParams, decodeRuntimeProfileStopOutcome),
  stop_runtime_profile_if_generation: contract(
    decodeStopRuntimeProfileGenerationParams,
    decodeStopRuntimeProfileGenerationOutcome
  ),
  get_serving_status: contract(decodeEmptyParams, decodeServingStatusResponse),
  validate_model_serving_config: contract(decodeValidateModelServingConfigParams, decodeModelServeValidationResponse),
  serve_model: contract(decodeServeModelParams, decodeServeModelResponse),
  unserve_model: contract(decodeUnserveModelParams, decodeUnserveModelResponse),
  run_model_operation: contract(decodeRunModelOperationParams, decodeModelOperationReply),
  get_model_capabilities: contract(decodeGetModelCapabilitiesParams, decodeModelCapabilitiesReply),
  list_generated_artifacts: contract(decodeEmptyParams, decodeGeneratedArtifactsReply),
  delete_generated_artifact: contract(decodeDeleteGeneratedArtifactParams, decodeDeleteGeneratedArtifactReply),
  get_local_ollama_removal: contract(decodeEmptyParams, decodeLocalOllamaRemovalOutcome),
  accept_local_ollama_proposal: contract(decodeAcceptLocalOllamaProposalParams, decodeRuntimeProfileMutationResponse),
  acknowledge_local_ollama_removal: contract(decodeEmptyParams, decodeSuccessOutcome),
  remove_local_ollama_versions: contract(decodeRemoveLocalOllamaVersionsParams, decodeLocalOllamaVersionsRemovedOutcome),
  launch_torch: contract(decodeRuntimeLaunchParams, decodeRuntimeLaunchOutcome),
  stop_torch: contract(decodeRuntimeLaunchParams, decodeRuntimeStopOutcome),

  // Runtime versions
  get_available_versions: contract(decodeGetAvailableVersionsParams, decodeAvailableVersionsOutcome),
  get_installed_versions: contract(decodeRuntimeAppParams, decodeInstalledVersionsOutcome),
  get_active_version: contract(decodeRuntimeAppParams, decodeSelectedVersionOutcome),
  get_default_version: contract(decodeRuntimeAppParams, decodeSelectedVersionOutcome),
  set_default_version: contract(decodeSetDefaultVersionParams, decodeSetDefaultVersionOutcome),
  switch_version: contract(decodeSwitchVersionParams, decodeSwitchVersionOutcome),
  install_version: contract(decodeInstallVersionParams, decodeInstallVersionOutcome),
  remove_version: contract(decodeRuntimeVersionParams, decodeRemoveVersionOutcome),
  get_version_repair: contract(decodeRuntimeVersionParams, decodeVersionRepairOutcome),
  repair_version: contract(decodeRuntimeVersionParams, decodeRepairVersionOutcome),
  cancel_installation: contract(decodeRuntimeAppParams, decodeCancelInstallationOutcome),
  get_installation_progress: contract(decodeRuntimeAppParams, decodeInstallationProgressOutcome),
  list_runtime_installs: contract(decodeEmptyParams, decodeRuntimeInstallsOutcome),
  dismiss_runtime_install_failure: contract(
    decodeDismissRuntimeInstallFailureParams,
    decodeDismissRuntimeInstallFailureOutcome
  ),
  get_version_status: contract(decodeRuntimeAppParams, decodeVersionStatusOutcome),
  get_version_info: contract(decodeRuntimeVersionParams, decodeVersionInfoOutcome),
  get_github_cache_status: contract(decodeRuntimeAppParams, decodeGithubCacheStatusOutcome),
  calculate_release_size: contract(decodeCalculateReleaseSizeParams, decodeReleaseSize),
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
  refetch_model_metadata_from_hf: contract(decodeModelIdParams, decodeRefetchModelMetadataOutcome),
  get_model_documents: contract(decodeModelIdParams, decodeModelDocumentsResponse),
  get_model_prepared_files: contract(nonBlank(decodeModelIdParams, 'model_id'), decodeModelPreparedFilesResponse),
  remove_model_prepared_files: contract(
    nonBlank(nonBlank(decodeRemoveModelPreparedFilesParams, 'model_id'), 'set_id'),
    decodeRemovePreparedFilesResponse,
  ),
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

  // Library volumes (ADR 0013)
  list_library_volumes: contract(decodeEmptyParams, decodeLibraryVolumesOutcome),
  register_library_volume: contract(decodeRegisterLibraryVolumeParams, decodeRegisterLibraryVolumeOutcome),
  // Reads the whole drive, which can take long for one with many files.
  check_library_volume: contract(decodeCheckLibraryVolumeParams, decodeCheckLibraryVolumeOutcome),
  unregister_library_volume: contract(decodeLibraryVolumeIdParams, decodeUnregisterLibraryVolumeOutcome),
  move_model_to_volume: contract(decodeMoveModelToVolumeParams, decodeModelMoveRequestOutcome),
  cancel_model_move: contract(decodeCancelModelMoveParams, decodeModelMoveRequestOutcome),
  forget_library_volume: contract(decodeForgetLibraryVolumeParams, decodeForgetLibraryVolumeOutcome),
  choose_library_volume_records: contract(decodeChooseLibraryVolumeRecordsParams, decodeChooseLibraryVolumeRecordsOutcome),
  find_library_volumes: contract(decodeEmptyParams, decodeLibraryVolumesOutcome),
  open_found_library_volume: contract(decodeOpenFoundLibraryVolumeParams, decodeOpenFoundLibraryVolumeOutcome),
  dismiss_found_library_volume: contract(decodeDismissFoundLibraryVolumeParams, decodeDismissFoundLibraryVolumeOutcome),

  // Links
  get_link_health: contract(decodeGetLinkHealthParams, decodeLinkHealthOutcome),
  clean_broken_links: contract(decodeEmptyParams, decodeCleanBrokenLinksResponse),
  remove_orphaned_links: contract(decodeVersionTagParams, decodeRemoveOrphanedLinksOutcome),
  set_model_link_exclusion: contract(decodeSetModelLinkExclusionParams, decodeBaseResponse),
  get_link_exclusions: contract(decodeAppIdParams, decodeLinkExclusionsResponse),

  // Import
  import_batch: contract(decodeImportBatchParams, decodeImportBatchOutcome),
  classify_model_import_paths: contract(decodeClassifyModelImportPathsParams, decodeImportPathClassificationsOutcome),
  plan_model_import: contract(decodePlanModelImportParams, decodeModelImportPlansOutcome),
  start_source_import: contract(decodeStartSourceImportParams, decodeSourceImportStartedOutcome),
  reidentify_imported_models: contract(decodeReidentifyImportedModelsParams, decodeReidentificationOutcome),
  get_source_lookup_status: contract(decodeEmptyParams, decodeSourceLookupStatusOutcome),
  lookup_hf_metadata_for_file: contract(decodeModelFileParams, decodeHfMetadataLookupOutcome),
  lookup_hf_metadata_for_bundle_directory: contract(decodeBundleDirectoryParams, decodeHfMetadataLookupOutcome),
  detect_sharded_sets: contract(decodeDetectShardedSetsParams, decodeShardedSetsOutcome),
  validate_file_type: contract(decodeModelFileParams, decodeFileTypeValidationResponse),
  get_embedded_metadata: contract(decodeModelFileParams, decodeEmbeddedMetadataOutcome),

  // Hugging Face
  search_hf_models: contract(decodeSearchHfModelsParams, decodeHfModelSearchOutcome),
  get_card_media_settings: contract(decodeEmptyParams, decodeCardMediaSettingsOutcome),
  set_card_media_settings: contract(decodeSetCardMediaSettingsParams, decodeCardMediaSettingsOutcome),
  get_hf_cache_settings: contract(decodeEmptyParams, decodeHfCacheSettingsOutcome),
  set_hf_cache_settings: contract(decodeSetHfCacheSettingsParams, decodeHfCacheSettingsOutcome),
  get_hf_download_details: contract(decodeGetHfDownloadDetailsParams, decodeHfDownloadDetailsOutcome),
  set_hf_token: contract(nonBlank(decodeSetHfTokenParams, 'token'), decodeSuccessOutcome),
  clear_hf_token: contract(decodeEmptyParams, decodeSuccessOutcome),
  get_hf_auth_status: contract(decodeEmptyParams, decodeHfAuthOutcome),
  set_github_token: contract(nonBlank(decodeSetGitHubTokenParams, 'token'), decodeSuccessOutcome),
  clear_github_token: contract(decodeEmptyParams, decodeSuccessOutcome),
  get_github_token_status: contract(decodeEmptyParams, decodeGitHubTokenOutcome),

  // Downloads
  start_model_download_from_hf: contract(decodeDownloadModelFromHfParams, decodeDownloadStartedOutcome),
  cancel_model_download: contract(downloadId, decodeDownloadMutationOutcome),
  pause_model_download: contract(downloadId, decodeDownloadMutationOutcome),
  resume_model_download: contract(downloadId, decodeDownloadMutationOutcome),
  inspect_retained_download: contract(downloadId, decodeDownloadLocationReport),
  resolve_retained_download: contract(decodeDownloadResolutionRequest, decodeDownloadLocationReport),
  list_model_downloads: contract(decodeEmptyParams, decodeDownloadListOutcome),
  resume_partial_download: contract(decodeRecoverDownloadParams, decodePartialDownloadOutcome),

  // S3 acquisition
  inspect_persisted_s3_imports: contract(decodeEmptyParams, decodeS3PersistedImportsWire),
  list_s3_import_leftovers: contract(decodeEmptyParams, decodeS3LeftoversOutcome),
  discard_s3_import: contract(decodeS3DiscardParams, decodeS3DiscardOutcomeWire),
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
  start_model_conversion: contract(decodeStartModelConversionParams, decodeConversionStartedOutcome),
  cancel_model_conversion: contract(decodeConversionIdParams, decodeConversionCancelledOutcome),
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
export type RpcResponse<M extends RpcMethodName> =
  ContractOf<M>['response'] extends RpcDecoder<infer T> ? T : never;

export const RPC_METHOD_NAMES = Object.keys(RPC_METHOD_CONTRACTS) as readonly RpcMethodName[];

/** Retained for existing consumers: the allowlisted method names. */
export const RPC_METHOD_REGISTRY = { version: 2, methods: RPC_METHOD_NAMES } as const;

export function isRpcMethodName(value: unknown): value is RpcMethodName {
  return typeof value === 'string' && Object.hasOwn(RPC_METHOD_CONTRACTS, value);
}

export function rpcMethodContract<M extends RpcMethodName>(method: M): ContractOf<M> {
  return RPC_METHOD_CONTRACTS[method];
}
