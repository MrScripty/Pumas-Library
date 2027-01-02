import type { DownloadLocationReport, DownloadResolutionRequest } from '@pumas/desktop-contract';
import type { RefetchModelMetadataOutcome } from '@pumas/desktop-contract';
import type { CardMediaSettingsOutcome, HfCacheSettingsOutcome } from '@pumas/desktop-contract';
import type { CheckLibraryVolumeOutcome, CheckUnfinishedChangeOutcome, ChooseLibraryVolumeRecordsOutcome, DismissFoundLibraryVolumeOutcome, ForgetLibraryVolumeOutcome, LibraryVolumesOutcome, OpenFoundLibraryVolumeOutcome, ModelMoveRequestOutcome, RegisterLibraryVolumeOutcome, UnregisterLibraryVolumeOutcome } from '@pumas/desktop-contract';
import type { S3TransferRetryParams, S3TransferRetryState, S3PersistedImportsWire, S3DiscoveryParams, S3AuthenticatedDiscoveryParams, S3DiscoveryOutcome } from '@pumas/desktop-contract';
import type { S3BundleImportParams, S3AuthenticatedBundleImportParams, S3BundleImportObservation, S3ImportParams, S3AuthenticatedImportParams, S3ImportOutcome, S3ImportCancelOutcome } from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';
import type { S3SourceConfig, S3SourceImportParams, S3SourceSecret, S3SourcesOutcome } from './api-s3-sources';
import type {
  CompanionBackfillReport,
  ModelDocumentsResponse,
  ModelPreparedFilesResponse,
  RemovePreparedFilesResponse,
} from './api-companion-files';
import type {
  DetectShardedSetsResponse,
  EmbeddedMetadataResponse,
  FileTypeValidationResponse,
  FTSSearchResponse,
  HFMetadataLookupResponse,
  ImportBatchResponse,
  ImportPathClassification,
  LibraryModelMetadataResponse,
  ModelImportSpec,
  PlanModelImportResponse,
  SourceLookupStatusResponse,
  SourceImportRequest,
  StartSourceImportResponse,
} from './api-import';
import type {
  GetHFDownloadDetailsResponse,
  GitHubTokenStatusResponse,
  HfAuthStatusResponse,
  InferenceParamSchema,
  InferenceSettingsResponse,
  ListModelDownloadsResponse,
  ModelDownloadResponse,
  ModelsResponse,
  RelatedModelsResponse,
  ResumePartialDownloadResponse,
  ScanSharedStorageResponse,
  HfSearchOptions,
  SearchHFModelsResponse,
  UpdateInferenceSettingsResponse,
  UpdateModelNotesResponse,
  SetModelCategoryResponse,
} from './api-models';
import type {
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
    hydrateLimit?: number,
    refresh?: boolean,
    options?: HfSearchOptions
  ): Promise<SearchHFModelsResponse>;
  /** How much card media each model may store. 0 bytes turns saving it off. */
  get_card_media_settings(): Promise<CardMediaSettingsOutcome>;
  set_card_media_settings(maxBytes: number, maxFiles: number): Promise<CardMediaSettingsOutcome>;
  get_hf_cache_settings(): Promise<HfCacheSettingsOutcome>;
  set_hf_cache_settings(maxBytes: number): Promise<HfCacheSettingsOutcome>;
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
    filenames?: string[] | null,
    volumeId?: string | null
  ): Promise<ModelDownloadResponse>;
  cancel_model_download(downloadId: string): Promise<BaseResponse>;
  pause_model_download(downloadId: string): Promise<BaseResponse>;
  resume_model_download(downloadId: string): Promise<BaseResponse>;
  list_model_downloads(): Promise<ListModelDownloadsResponse>;
  resume_partial_download(modelId: string, recoveryToken: string): Promise<ResumePartialDownloadResponse>;

  // HuggingFace Authentication
  set_hf_token(token: string): Promise<BaseResponse>;
  clear_hf_token(): Promise<BaseResponse>;
  get_hf_auth_status(): Promise<HfAuthStatusResponse>;

  // GitHub API token (raises the release-listing rate limit)
  set_github_token(token: string): Promise<BaseResponse>;
  clear_github_token(): Promise<BaseResponse>;
  get_github_token_status(): Promise<GitHubTokenStatusResponse>;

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

  /** The library's volumes, models whose files are on other volumes, and moves (ADR 0013). */
  list_library_volumes(): Promise<LibraryVolumesOutcome>;

  /** Register a directory on another filesystem as a library volume. */
  register_library_volume(
    path: string,
    label?: string | null,
    takeOver?: boolean
  ): Promise<RegisterLibraryVolumeOutcome>;

  /** Whether the volume in this folder can be opened by itself. Changes nothing. */
  check_library_volume(path: string): Promise<CheckLibraryVolumeOutcome>;

  /** Remove a volume registration; refused while a model uses it. */
  unregister_library_volume(volumeId: string): Promise<UnregisterLibraryVolumeOutcome>;

  /** Start moving a model's weights to a volume (`primary` for the primary volume). */
  move_model_to_volume(modelId: string, volumeId: string): Promise<ModelMoveRequestOutcome>;

  /** Cancel a running move before it switches. */
  cancel_model_move(modelId: string): Promise<ModelMoveRequestOutcome>;

  /**
   * Look at both places of a model in the report's `unfinished_changes`. It is
   * released when the model is whole in one of them and gone from the other.
   */
  check_unfinished_change(modelId: string): Promise<CheckUnfinishedChangeOutcome>;

  /**
   * Forget a volume whose drive is not coming back. Without the confirmation
   * of its reply nothing changes.
   */
  forget_library_volume(volumeId: string, confirmation?: string | null): Promise<ForgetLibraryVolumeOutcome>;

  /** Settle which records stay on a volume whose `changes_refused` says `records_diverged`. */
  choose_library_volume_records(
    volumeId: string,
    keep: 'volume' | 'library'
  ): Promise<ChooseLibraryVolumeRecordsOutcome>;

  /** Look at every connected drive again; `report.found_search` says how far it is. */
  find_library_volumes(): Promise<LibraryVolumesOutcome>;

  /** What a found drive holds. Nothing on the drive is changed (ADR 0019). */
  open_found_library_volume(foundId: string): Promise<OpenFoundLibraryVolumeOutcome>;

  /** Dismiss the offer of a found drive, or with `false` offer it again. */
  dismiss_found_library_volume(
    foundId: string,
    dismissed: boolean
  ): Promise<DismissFoundLibraryVolumeOutcome>;

  /**
   * Get metadata for a library model (both stored and embedded)
   */
  get_library_model_metadata(modelId: string): Promise<LibraryModelMetadataResponse>;


  /**
   * Resolve package facts for a model on demand.
   */
  resolve_model_package_facts(modelId: string): Promise<ResolvedModelPackageFacts>;





  /**
   * Refetch model metadata from HuggingFace
   */
  refetch_model_metadata_from_hf(modelId: string): Promise<RefetchModelMetadataOutcome>;

  /**
   * Read the model card, license documents and code stored with a model.
   */
  get_model_documents(modelId: string): Promise<ModelDocumentsResponse>;

  /**
   * The prepared copies runtimes keep of a model's files (such as Strata's),
   * with why each cannot be removed now, when it cannot.
   */
  get_model_prepared_files(modelId: string): Promise<ModelPreparedFilesResponse>;

  /**
   * Remove one set of a model's prepared files; the reply says why when it
   * was not removed. The next load prepares the files again.
   */
  remove_model_prepared_files(
    modelId: string,
    provider: string,
    setId: string
  ): Promise<RemovePreparedFilesResponse>;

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



}
