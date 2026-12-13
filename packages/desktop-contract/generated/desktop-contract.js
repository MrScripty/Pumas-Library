// Generated from the pumas-rpc contract export and electron/contracts; SHA256 dc87cf73689c987ef8474e9f8dc23bdb4cd3e98bf433c77b921890531fa324ba. DO NOT EDIT.
import { validateAppIdParams, validateAvailableVersionsOutcome, validateBackendStatusOutcome, validateBackfillLibraryCompanionFilesParams, validateBackfillModelCompanionFilesParams, validateBaseResponse, validateBundleDirectoryParams, validateCalculateReleaseSizeParams, validateCancelInstallationOutcome, validateCancelModelMoveParams, validateCatalogSearchOutcome, validateCheckLauncherUpdatesParams, validateCheckVersionDependenciesOutcome, validateCheckVersionDependenciesParams, validateClassifyModelImportPathsParams, validateCleanBrokenLinksResponse, validateClearModelRuntimeRouteParams, validateCompanionBackfillReport, validateConversionCancelledOutcome, validateConversionEnvironmentOutcome, validateConversionIdParams, validateConversionListOutcome, validateConversionProgressResponse, validateConversionSetupStartedOutcome, validateConversionSetupStatusOutcome, validateConversionStartedOutcome, validateDeleteGeneratedArtifactParams, validateDeleteGeneratedArtifactReply, validateDeleteModelMigrationReportParams, validateDeleteModelResponse, validateDeleteRuntimeProfileParams, validateDetectShardedSetsParams, validateDiskSpaceResponse, validateDownloadIdParams, validateDownloadListOutcome, validateDownloadLocationReport, validateDownloadModelFromHfParams, validateDownloadMutationOutcome, validateDownloadResolutionRequest, validateDownloadStartedOutcome, validateDownloadStatusOutcome, validateEmbeddedMetadataOutcome, validateEmptyParams, validateExternalDiffusersImportParams, validateFileLinkCountOutcome, validateFilePathParams, validateFilePathsParams, validateFileTypeValidationResponse, validateFilesWritableOutcome, validateFindTorchAlternativesParams, validateFinishRetainedImportOutcome, validateGeneratedArtifactsReply, validateGetAvailableVersionsParams, validateGetBackendSetupParams, validateGetHfDownloadDetailsParams, validateGetLinkHealthParams, validateGetModelCapabilitiesParams, validateGetRelatedModelsParams, validateGetReleaseDependenciesOutcome, validateGetReleaseDependenciesParams, validateGetTorchReleaseOptionsParams, validateGetTorchRuntimeProbeParams, validateGithubCacheStatusOutcome, validateHfAuthOutcome, validateHfDownloadDetailsOutcome, validateHfMetadataLookupOutcome, validateHfModelSearchOutcome, validateImportBatchOutcome, validateImportBatchParams, validateImportModelParams, validateImportPathClassificationsOutcome, validateInferenceSettingsOutcome, validateInstallVersionDependenciesOutcome, validateInstallVersionDependenciesParams, validateInstallVersionOutcome, validateInstallVersionParams, validateInstallationProgressOutcome, validateInstalledVersionsOutcome, validateLaunchResponse, validateLaunchRuntimeProfileParams, validateLauncherRootSelectionResult, validateLauncherRootStartupState, validateLauncherVersionOutcome, validateLibraryModelMetadataOutcome, validateLibraryStatusResponse, validateLibraryUpgradeConfirmation, validateLibraryUpgradeResult, validateLibraryVolumeIdParams, validateLibraryVolumesOutcome, validateLinkExclusionsResponse, validateLinkHealthOutcome, validateMigrationDryRunOutcome, validateMigrationExecutionOutcome, validateMigrationReportDeletedOutcome, validateMigrationReportsOutcome, validateMigrationReportsPrunedOutcome, validateModelCapabilitiesReply, validateModelCategoryOutcome, validateModelDocumentsResponse, validateModelDownloadUpdateOutcome, validateModelFileParams, validateModelIdParams, validateModelImportPlansOutcome, validateModelImportResult, validateModelImportSelection, validateModelIndexRefreshOutcome, validateModelLibraryUpdateNotification, validateModelLibraryUpdatesSinceParams, validateModelLookupOutcome, validateModelLookupParams, validateModelMoveRequestOutcome, validateModelOperationReply, validateModelPackageFactsSummaryResult, validateModelPackageFactsSummarySnapshot, validateModelPackageFactsSummarySnapshotParams, validateModelRunOptionsOutcome, validateModelServeValidationResponse, validateModelsOutcome, validateMoveModelToVolumeParams, validateNetworkStatusResponse, validateOllamaConnectionParams, validateOllamaCreateModelOutcome, validateOllamaCreateModelParams, validateOllamaModelNameParams, validateOllamaModelsOutcome, validateOllamaRunningModelsOutcome, validateOpenPathParams, validateOperationStatusOutcome, validatePartialDownloadOutcome, validatePlanModelImportParams, validatePluginsOutcome, validatePreviewTorchRuntimeParams, validatePruneModelMigrationReportsParams, validatePublicError, validatePumasModelRef, validateRecoverDownloadParams, validateRefetchModelMetadataOutcome, validateRegisterLibraryVolumeOutcome, validateRegisterLibraryVolumeParams, validateReidentificationOutcome, validateReidentifyImportedModelsParams, validateRelatedModelsOutcome, validateReleaseSize, validateRemoveOrphanedLinksOutcome, validateRemoveVersionOutcome, validateRepairVersionFailed, validateRepairVersionOutcome, validateRepairVersionStarted, validateResolvePumasModelRefParams, validateResolvedModelPackageFacts, validateRouterProfileSyncStatus, validateRunModelOperationParams, validateRuntimeAppParams, validateRuntimeInstallsOutcome, validateRuntimeLaunchOutcome, validateRuntimeLaunchParams, validateRuntimeProfileMutationResponse, validateRuntimeProfileStopOutcome, validateRuntimeProfileUpdateFeed, validateRuntimeProfilesSnapshotResponse, validateRuntimeProvidersOutcome, validateRuntimeRunningOutcome, validateRuntimeStopOutcome, validateRuntimeVersionParams, validateS3AuthenticatedBundleImportParams, validateS3AuthenticatedDiscoveryParams, validateS3AuthenticatedImportParams, validateS3BundleImportObservation, validateS3BundleImportParams, validateS3ConditionalFileParams, validateS3CredentialParams, validateS3DiscoveryOutcome, validateS3DiscoveryParams, validateS3ImportCancelOutcome, validateS3ImportCancelParams, validateS3ImportOutcome, validateS3ImportParams, validateS3ImportStatusParams, validateS3PersistedImportsWire, validateS3PinnedFileParams, validateS3ReadMode, validateS3SelectedFileParams, validateS3TransferRetryParams, validateS3TransferRetryState, validateSearchCatalogParams, validateSearchHfModelsParams, validateSelectedVersionOutcome, validateServeModelParams, validateServeModelResponse, validateServingStatusResponse, validateServingStatusUpdateFeed, validateSetDefaultVersionOutcome, validateSetDefaultVersionParams, validateSetHfTokenParams, validateSetModelCategoryParams, validateSetModelLinkExclusionParams, validateSetModelRuntimeRouteParams, validateShardedSetsOutcome, validateSharedStorageScanOutcome, validateSourceImportStartedOutcome, validateSourceLookupStatusOutcome, validateStaleInstanceReleaseConfirmation, validateStaleInstanceReleaseResult, validateStartBackendSetupParams, validateStartConversionSetupParams, validateStartModelConversionParams, validateStartSourceImportParams, validateStartupFailureFrame, validateStatusTelemetrySnapshot, validateStatusTelemetryUpdateNotification, validateStopRuntimeProfileGenerationOutcome, validateStopRuntimeProfileGenerationParams, validateStopRuntimeProfileParams, validateSuccessOutcome, validateSupportedQuantTypesOutcome, validateSwitchVersionOutcome, validateSwitchVersionParams, validateTorchAdapterRequirement, validateTorchAlternativeMatch, validateTorchAlternativesOutcome, validateTorchAlternativesStatus, validateTorchCapabilityProbe, validateTorchDriverAvailability, validateTorchGpuVendor, validateTorchInstalledRuntime, validateTorchProbeAdapterStatus, validateTorchProbeCoreStatus, validateTorchProbeStatus, validateTorchPythonChoice, validateTorchReleaseCombination, validateTorchReleaseDriverStatus, validateTorchReleaseOptionsOutcome, validateTorchReleaseOptionsStatus, validateTorchReleaseRecommendation, validateTorchRuntimeAutomaticBuilds, validateTorchRuntimeHostDriver, validateTorchRuntimeHostDriverState, validateTorchRuntimeOptionsOutcome, validateTorchRuntimePreview, validateTorchRuntimePreviewArtifact, validateTorchRuntimePreviewOutcome, validateTorchRuntimePreviewQualification, validateTorchRuntimePreviewRejectionReason, validateTorchRuntimeProbeOutcome, validateTorchTrialCleanup, validateTorchTrialHealthStatus, validateTorchTrialStartupStatus, validateTorchVerifiedPackage, validateTorchVerifiedRuntime, validateTrialTorchRuntimeOutcome, validateTrialTorchRuntimeParams, validateUnregisterLibraryVolumeOutcome, validateUnserveModelParams, validateUnserveModelResponse, validateUpdateCheckResult, validateUpdateInferenceSettingsOutcome, validateUpdateInferenceSettingsParams, validateUpdateModelNotesOutcome, validateUpdateModelNotesParams, validateUpdateStreamError, validateUpsertRuntimeProfileParams, validateValidateInstallationsOutcome, validateValidateModelServingConfigParams, validateVersionInfoOutcome, validateVersionRepairOutcome, validateVersionRepairPackage, validateVersionRepairPlan, validateVersionStatusOutcome, validateVersionTagParams } from "./desktop-contract.validators.js";
class InvalidJsonRepresentation extends Error {
}
function copyJson(value, ancestors, budget) {
  if (--budget.remaining < 0) throw new InvalidJsonRepresentation("Oversized value");
  if (value === null || typeof value === "string" || typeof value === "boolean") return value;
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value !== "object" || ancestors.has(value)) throw new InvalidJsonRepresentation("Invalid JSON value");
  ancestors.add(value);
  if (Object.getOwnPropertySymbols(value).length !== 0) throw new InvalidJsonRepresentation("Invalid symbol property");
  const descriptors = Object.getOwnPropertyDescriptors(value);
  const entries = Object.entries(descriptors).filter(([key]) => !(Array.isArray(value) && key === "length"));
  if (Array.isArray(value) && (entries.length !== value.length || entries.some(([key]) => !/^(0|[1-9][0-9]*)$/.test(key)))) throw new InvalidJsonRepresentation("Invalid array properties");
  const result = Array.isArray(value) ? [] : /* @__PURE__ */ Object.create(null);
  for (const [key, descriptor] of entries) {
    if (!descriptor.enumerable || !("value" in descriptor)) throw new InvalidJsonRepresentation("Invalid property");
    Object.defineProperty(result, key, { value: copyJson(descriptor.value, ancestors, budget), enumerable: true, writable: false, configurable: false });
  }
  ancestors.delete(value);
  return Object.freeze(result);
}
function rejectionReason(validate) {
  const error = validate.errors?.[0];
  if (!error) return "Invalid desktop contract payload.";
  const field = error.params?.additionalProperty;
  const rule = error.keyword === "additionalProperties" && typeof field === "string" ? `unexpected field ${JSON.stringify(field.slice(0, 64))}` : error.message ?? error.keyword ?? "rejected";
  return `Invalid desktop contract payload at ${error.instancePath || "/"}: ${rule}.`.slice(0, 512);
}
function decode(input, validate) {
  try {
    const value = copyJson(input, /* @__PURE__ */ new Set(), { remaining: 1e6 });
    if (!validate(value)) return { status: "invalid", message: rejectionReason(validate) };
    return { status: "valid", value };
  } catch (error) {
    const reason = error instanceof InvalidJsonRepresentation ? `: ${error.message}` : "";
    return { status: "invalid", message: `Invalid desktop contract payload${reason}.` };
  }
}
function decodeAppIdParams(input) {
  return decode(input, validateAppIdParams);
}
function decodeAvailableVersionsOutcome(input) {
  return decode(input, validateAvailableVersionsOutcome);
}
function decodeBackendStatusOutcome(input) {
  return decode(input, validateBackendStatusOutcome);
}
function decodeBackfillLibraryCompanionFilesParams(input) {
  return decode(input, validateBackfillLibraryCompanionFilesParams);
}
function decodeBackfillModelCompanionFilesParams(input) {
  return decode(input, validateBackfillModelCompanionFilesParams);
}
function decodeBaseResponse(input) {
  return decode(input, validateBaseResponse);
}
function decodeBundleDirectoryParams(input) {
  return decode(input, validateBundleDirectoryParams);
}
function decodeCalculateReleaseSizeParams(input) {
  return decode(input, validateCalculateReleaseSizeParams);
}
function decodeCancelInstallationOutcome(input) {
  return decode(input, validateCancelInstallationOutcome);
}
function decodeCancelModelMoveParams(input) {
  return decode(input, validateCancelModelMoveParams);
}
function decodeCatalogSearchOutcome(input) {
  return decode(input, validateCatalogSearchOutcome);
}
function decodeCheckLauncherUpdatesParams(input) {
  return decode(input, validateCheckLauncherUpdatesParams);
}
function decodeCheckVersionDependenciesOutcome(input) {
  return decode(input, validateCheckVersionDependenciesOutcome);
}
function decodeCheckVersionDependenciesParams(input) {
  return decode(input, validateCheckVersionDependenciesParams);
}
function decodeClassifyModelImportPathsParams(input) {
  return decode(input, validateClassifyModelImportPathsParams);
}
function decodeCleanBrokenLinksResponse(input) {
  return decode(input, validateCleanBrokenLinksResponse);
}
function decodeClearModelRuntimeRouteParams(input) {
  return decode(input, validateClearModelRuntimeRouteParams);
}
function decodeCompanionBackfillReport(input) {
  return decode(input, validateCompanionBackfillReport);
}
function decodeConversionCancelledOutcome(input) {
  return decode(input, validateConversionCancelledOutcome);
}
function decodeConversionEnvironmentOutcome(input) {
  return decode(input, validateConversionEnvironmentOutcome);
}
function decodeConversionIdParams(input) {
  return decode(input, validateConversionIdParams);
}
function decodeConversionListOutcome(input) {
  return decode(input, validateConversionListOutcome);
}
function decodeConversionProgressResponse(input) {
  return decode(input, validateConversionProgressResponse);
}
function decodeConversionSetupStartedOutcome(input) {
  return decode(input, validateConversionSetupStartedOutcome);
}
function decodeConversionSetupStatusOutcome(input) {
  return decode(input, validateConversionSetupStatusOutcome);
}
function decodeConversionStartedOutcome(input) {
  return decode(input, validateConversionStartedOutcome);
}
function decodeDeleteGeneratedArtifactParams(input) {
  return decode(input, validateDeleteGeneratedArtifactParams);
}
function decodeDeleteGeneratedArtifactReply(input) {
  return decode(input, validateDeleteGeneratedArtifactReply);
}
function decodeDeleteModelMigrationReportParams(input) {
  return decode(input, validateDeleteModelMigrationReportParams);
}
function decodeDeleteModelResponse(input) {
  return decode(input, validateDeleteModelResponse);
}
function decodeDeleteRuntimeProfileParams(input) {
  return decode(input, validateDeleteRuntimeProfileParams);
}
function decodeDetectShardedSetsParams(input) {
  return decode(input, validateDetectShardedSetsParams);
}
function decodeDiskSpaceResponse(input) {
  return decode(input, validateDiskSpaceResponse);
}
function decodeDownloadIdParams(input) {
  return decode(input, validateDownloadIdParams);
}
function decodeDownloadListOutcome(input) {
  return decode(input, validateDownloadListOutcome);
}
function decodeDownloadLocationReport(input) {
  return decode(input, validateDownloadLocationReport);
}
function decodeDownloadModelFromHfParams(input) {
  return decode(input, validateDownloadModelFromHfParams);
}
function decodeDownloadMutationOutcome(input) {
  return decode(input, validateDownloadMutationOutcome);
}
function decodeDownloadResolutionRequest(input) {
  return decode(input, validateDownloadResolutionRequest);
}
function decodeDownloadStartedOutcome(input) {
  return decode(input, validateDownloadStartedOutcome);
}
function decodeDownloadStatusOutcome(input) {
  return decode(input, validateDownloadStatusOutcome);
}
function decodeEmbeddedMetadataOutcome(input) {
  return decode(input, validateEmbeddedMetadataOutcome);
}
function decodeEmptyParams(input) {
  return decode(input, validateEmptyParams);
}
function decodeExternalDiffusersImportParams(input) {
  return decode(input, validateExternalDiffusersImportParams);
}
function decodeFileLinkCountOutcome(input) {
  return decode(input, validateFileLinkCountOutcome);
}
function decodeFilePathParams(input) {
  return decode(input, validateFilePathParams);
}
function decodeFilePathsParams(input) {
  return decode(input, validateFilePathsParams);
}
function decodeFileTypeValidationResponse(input) {
  return decode(input, validateFileTypeValidationResponse);
}
function decodeFilesWritableOutcome(input) {
  return decode(input, validateFilesWritableOutcome);
}
function decodeFindTorchAlternativesParams(input) {
  return decode(input, validateFindTorchAlternativesParams);
}
function decodeFinishRetainedImportOutcome(input) {
  return decode(input, validateFinishRetainedImportOutcome);
}
function decodeGeneratedArtifactsReply(input) {
  return decode(input, validateGeneratedArtifactsReply);
}
function decodeGetAvailableVersionsParams(input) {
  return decode(input, validateGetAvailableVersionsParams);
}
function decodeGetBackendSetupParams(input) {
  return decode(input, validateGetBackendSetupParams);
}
function decodeGetHfDownloadDetailsParams(input) {
  return decode(input, validateGetHfDownloadDetailsParams);
}
function decodeGetLinkHealthParams(input) {
  return decode(input, validateGetLinkHealthParams);
}
function decodeGetModelCapabilitiesParams(input) {
  return decode(input, validateGetModelCapabilitiesParams);
}
function decodeGetRelatedModelsParams(input) {
  return decode(input, validateGetRelatedModelsParams);
}
function decodeGetReleaseDependenciesOutcome(input) {
  return decode(input, validateGetReleaseDependenciesOutcome);
}
function decodeGetReleaseDependenciesParams(input) {
  return decode(input, validateGetReleaseDependenciesParams);
}
function decodeGetTorchReleaseOptionsParams(input) {
  return decode(input, validateGetTorchReleaseOptionsParams);
}
function decodeGetTorchRuntimeProbeParams(input) {
  return decode(input, validateGetTorchRuntimeProbeParams);
}
function decodeGithubCacheStatusOutcome(input) {
  return decode(input, validateGithubCacheStatusOutcome);
}
function decodeHfAuthOutcome(input) {
  return decode(input, validateHfAuthOutcome);
}
function decodeHfDownloadDetailsOutcome(input) {
  return decode(input, validateHfDownloadDetailsOutcome);
}
function decodeHfMetadataLookupOutcome(input) {
  return decode(input, validateHfMetadataLookupOutcome);
}
function decodeHfModelSearchOutcome(input) {
  return decode(input, validateHfModelSearchOutcome);
}
function decodeImportBatchOutcome(input) {
  return decode(input, validateImportBatchOutcome);
}
function decodeImportBatchParams(input) {
  return decode(input, validateImportBatchParams);
}
function decodeImportModelParams(input) {
  return decode(input, validateImportModelParams);
}
function decodeImportPathClassificationsOutcome(input) {
  return decode(input, validateImportPathClassificationsOutcome);
}
function decodeInferenceSettingsOutcome(input) {
  return decode(input, validateInferenceSettingsOutcome);
}
function decodeInstallVersionDependenciesOutcome(input) {
  return decode(input, validateInstallVersionDependenciesOutcome);
}
function decodeInstallVersionDependenciesParams(input) {
  return decode(input, validateInstallVersionDependenciesParams);
}
function decodeInstallVersionOutcome(input) {
  return decode(input, validateInstallVersionOutcome);
}
function decodeInstallVersionParams(input) {
  return decode(input, validateInstallVersionParams);
}
function decodeInstallationProgressOutcome(input) {
  return decode(input, validateInstallationProgressOutcome);
}
function decodeInstalledVersionsOutcome(input) {
  return decode(input, validateInstalledVersionsOutcome);
}
function decodeLaunchResponse(input) {
  return decode(input, validateLaunchResponse);
}
function decodeLaunchRuntimeProfileParams(input) {
  return decode(input, validateLaunchRuntimeProfileParams);
}
function decodeLauncherRootSelectionResult(input) {
  return decode(input, validateLauncherRootSelectionResult);
}
function decodeLauncherRootStartupState(input) {
  return decode(input, validateLauncherRootStartupState);
}
function decodeLauncherVersionOutcome(input) {
  return decode(input, validateLauncherVersionOutcome);
}
function decodeLibraryModelMetadataOutcome(input) {
  return decode(input, validateLibraryModelMetadataOutcome);
}
function decodeLibraryStatusResponse(input) {
  return decode(input, validateLibraryStatusResponse);
}
function decodeLibraryUpgradeConfirmation(input) {
  return decode(input, validateLibraryUpgradeConfirmation);
}
function decodeLibraryUpgradeResult(input) {
  return decode(input, validateLibraryUpgradeResult);
}
function decodeLibraryVolumeIdParams(input) {
  return decode(input, validateLibraryVolumeIdParams);
}
function decodeLibraryVolumesOutcome(input) {
  return decode(input, validateLibraryVolumesOutcome);
}
function decodeLinkExclusionsResponse(input) {
  return decode(input, validateLinkExclusionsResponse);
}
function decodeLinkHealthOutcome(input) {
  return decode(input, validateLinkHealthOutcome);
}
function decodeMigrationDryRunOutcome(input) {
  return decode(input, validateMigrationDryRunOutcome);
}
function decodeMigrationExecutionOutcome(input) {
  return decode(input, validateMigrationExecutionOutcome);
}
function decodeMigrationReportDeletedOutcome(input) {
  return decode(input, validateMigrationReportDeletedOutcome);
}
function decodeMigrationReportsOutcome(input) {
  return decode(input, validateMigrationReportsOutcome);
}
function decodeMigrationReportsPrunedOutcome(input) {
  return decode(input, validateMigrationReportsPrunedOutcome);
}
function decodeModelCapabilitiesReply(input) {
  return decode(input, validateModelCapabilitiesReply);
}
function decodeModelCategoryOutcome(input) {
  return decode(input, validateModelCategoryOutcome);
}
function decodeModelDocumentsResponse(input) {
  return decode(input, validateModelDocumentsResponse);
}
function decodeModelDownloadUpdateOutcome(input) {
  return decode(input, validateModelDownloadUpdateOutcome);
}
function decodeModelFileParams(input) {
  return decode(input, validateModelFileParams);
}
function decodeModelIdParams(input) {
  return decode(input, validateModelIdParams);
}
function decodeModelImportPlansOutcome(input) {
  return decode(input, validateModelImportPlansOutcome);
}
function decodeModelImportResult(input) {
  return decode(input, validateModelImportResult);
}
function decodeModelImportSelection(input) {
  return decode(input, validateModelImportSelection);
}
function decodeModelIndexRefreshOutcome(input) {
  return decode(input, validateModelIndexRefreshOutcome);
}
function decodeModelLibraryUpdateNotification(input) {
  return decode(input, validateModelLibraryUpdateNotification);
}
function decodeModelLibraryUpdatesSinceParams(input) {
  return decode(input, validateModelLibraryUpdatesSinceParams);
}
function decodeModelLookupOutcome(input) {
  return decode(input, validateModelLookupOutcome);
}
function decodeModelLookupParams(input) {
  return decode(input, validateModelLookupParams);
}
function decodeModelMoveRequestOutcome(input) {
  return decode(input, validateModelMoveRequestOutcome);
}
function decodeModelOperationReply(input) {
  return decode(input, validateModelOperationReply);
}
function decodeModelPackageFactsSummaryResult(input) {
  return decode(input, validateModelPackageFactsSummaryResult);
}
function decodeModelPackageFactsSummarySnapshot(input) {
  return decode(input, validateModelPackageFactsSummarySnapshot);
}
function decodeModelPackageFactsSummarySnapshotParams(input) {
  return decode(input, validateModelPackageFactsSummarySnapshotParams);
}
function decodeModelRunOptionsOutcome(input) {
  return decode(input, validateModelRunOptionsOutcome);
}
function decodeModelServeValidationResponse(input) {
  return decode(input, validateModelServeValidationResponse);
}
function decodeModelsOutcome(input) {
  return decode(input, validateModelsOutcome);
}
function decodeMoveModelToVolumeParams(input) {
  return decode(input, validateMoveModelToVolumeParams);
}
function decodeNetworkStatusResponse(input) {
  return decode(input, validateNetworkStatusResponse);
}
function decodeOllamaConnectionParams(input) {
  return decode(input, validateOllamaConnectionParams);
}
function decodeOllamaCreateModelOutcome(input) {
  return decode(input, validateOllamaCreateModelOutcome);
}
function decodeOllamaCreateModelParams(input) {
  return decode(input, validateOllamaCreateModelParams);
}
function decodeOllamaModelNameParams(input) {
  return decode(input, validateOllamaModelNameParams);
}
function decodeOllamaModelsOutcome(input) {
  return decode(input, validateOllamaModelsOutcome);
}
function decodeOllamaRunningModelsOutcome(input) {
  return decode(input, validateOllamaRunningModelsOutcome);
}
function decodeOpenPathParams(input) {
  return decode(input, validateOpenPathParams);
}
function decodeOperationStatusOutcome(input) {
  return decode(input, validateOperationStatusOutcome);
}
function decodePartialDownloadOutcome(input) {
  return decode(input, validatePartialDownloadOutcome);
}
function decodePlanModelImportParams(input) {
  return decode(input, validatePlanModelImportParams);
}
function decodePluginsOutcome(input) {
  return decode(input, validatePluginsOutcome);
}
function decodePreviewTorchRuntimeParams(input) {
  return decode(input, validatePreviewTorchRuntimeParams);
}
function decodePruneModelMigrationReportsParams(input) {
  return decode(input, validatePruneModelMigrationReportsParams);
}
function decodePublicError(input) {
  return decode(input, validatePublicError);
}
function decodePumasModelRef(input) {
  return decode(input, validatePumasModelRef);
}
function decodeRecoverDownloadParams(input) {
  return decode(input, validateRecoverDownloadParams);
}
function decodeRefetchModelMetadataOutcome(input) {
  return decode(input, validateRefetchModelMetadataOutcome);
}
function decodeRegisterLibraryVolumeOutcome(input) {
  return decode(input, validateRegisterLibraryVolumeOutcome);
}
function decodeRegisterLibraryVolumeParams(input) {
  return decode(input, validateRegisterLibraryVolumeParams);
}
function decodeReidentificationOutcome(input) {
  return decode(input, validateReidentificationOutcome);
}
function decodeReidentifyImportedModelsParams(input) {
  return decode(input, validateReidentifyImportedModelsParams);
}
function decodeRelatedModelsOutcome(input) {
  return decode(input, validateRelatedModelsOutcome);
}
function decodeReleaseSize(input) {
  return decode(input, validateReleaseSize);
}
function decodeRemoveOrphanedLinksOutcome(input) {
  return decode(input, validateRemoveOrphanedLinksOutcome);
}
function decodeRemoveVersionOutcome(input) {
  return decode(input, validateRemoveVersionOutcome);
}
function decodeRepairVersionFailed(input) {
  return decode(input, validateRepairVersionFailed);
}
function decodeRepairVersionOutcome(input) {
  return decode(input, validateRepairVersionOutcome);
}
function decodeRepairVersionStarted(input) {
  return decode(input, validateRepairVersionStarted);
}
function decodeResolvePumasModelRefParams(input) {
  return decode(input, validateResolvePumasModelRefParams);
}
function decodeResolvedModelPackageFacts(input) {
  return decode(input, validateResolvedModelPackageFacts);
}
function decodeRouterProfileSyncStatus(input) {
  return decode(input, validateRouterProfileSyncStatus);
}
function decodeRunModelOperationParams(input) {
  return decode(input, validateRunModelOperationParams);
}
function decodeRuntimeAppParams(input) {
  return decode(input, validateRuntimeAppParams);
}
function decodeRuntimeInstallsOutcome(input) {
  return decode(input, validateRuntimeInstallsOutcome);
}
function decodeRuntimeLaunchOutcome(input) {
  return decode(input, validateRuntimeLaunchOutcome);
}
function decodeRuntimeLaunchParams(input) {
  return decode(input, validateRuntimeLaunchParams);
}
function decodeRuntimeProfileMutationResponse(input) {
  return decode(input, validateRuntimeProfileMutationResponse);
}
function decodeRuntimeProfileStopOutcome(input) {
  return decode(input, validateRuntimeProfileStopOutcome);
}
function decodeRuntimeProfileUpdateFeed(input) {
  return decode(input, validateRuntimeProfileUpdateFeed);
}
function decodeRuntimeProfilesSnapshotResponse(input) {
  return decode(input, validateRuntimeProfilesSnapshotResponse);
}
function decodeRuntimeProvidersOutcome(input) {
  return decode(input, validateRuntimeProvidersOutcome);
}
function decodeRuntimeRunningOutcome(input) {
  return decode(input, validateRuntimeRunningOutcome);
}
function decodeRuntimeStopOutcome(input) {
  return decode(input, validateRuntimeStopOutcome);
}
function decodeRuntimeVersionParams(input) {
  return decode(input, validateRuntimeVersionParams);
}
function decodeS3AuthenticatedBundleImportParams(input) {
  return decode(input, validateS3AuthenticatedBundleImportParams);
}
function decodeS3AuthenticatedDiscoveryParams(input) {
  return decode(input, validateS3AuthenticatedDiscoveryParams);
}
function decodeS3AuthenticatedImportParams(input) {
  return decode(input, validateS3AuthenticatedImportParams);
}
function decodeS3BundleImportObservation(input) {
  return decode(input, validateS3BundleImportObservation);
}
function decodeS3BundleImportParams(input) {
  return decode(input, validateS3BundleImportParams);
}
function decodeS3ConditionalFileParams(input) {
  return decode(input, validateS3ConditionalFileParams);
}
function decodeS3CredentialParams(input) {
  return decode(input, validateS3CredentialParams);
}
function decodeS3DiscoveryOutcome(input) {
  return decode(input, validateS3DiscoveryOutcome);
}
function decodeS3DiscoveryParams(input) {
  return decode(input, validateS3DiscoveryParams);
}
function decodeS3ImportCancelOutcome(input) {
  return decode(input, validateS3ImportCancelOutcome);
}
function decodeS3ImportCancelParams(input) {
  return decode(input, validateS3ImportCancelParams);
}
function decodeS3ImportOutcome(input) {
  return decode(input, validateS3ImportOutcome);
}
function decodeS3ImportParams(input) {
  return decode(input, validateS3ImportParams);
}
function decodeS3ImportStatusParams(input) {
  return decode(input, validateS3ImportStatusParams);
}
function decodeS3PersistedImportsWire(input) {
  return decode(input, validateS3PersistedImportsWire);
}
function decodeS3PinnedFileParams(input) {
  return decode(input, validateS3PinnedFileParams);
}
function decodeS3ReadMode(input) {
  return decode(input, validateS3ReadMode);
}
function decodeS3SelectedFileParams(input) {
  return decode(input, validateS3SelectedFileParams);
}
function decodeS3TransferRetryParams(input) {
  return decode(input, validateS3TransferRetryParams);
}
function decodeS3TransferRetryState(input) {
  return decode(input, validateS3TransferRetryState);
}
function decodeSearchCatalogParams(input) {
  return decode(input, validateSearchCatalogParams);
}
function decodeSearchHfModelsParams(input) {
  return decode(input, validateSearchHfModelsParams);
}
function decodeSelectedVersionOutcome(input) {
  return decode(input, validateSelectedVersionOutcome);
}
function decodeServeModelParams(input) {
  return decode(input, validateServeModelParams);
}
function decodeServeModelResponse(input) {
  return decode(input, validateServeModelResponse);
}
function decodeServingStatusResponse(input) {
  return decode(input, validateServingStatusResponse);
}
function decodeServingStatusUpdateFeed(input) {
  return decode(input, validateServingStatusUpdateFeed);
}
function decodeSetDefaultVersionOutcome(input) {
  return decode(input, validateSetDefaultVersionOutcome);
}
function decodeSetDefaultVersionParams(input) {
  return decode(input, validateSetDefaultVersionParams);
}
function decodeSetHfTokenParams(input) {
  return decode(input, validateSetHfTokenParams);
}
function decodeSetModelCategoryParams(input) {
  return decode(input, validateSetModelCategoryParams);
}
function decodeSetModelLinkExclusionParams(input) {
  return decode(input, validateSetModelLinkExclusionParams);
}
function decodeSetModelRuntimeRouteParams(input) {
  return decode(input, validateSetModelRuntimeRouteParams);
}
function decodeShardedSetsOutcome(input) {
  return decode(input, validateShardedSetsOutcome);
}
function decodeSharedStorageScanOutcome(input) {
  return decode(input, validateSharedStorageScanOutcome);
}
function decodeSourceImportStartedOutcome(input) {
  return decode(input, validateSourceImportStartedOutcome);
}
function decodeSourceLookupStatusOutcome(input) {
  return decode(input, validateSourceLookupStatusOutcome);
}
function decodeStaleInstanceReleaseConfirmation(input) {
  return decode(input, validateStaleInstanceReleaseConfirmation);
}
function decodeStaleInstanceReleaseResult(input) {
  return decode(input, validateStaleInstanceReleaseResult);
}
function decodeStartBackendSetupParams(input) {
  return decode(input, validateStartBackendSetupParams);
}
function decodeStartConversionSetupParams(input) {
  return decode(input, validateStartConversionSetupParams);
}
function decodeStartModelConversionParams(input) {
  return decode(input, validateStartModelConversionParams);
}
function decodeStartSourceImportParams(input) {
  return decode(input, validateStartSourceImportParams);
}
function decodeStartupFailureFrame(input) {
  return decode(input, validateStartupFailureFrame);
}
function decodeStatusTelemetrySnapshot(input) {
  return decode(input, validateStatusTelemetrySnapshot);
}
function decodeStatusTelemetryUpdateNotification(input) {
  return decode(input, validateStatusTelemetryUpdateNotification);
}
function decodeStopRuntimeProfileGenerationOutcome(input) {
  return decode(input, validateStopRuntimeProfileGenerationOutcome);
}
function decodeStopRuntimeProfileGenerationParams(input) {
  return decode(input, validateStopRuntimeProfileGenerationParams);
}
function decodeStopRuntimeProfileParams(input) {
  return decode(input, validateStopRuntimeProfileParams);
}
function decodeSuccessOutcome(input) {
  return decode(input, validateSuccessOutcome);
}
function decodeSupportedQuantTypesOutcome(input) {
  return decode(input, validateSupportedQuantTypesOutcome);
}
function decodeSwitchVersionOutcome(input) {
  return decode(input, validateSwitchVersionOutcome);
}
function decodeSwitchVersionParams(input) {
  return decode(input, validateSwitchVersionParams);
}
function decodeTorchAdapterRequirement(input) {
  return decode(input, validateTorchAdapterRequirement);
}
function decodeTorchAlternativeMatch(input) {
  return decode(input, validateTorchAlternativeMatch);
}
function decodeTorchAlternativesOutcome(input) {
  return decode(input, validateTorchAlternativesOutcome);
}
function decodeTorchAlternativesStatus(input) {
  return decode(input, validateTorchAlternativesStatus);
}
function decodeTorchCapabilityProbe(input) {
  return decode(input, validateTorchCapabilityProbe);
}
function decodeTorchDriverAvailability(input) {
  return decode(input, validateTorchDriverAvailability);
}
function decodeTorchGpuVendor(input) {
  return decode(input, validateTorchGpuVendor);
}
function decodeTorchInstalledRuntime(input) {
  return decode(input, validateTorchInstalledRuntime);
}
function decodeTorchProbeAdapterStatus(input) {
  return decode(input, validateTorchProbeAdapterStatus);
}
function decodeTorchProbeCoreStatus(input) {
  return decode(input, validateTorchProbeCoreStatus);
}
function decodeTorchProbeStatus(input) {
  return decode(input, validateTorchProbeStatus);
}
function decodeTorchPythonChoice(input) {
  return decode(input, validateTorchPythonChoice);
}
function decodeTorchReleaseCombination(input) {
  return decode(input, validateTorchReleaseCombination);
}
function decodeTorchReleaseDriverStatus(input) {
  return decode(input, validateTorchReleaseDriverStatus);
}
function decodeTorchReleaseOptionsOutcome(input) {
  return decode(input, validateTorchReleaseOptionsOutcome);
}
function decodeTorchReleaseOptionsStatus(input) {
  return decode(input, validateTorchReleaseOptionsStatus);
}
function decodeTorchReleaseRecommendation(input) {
  return decode(input, validateTorchReleaseRecommendation);
}
function decodeTorchRuntimeAutomaticBuilds(input) {
  return decode(input, validateTorchRuntimeAutomaticBuilds);
}
function decodeTorchRuntimeHostDriver(input) {
  return decode(input, validateTorchRuntimeHostDriver);
}
function decodeTorchRuntimeHostDriverState(input) {
  return decode(input, validateTorchRuntimeHostDriverState);
}
function decodeTorchRuntimeOptionsOutcome(input) {
  return decode(input, validateTorchRuntimeOptionsOutcome);
}
function decodeTorchRuntimePreview(input) {
  return decode(input, validateTorchRuntimePreview);
}
function decodeTorchRuntimePreviewArtifact(input) {
  return decode(input, validateTorchRuntimePreviewArtifact);
}
function decodeTorchRuntimePreviewOutcome(input) {
  return decode(input, validateTorchRuntimePreviewOutcome);
}
function decodeTorchRuntimePreviewQualification(input) {
  return decode(input, validateTorchRuntimePreviewQualification);
}
function decodeTorchRuntimePreviewRejectionReason(input) {
  return decode(input, validateTorchRuntimePreviewRejectionReason);
}
function decodeTorchRuntimeProbeOutcome(input) {
  return decode(input, validateTorchRuntimeProbeOutcome);
}
function decodeTorchTrialCleanup(input) {
  return decode(input, validateTorchTrialCleanup);
}
function decodeTorchTrialHealthStatus(input) {
  return decode(input, validateTorchTrialHealthStatus);
}
function decodeTorchTrialStartupStatus(input) {
  return decode(input, validateTorchTrialStartupStatus);
}
function decodeTorchVerifiedPackage(input) {
  return decode(input, validateTorchVerifiedPackage);
}
function decodeTorchVerifiedRuntime(input) {
  return decode(input, validateTorchVerifiedRuntime);
}
function decodeTrialTorchRuntimeOutcome(input) {
  return decode(input, validateTrialTorchRuntimeOutcome);
}
function decodeTrialTorchRuntimeParams(input) {
  return decode(input, validateTrialTorchRuntimeParams);
}
function decodeUnregisterLibraryVolumeOutcome(input) {
  return decode(input, validateUnregisterLibraryVolumeOutcome);
}
function decodeUnserveModelParams(input) {
  return decode(input, validateUnserveModelParams);
}
function decodeUnserveModelResponse(input) {
  return decode(input, validateUnserveModelResponse);
}
function decodeUpdateCheckResult(input) {
  return decode(input, validateUpdateCheckResult);
}
function decodeUpdateInferenceSettingsOutcome(input) {
  return decode(input, validateUpdateInferenceSettingsOutcome);
}
function decodeUpdateInferenceSettingsParams(input) {
  return decode(input, validateUpdateInferenceSettingsParams);
}
function decodeUpdateModelNotesOutcome(input) {
  return decode(input, validateUpdateModelNotesOutcome);
}
function decodeUpdateModelNotesParams(input) {
  return decode(input, validateUpdateModelNotesParams);
}
function decodeUpdateStreamError(input) {
  return decode(input, validateUpdateStreamError);
}
function decodeUpsertRuntimeProfileParams(input) {
  return decode(input, validateUpsertRuntimeProfileParams);
}
function decodeValidateInstallationsOutcome(input) {
  return decode(input, validateValidateInstallationsOutcome);
}
function decodeValidateModelServingConfigParams(input) {
  return decode(input, validateValidateModelServingConfigParams);
}
function decodeVersionInfoOutcome(input) {
  return decode(input, validateVersionInfoOutcome);
}
function decodeVersionRepairOutcome(input) {
  return decode(input, validateVersionRepairOutcome);
}
function decodeVersionRepairPackage(input) {
  return decode(input, validateVersionRepairPackage);
}
function decodeVersionRepairPlan(input) {
  return decode(input, validateVersionRepairPlan);
}
function decodeVersionStatusOutcome(input) {
  return decode(input, validateVersionStatusOutcome);
}
function decodeVersionTagParams(input) {
  return decode(input, validateVersionTagParams);
}
export {
  decodeAppIdParams,
  decodeAvailableVersionsOutcome,
  decodeBackendStatusOutcome,
  decodeBackfillLibraryCompanionFilesParams,
  decodeBackfillModelCompanionFilesParams,
  decodeBaseResponse,
  decodeBundleDirectoryParams,
  decodeCalculateReleaseSizeParams,
  decodeCancelInstallationOutcome,
  decodeCancelModelMoveParams,
  decodeCatalogSearchOutcome,
  decodeCheckLauncherUpdatesParams,
  decodeCheckVersionDependenciesOutcome,
  decodeCheckVersionDependenciesParams,
  decodeClassifyModelImportPathsParams,
  decodeCleanBrokenLinksResponse,
  decodeClearModelRuntimeRouteParams,
  decodeCompanionBackfillReport,
  decodeConversionCancelledOutcome,
  decodeConversionEnvironmentOutcome,
  decodeConversionIdParams,
  decodeConversionListOutcome,
  decodeConversionProgressResponse,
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
  decodeDownloadStatusOutcome,
  decodeEmbeddedMetadataOutcome,
  decodeEmptyParams,
  decodeExternalDiffusersImportParams,
  decodeFileLinkCountOutcome,
  decodeFilePathParams,
  decodeFilePathsParams,
  decodeFileTypeValidationResponse,
  decodeFilesWritableOutcome,
  decodeFindTorchAlternativesParams,
  decodeFinishRetainedImportOutcome,
  decodeGeneratedArtifactsReply,
  decodeGetAvailableVersionsParams,
  decodeGetBackendSetupParams,
  decodeGetHfDownloadDetailsParams,
  decodeGetLinkHealthParams,
  decodeGetModelCapabilitiesParams,
  decodeGetRelatedModelsParams,
  decodeGetReleaseDependenciesOutcome,
  decodeGetReleaseDependenciesParams,
  decodeGetTorchReleaseOptionsParams,
  decodeGetTorchRuntimeProbeParams,
  decodeGithubCacheStatusOutcome,
  decodeHfAuthOutcome,
  decodeHfDownloadDetailsOutcome,
  decodeHfMetadataLookupOutcome,
  decodeHfModelSearchOutcome,
  decodeImportBatchOutcome,
  decodeImportBatchParams,
  decodeImportModelParams,
  decodeImportPathClassificationsOutcome,
  decodeInferenceSettingsOutcome,
  decodeInstallVersionDependenciesOutcome,
  decodeInstallVersionDependenciesParams,
  decodeInstallVersionOutcome,
  decodeInstallVersionParams,
  decodeInstallationProgressOutcome,
  decodeInstalledVersionsOutcome,
  decodeLaunchResponse,
  decodeLaunchRuntimeProfileParams,
  decodeLauncherRootSelectionResult,
  decodeLauncherRootStartupState,
  decodeLauncherVersionOutcome,
  decodeLibraryModelMetadataOutcome,
  decodeLibraryStatusResponse,
  decodeLibraryUpgradeConfirmation,
  decodeLibraryUpgradeResult,
  decodeLibraryVolumeIdParams,
  decodeLibraryVolumesOutcome,
  decodeLinkExclusionsResponse,
  decodeLinkHealthOutcome,
  decodeMigrationDryRunOutcome,
  decodeMigrationExecutionOutcome,
  decodeMigrationReportDeletedOutcome,
  decodeMigrationReportsOutcome,
  decodeMigrationReportsPrunedOutcome,
  decodeModelCapabilitiesReply,
  decodeModelCategoryOutcome,
  decodeModelDocumentsResponse,
  decodeModelDownloadUpdateOutcome,
  decodeModelFileParams,
  decodeModelIdParams,
  decodeModelImportPlansOutcome,
  decodeModelImportResult,
  decodeModelImportSelection,
  decodeModelIndexRefreshOutcome,
  decodeModelLibraryUpdateNotification,
  decodeModelLibraryUpdatesSinceParams,
  decodeModelLookupOutcome,
  decodeModelLookupParams,
  decodeModelMoveRequestOutcome,
  decodeModelOperationReply,
  decodeModelPackageFactsSummaryResult,
  decodeModelPackageFactsSummarySnapshot,
  decodeModelPackageFactsSummarySnapshotParams,
  decodeModelRunOptionsOutcome,
  decodeModelServeValidationResponse,
  decodeModelsOutcome,
  decodeMoveModelToVolumeParams,
  decodeNetworkStatusResponse,
  decodeOllamaConnectionParams,
  decodeOllamaCreateModelOutcome,
  decodeOllamaCreateModelParams,
  decodeOllamaModelNameParams,
  decodeOllamaModelsOutcome,
  decodeOllamaRunningModelsOutcome,
  decodeOpenPathParams,
  decodeOperationStatusOutcome,
  decodePartialDownloadOutcome,
  decodePlanModelImportParams,
  decodePluginsOutcome,
  decodePreviewTorchRuntimeParams,
  decodePruneModelMigrationReportsParams,
  decodePublicError,
  decodePumasModelRef,
  decodeRecoverDownloadParams,
  decodeRefetchModelMetadataOutcome,
  decodeRegisterLibraryVolumeOutcome,
  decodeRegisterLibraryVolumeParams,
  decodeReidentificationOutcome,
  decodeReidentifyImportedModelsParams,
  decodeRelatedModelsOutcome,
  decodeReleaseSize,
  decodeRemoveOrphanedLinksOutcome,
  decodeRemoveVersionOutcome,
  decodeRepairVersionFailed,
  decodeRepairVersionOutcome,
  decodeRepairVersionStarted,
  decodeResolvePumasModelRefParams,
  decodeResolvedModelPackageFacts,
  decodeRouterProfileSyncStatus,
  decodeRunModelOperationParams,
  decodeRuntimeAppParams,
  decodeRuntimeInstallsOutcome,
  decodeRuntimeLaunchOutcome,
  decodeRuntimeLaunchParams,
  decodeRuntimeProfileMutationResponse,
  decodeRuntimeProfileStopOutcome,
  decodeRuntimeProfileUpdateFeed,
  decodeRuntimeProfilesSnapshotResponse,
  decodeRuntimeProvidersOutcome,
  decodeRuntimeRunningOutcome,
  decodeRuntimeStopOutcome,
  decodeRuntimeVersionParams,
  decodeS3AuthenticatedBundleImportParams,
  decodeS3AuthenticatedDiscoveryParams,
  decodeS3AuthenticatedImportParams,
  decodeS3BundleImportObservation,
  decodeS3BundleImportParams,
  decodeS3ConditionalFileParams,
  decodeS3CredentialParams,
  decodeS3DiscoveryOutcome,
  decodeS3DiscoveryParams,
  decodeS3ImportCancelOutcome,
  decodeS3ImportCancelParams,
  decodeS3ImportOutcome,
  decodeS3ImportParams,
  decodeS3ImportStatusParams,
  decodeS3PersistedImportsWire,
  decodeS3PinnedFileParams,
  decodeS3ReadMode,
  decodeS3SelectedFileParams,
  decodeS3TransferRetryParams,
  decodeS3TransferRetryState,
  decodeSearchCatalogParams,
  decodeSearchHfModelsParams,
  decodeSelectedVersionOutcome,
  decodeServeModelParams,
  decodeServeModelResponse,
  decodeServingStatusResponse,
  decodeServingStatusUpdateFeed,
  decodeSetDefaultVersionOutcome,
  decodeSetDefaultVersionParams,
  decodeSetHfTokenParams,
  decodeSetModelCategoryParams,
  decodeSetModelLinkExclusionParams,
  decodeSetModelRuntimeRouteParams,
  decodeShardedSetsOutcome,
  decodeSharedStorageScanOutcome,
  decodeSourceImportStartedOutcome,
  decodeSourceLookupStatusOutcome,
  decodeStaleInstanceReleaseConfirmation,
  decodeStaleInstanceReleaseResult,
  decodeStartBackendSetupParams,
  decodeStartConversionSetupParams,
  decodeStartModelConversionParams,
  decodeStartSourceImportParams,
  decodeStartupFailureFrame,
  decodeStatusTelemetrySnapshot,
  decodeStatusTelemetryUpdateNotification,
  decodeStopRuntimeProfileGenerationOutcome,
  decodeStopRuntimeProfileGenerationParams,
  decodeStopRuntimeProfileParams,
  decodeSuccessOutcome,
  decodeSupportedQuantTypesOutcome,
  decodeSwitchVersionOutcome,
  decodeSwitchVersionParams,
  decodeTorchAdapterRequirement,
  decodeTorchAlternativeMatch,
  decodeTorchAlternativesOutcome,
  decodeTorchAlternativesStatus,
  decodeTorchCapabilityProbe,
  decodeTorchDriverAvailability,
  decodeTorchGpuVendor,
  decodeTorchInstalledRuntime,
  decodeTorchProbeAdapterStatus,
  decodeTorchProbeCoreStatus,
  decodeTorchProbeStatus,
  decodeTorchPythonChoice,
  decodeTorchReleaseCombination,
  decodeTorchReleaseDriverStatus,
  decodeTorchReleaseOptionsOutcome,
  decodeTorchReleaseOptionsStatus,
  decodeTorchReleaseRecommendation,
  decodeTorchRuntimeAutomaticBuilds,
  decodeTorchRuntimeHostDriver,
  decodeTorchRuntimeHostDriverState,
  decodeTorchRuntimeOptionsOutcome,
  decodeTorchRuntimePreview,
  decodeTorchRuntimePreviewArtifact,
  decodeTorchRuntimePreviewOutcome,
  decodeTorchRuntimePreviewQualification,
  decodeTorchRuntimePreviewRejectionReason,
  decodeTorchRuntimeProbeOutcome,
  decodeTorchTrialCleanup,
  decodeTorchTrialHealthStatus,
  decodeTorchTrialStartupStatus,
  decodeTorchVerifiedPackage,
  decodeTorchVerifiedRuntime,
  decodeTrialTorchRuntimeOutcome,
  decodeTrialTorchRuntimeParams,
  decodeUnregisterLibraryVolumeOutcome,
  decodeUnserveModelParams,
  decodeUnserveModelResponse,
  decodeUpdateCheckResult,
  decodeUpdateInferenceSettingsOutcome,
  decodeUpdateInferenceSettingsParams,
  decodeUpdateModelNotesOutcome,
  decodeUpdateModelNotesParams,
  decodeUpdateStreamError,
  decodeUpsertRuntimeProfileParams,
  decodeValidateInstallationsOutcome,
  decodeValidateModelServingConfigParams,
  decodeVersionInfoOutcome,
  decodeVersionRepairOutcome,
  decodeVersionRepairPackage,
  decodeVersionRepairPlan,
  decodeVersionStatusOutcome,
  decodeVersionTagParams
};
