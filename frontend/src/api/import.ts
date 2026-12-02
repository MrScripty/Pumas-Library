import type { S3TransferRetryParams, S3TransferRetryState, S3PersistedImportsWire, S3DiscoveryParams, S3AuthenticatedDiscoveryParams, S3DiscoveryOutcome } from '@pumas/desktop-contract';
/**
 * Model Import API
 *
 * Handles model import operations including batch import,
 * FTS5 search, network status monitoring, and HuggingFace metadata lookup.
 */

import type { S3BundleImportParams, S3AuthenticatedBundleImportParams, S3BundleImportObservation, S3ImportParams, S3AuthenticatedImportParams, S3ImportOutcome, S3ImportCancelOutcome } from '@pumas/desktop-contract';
import { api, isAPIAvailable } from './adapter';
import { APIError } from '../errors';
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
  ImportPathClassification,
  ImportBatchResponse,
  ModelImportResult,
  ModelImportPlan,
  ModelImportSpec,
  NetworkStatusResponse,
  SourceImportRequest,
  StartSourceImportResponse,
} from '../types/api';

class ImportAPI {
  async getS3TransferRetry(operationId?: string): Promise<S3TransferRetryState> { return this.getAPI().get_s3_transfer_retry(operationId); }
  async retryS3ModelTransfer(request: S3TransferRetryParams): Promise<S3ImportOutcome> { return this.getAPI().retry_s3_model_transfer(request); }
  async inspectPersistedS3Imports(): Promise<S3PersistedImportsWire> { return this.getAPI().inspect_persisted_s3_imports(); }
  async startS3PrefixDiscovery(request: S3DiscoveryParams): Promise<S3DiscoveryOutcome> { return this.getAPI().start_s3_prefix_discovery(request); }
  async startAuthenticatedS3PrefixDiscovery(request: S3AuthenticatedDiscoveryParams): Promise<S3DiscoveryOutcome> { return this.getAPI().start_authenticated_s3_prefix_discovery(request); }
  async getS3PrefixDiscovery(operationId?: string): Promise<S3DiscoveryOutcome> { return this.getAPI().get_s3_prefix_discovery(operationId); }
  async cancelS3PrefixDiscovery(operationId: string): Promise<S3DiscoveryOutcome> { return this.getAPI().cancel_s3_prefix_discovery(operationId); }

  async startS3ModelBundleImport(request: S3BundleImportParams): Promise<S3ImportOutcome> {
    return this.getAPI().start_s3_model_bundle_import(request);
  }
  async startAuthenticatedS3ModelBundleImport(request: S3AuthenticatedBundleImportParams): Promise<S3ImportOutcome> {
    return this.getAPI().start_authenticated_s3_model_bundle_import(request);
  }
  async getS3ModelBundleImport(operationId?: string): Promise<S3BundleImportObservation> {
    return this.getAPI().get_s3_model_bundle_import(operationId);
  }
  async startAuthenticatedS3ModelImport(request: S3AuthenticatedImportParams): Promise<S3ImportOutcome> {
    return this.getAPI().start_authenticated_s3_model_import(request);
  }
  async startS3ModelImport(request: S3ImportParams): Promise<S3ImportOutcome> {
    return this.getAPI().start_s3_model_import(request);
  }
  async getS3ModelImport(operationId?: string): Promise<S3ImportOutcome> {
    return this.getAPI().get_s3_model_import(operationId);
  }
  async cancelS3ModelImport(operationId: string): Promise<S3ImportCancelOutcome> {
    return this.getAPI().cancel_s3_model_import(operationId);
  }

  private getAPI() {
    if (!isAPIAvailable()) {
      throw new APIError('API not available');
    }
    return api;
  }

  /**
   * Search local model library using FTS5 full-text search.
   * Provides fast sub-20ms queries for large libraries.
   */
  async searchModelsFTS(
    query: string,
    limit = 100,
    offset = 0
  ): Promise<FTSSearchResponse> {
    const api = this.getAPI();
    return await api.search_models_fts(query, limit, offset);
  }

  /**
   * Import multiple models in a batch operation.
   * Supports drag-and-drop import of multiple files.
   */
  async importBatch(specs: ModelImportSpec[]): Promise<ImportBatchResponse> {
    const api = this.getAPI();
    return await api.import_batch(specs);
  }

  /**
   * Register an external diffusers bundle without copying its contents.
   */
  async importExternalDiffusersDirectory(
    spec: ExternalDiffusersImportSpec
  ): Promise<ModelImportResult> {
    const api = this.getAPI();
    return await api.import_external_diffusers_directory(spec);
  }

  /**
   * Classify import paths before any import-side effects occur.
   */
  async classifyImportPaths(paths: string[]): Promise<ImportPathClassification[]> {
    const api = this.getAPI();
    return await api.classify_model_import_paths(paths);
  }

  /**
   * Identify where a local path came from and plan its import as the
   * download of that source. The backend owns all matching.
   */
  async planModelImport(path: string, paths: string[] = []): Promise<ModelImportPlan | null> {
    const api = this.getAPI();
    const response = await api.plan_model_import([{ path, paths }]);
    return response.plans[0] ?? null;
  }

  /**
   * Import a local path through the download of its confirmed source.
   */
  async startSourceImport(request: SourceImportRequest): Promise<StartSourceImportResponse> {
    const api = this.getAPI();
    return await api.start_source_import(request);
  }

  /**
   * Get network status including circuit breaker state.
   * Used to display offline indicators in the UI.
   */
  async getNetworkStatus(): Promise<NetworkStatusResponse> {
    const api = this.getAPI();
    return await api.get_network_status();
  }

  /**
   * Look up HuggingFace metadata for a file using hybrid filename + hash matching.
   * Returns match confidence and requires_confirmation flag for fuzzy matches.
   */
  async lookupHFMetadata(
    filename: string,
    filePath?: string | null
  ): Promise<HFMetadataLookupResponse> {
    const api = this.getAPI();
    return await api.lookup_hf_metadata_for_file(filename, filePath);
  }

  /**
   * Look up HuggingFace metadata for a diffusers bundle directory.
   */
  async lookupHFMetadataForBundleDirectory(
    directoryPath: string
  ): Promise<HFMetadataLookupResponse> {
    const api = this.getAPI();
    return await api.lookup_hf_metadata_for_bundle_directory(directoryPath);
  }

  /**
   * Detect and group sharded model files.
   * Identifies patterns like model-00001-of-00005.safetensors and validates completeness.
   */
  async detectShardedSets(filePaths: string[]): Promise<DetectShardedSetsResponse> {
    const api = this.getAPI();
    return await api.detect_sharded_sets(filePaths);
  }

  /**
   * Validate file type using magic bytes.
   * Prevents importing .txt/.html files masquerading as models.
   */
  async validateFileType(filePath: string): Promise<FileTypeValidationResponse> {
    const api = this.getAPI();
    return await api.validate_file_type(filePath);
  }

  /**
   * Get current library status including indexing state.
   */
  async getLibraryStatus(): Promise<GetLibraryStatusResponse> {
    const api = this.getAPI();
    return await api.get_library_status();
  }

  /**
   * Get number of hard links for a file.
   * Used to warn users about hard-linked files on NTFS.
   */
  async getFileLinkCount(filePath: string): Promise<FileLinkCountResponse> {
    const api = this.getAPI();
    return await api.get_file_link_count(filePath);
  }

  /**
   * Check if files can be safely deleted.
   * Returns writability status for each file.
   */
  async checkFilesWritable(filePaths: string[]): Promise<CheckFilesWritableResponse> {
    const api = this.getAPI();
    return await api.check_files_writable(filePaths);
  }

  /**
   * Get embedded metadata from a model file (GGUF or safetensors).
   * For GGUF files, extracts all metadata fields from the header.
   * For safetensors files, extracts the __metadata__ JSON header.
   */
  async getEmbeddedMetadata(filePath: string): Promise<EmbeddedMetadataResponse> {
    const api = this.getAPI();
    return await api.get_embedded_metadata(filePath);
  }
}

export const importAPI = new ImportAPI();
