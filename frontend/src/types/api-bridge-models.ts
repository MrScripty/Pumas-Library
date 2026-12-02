import type { DownloadLocationReport, DownloadResolutionRequest } from '@pumas/desktop-contract';
import type { S3TransferRetryParams, S3TransferRetryState, S3PersistedImportsWire, S3DiscoveryParams, S3AuthenticatedDiscoveryParams, S3DiscoveryOutcome } from '@pumas/desktop-contract';
import type { S3BundleImportParams, S3AuthenticatedBundleImportParams, S3BundleImportObservation, S3ImportParams, S3AuthenticatedImportParams, S3ImportOutcome, S3ImportCancelOutcome } from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';
import type { S3SourceConfig, S3SourceImportParams, S3SourceSecret, S3SourcesOutcome } from './api-s3-sources';
import type { CompanionBackfillReport, ModelDocumentsResponse } from './api-companion-files';
import type {
  CheckFilesWritableResponse,
  DetectShardedSetsResponse,
  EmbeddedMetadataResponse,
  ExternalDiffusersImportSpec,
  FileLinkCountResponse,
  FileTypeValidationResponse,
  FTSSearchResponse,
  GetLibraryStatusResponse,
  HFMetadataLookupResponse,
  ImportBatchResponse,
  ImportPathClassification,
  LibraryModelMetadataResponse,
  ModelExecutionDescriptor,
  ModelImportResult,
  ModelImportSpec,
  NetworkStatusResponse,
  PlanModelImportResponse,
  SourceLookupStatusResponse,
  SourceImportRequest,
  StartSourceImportResponse,
} from './api-import';
import type {
  GetHFDownloadDetailsResponse,
  HfAuthStatusResponse,
  InferenceParamSchema,
  InferenceSettingsResponse,
  ListModelDownloadsResponse,
  ModelDownloadResponse,
  ModelDownloadStatusResponse,
  ModelsResponse,
  RelatedModelsResponse,
  ResumePartialDownloadResponse,
  ScanSharedStorageResponse,
  SearchHFModelsResponse,
  UpdateInferenceSettingsResponse,
  UpdateModelNotesResponse,
  SetModelCategoryResponse,
} from './api-models';
import type {
  ModelLibraryUpdateFeed,
  ModelPackageFactsSummaryResult,
  ModelPackageFactsSummarySnapshot,
  PumasModelRef,
  ResolvedModelPackageFacts,
} from './api-package-facts';

export interface DesktopBridgeModelAPI {
  inspect_retained_download(downloadId:string):Promise<DownloadLocationReport>;
  resolve_retained_download(request:DownloadResolutionRequest):Promise<DownloadLocationReport>;
  get_s3_transfer_retry(operationId?: string): Promise<S3TransferRetryState>;
  retry_s3_model_transfer(request: S3TransferRetryParams): Promise<S3ImportOutcome>;
  inspect_persisted_s3_imports(): Promise<S3PersistedImportsWire>;
  start_s3_prefix_discovery(request: S3DiscoveryParams): Promise<S3DiscoveryOutcome>;
  start_authenticated_s3_prefix_discovery(request: S3AuthenticatedDiscoveryParams): Promise<S3DiscoveryOutcome>;
  get_s3_prefix_discovery(operationId?: string): Promise<S3DiscoveryOutcome>;
  cancel_s3_prefix_discovery(operationId: string): Promise<S3DiscoveryOutcome>;
  start_s3_model_bundle_import(request: S3BundleImportParams): Promise<S3ImportOutcome>;
  start_authenticated_s3_model_bundle_import(request: S3AuthenticatedBundleImportParams): Promise<S3ImportOutcome>;
  get_s3_model_bundle_import(operationId?: string): Promise<S3BundleImportObservation>;
  start_authenticated_s3_model_import(request: S3AuthenticatedImportParams): Promise<S3ImportOutcome>;
  start_s3_model_import(request: S3ImportParams): Promise<S3ImportOutcome>;
  get_s3_model_import(operationId?: string): Promise<S3ImportOutcome>;
  cancel_s3_model_import(operationId: string): Promise<S3ImportCancelOutcome>;
  list_s3_sources(): Promise<S3SourcesOutcome>;
  create_s3_source(config: S3SourceConfig, credentials?: S3SourceSecret | null): Promise<S3SourcesOutcome>;
  update_s3_source(id: string, config: S3SourceConfig, credentials?: S3SourceSecret | null): Promise<S3SourcesOutcome>;
  delete_s3_source(id: string): Promise<S3SourcesOutcome>;
  start_s3_source_import(request: S3SourceImportParams): Promise<S3ImportOutcome>;
  // ========================================
  // Model Management
  // ========================================
  get_models(): Promise<ModelsResponse>;
  scan_shared_storage(): Promise<ScanSharedStorageResponse>;
  search_hf_models(
    query: string,
    kind?: string | null,
    limit?: number,
    hydrateLimit?: number
  ): Promise<SearchHFModelsResponse>;
  get_hf_download_details(
    repoId: string,
    quants?: string[] | null
  ): Promise<GetHFDownloadDetailsResponse>;
  get_related_models(modelId: string, limit?: number): Promise<RelatedModelsResponse>;
  start_model_download_from_hf(
    repoId: string,
    family: string,
    officialName: string,
    modelType?: string | null,
    pipelineTag?: string | null,
    releaseDate?: string | null,
    downloadUrl?: string | null,
    quant?: string | null,
    filenames?: string[] | null
  ): Promise<ModelDownloadResponse>;
  download_model_from_hf(
    repoId: string,
    family: string,
    officialName: string,
    modelType?: string | null,
    pipelineTag?: string | null,
    releaseDate?: string | null,
    downloadUrl?: string | null,
    quant?: string | null,
    filenames?: string[] | null
  ): Promise<ModelDownloadResponse>;
  get_model_download_status(downloadId: string): Promise<ModelDownloadStatusResponse>;
  cancel_model_download(downloadId: string): Promise<BaseResponse>;
  pause_model_download(downloadId: string): Promise<BaseResponse>;
  resume_model_download(downloadId: string): Promise<BaseResponse>;
  list_model_downloads(): Promise<ListModelDownloadsResponse>;
  resume_partial_download(modelId: string, recoveryToken: string): Promise<ResumePartialDownloadResponse>;

  // HuggingFace Authentication
  set_hf_token(token: string): Promise<BaseResponse>;
  clear_hf_token(): Promise<BaseResponse>;
  get_hf_auth_status(): Promise<HfAuthStatusResponse>;

  // Inference Settings
  /**
   * Get inference settings schema for a model.
   * Returns persisted settings, or lazy defaults based on model type/format.
   */
  get_inference_settings(modelId: string): Promise<InferenceSettingsResponse>;

  /**
   * Update (replace) inference settings schema for a model.
   * Pass an empty array to clear and revert to lazy defaults.
   */
  update_inference_settings(
    modelId: string,
    inferenceSettings: InferenceParamSchema[]
  ): Promise<UpdateInferenceSettingsResponse>;

  /**
   * Update user-authored markdown notes for a model.
   */
  update_model_notes(
    modelId: string,
    notes?: string | null
  ): Promise<UpdateModelNotesResponse>;

  /**
   * Choose a model's category; `null` clears the choice and re-detects it.
   * The model keeps its folder and ID.
   */
  set_model_category(
    modelId: string,
    category: string | null
  ): Promise<SetModelCategoryResponse>;

  /**
   * Get metadata for a library model (both stored and embedded)
   */
  get_library_model_metadata(modelId: string): Promise<LibraryModelMetadataResponse>;

  /**
   * Resolve a runtime execution descriptor for a model.
   */
  resolve_model_execution_descriptor(modelId: string): Promise<ModelExecutionDescriptor>;

  /**
   * Resolve package facts for a model on demand.
   */
  resolve_model_package_facts(modelId: string): Promise<ResolvedModelPackageFacts>;

  /**
   * List model-library updates after an optional producer cursor.
   */
  list_model_library_updates_since(
    cursor?: string | null,
    limit?: number
  ): Promise<ModelLibraryUpdateFeed>;

  /**
   * Resolve a compact package-facts summary for a single model.
   */
  resolve_model_package_facts_summary(modelId: string): Promise<ModelPackageFactsSummaryResult>;

  /**
   * Return a bounded startup snapshot of cached package-facts summaries.
   */
  model_package_facts_summary_snapshot(
    limit?: number,
    offset?: number
  ): Promise<ModelPackageFactsSummarySnapshot>;

  /**
   * Resolve a canonical model id or legacy local path into a Pumas model ref.
   */
  resolve_pumas_model_ref(input: string): Promise<PumasModelRef>;

  /**
   * Refetch model metadata from HuggingFace
   */
  refetch_model_metadata_from_hf(modelId: string): Promise<{
    success: boolean;
    model_id: string;
    metadata: Record<string, unknown> | null;
    error?: string;
  }>;

  /**
   * Read the model card, license documents and code stored with a model.
   */
  get_model_documents(modelId: string): Promise<ModelDocumentsResponse>;

  /**
   * Fetch the card, license, code and metadata files a model is missing, at
   * its recorded revision. A dry run reports the plan without fetching.
   */
  backfill_model_companion_files(modelId: string, dryRun: boolean): Promise<CompanionBackfillReport>;

  /**
   * Backfill every library model in turn.
   */
  backfill_library_companion_files(dryRun: boolean): Promise<CompanionBackfillReport>;

  // ========================================
  // Model Library Import (Phase 1A - Part 6)
  // ========================================
  /**
   * Search local model library using FTS5 full-text search
   */
  search_models_fts(
    query: string,
    limit?: number,
    offset?: number
  ): Promise<FTSSearchResponse>;

  /**
   * Import multiple models in a batch operation
   */
  import_batch(importSpecs: ModelImportSpec[]): Promise<ImportBatchResponse>;

  /**
   * Register an external diffusers directory without copying its contents.
   */
  import_external_diffusers_directory(
    spec: ExternalDiffusersImportSpec
  ): Promise<ModelImportResult>;

  /**
   * Classify proposed import paths before any persistence side effects occur.
   */
  classify_model_import_paths(paths: string[]): Promise<ImportPathClassification[]>;

  /**
   * Identify where local files came from and plan their import as the
   * download of that source. Read-only.
   */
  plan_model_import(
    items: Array<{ path: string; repo_id?: string | null; paths?: string[] }>
  ): Promise<PlanModelImportResponse>;

  /**
   * Ingest a local path through the download of its confirmed source.
   */
  start_source_import(request: SourceImportRequest): Promise<StartSourceImportResponse>;

  /**
   * Progress of the automatic background source lookup.
   */
  get_source_lookup_status(): Promise<SourceLookupStatusResponse>;

  /**
   * Re-identify records from their recorded bytes. `dryRun` writes nothing;
   * `claims` maps a model ID to the repository the user chose for it.
   * The reply stays unknown until decoded.
   */
  reidentify_imported_models(
    modelIds: string[] | null,
    dryRun: boolean,
    claims?: Record<string, string>
  ): Promise<unknown>;

  /**
   * Get network status including circuit breaker state
   */
  get_network_status(): Promise<NetworkStatusResponse>;

  // ========================================
  // Model Import (Phase 2)
  // ========================================
  /**
   * Look up HuggingFace metadata for a file using hybrid filename + hash matching
   */
  lookup_hf_metadata_for_file(
    filename: string,
    filePath?: string | null
  ): Promise<HFMetadataLookupResponse>;

  /**
   * Look up HuggingFace metadata for a diffusers bundle directory.
   */
  lookup_hf_metadata_for_bundle_directory(
    directoryPath: string
  ): Promise<HFMetadataLookupResponse>;

  /**
   * Detect and group sharded model files
   */
  detect_sharded_sets(filePaths: string[]): Promise<DetectShardedSetsResponse>;

  /**
   * Validate file type using magic bytes
   */
  validate_file_type(filePath: string): Promise<FileTypeValidationResponse>;

  /**
   * Get embedded metadata from a model file (GGUF or safetensors)
   */
  get_embedded_metadata(filePath: string): Promise<EmbeddedMetadataResponse>;

  /**
   * Get current library status including indexing state
   */
  get_library_status(): Promise<GetLibraryStatusResponse>;

  /**
   * Get number of hard links for a file (NTFS detection)
   */
  get_file_link_count(filePath: string): Promise<FileLinkCountResponse>;

  /**
   * Check if files can be safely deleted
   */
  check_files_writable(filePaths: string[]): Promise<CheckFilesWritableResponse>;
}
