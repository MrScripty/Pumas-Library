import type { BaseResponse } from './api-common';
import type {
  CatalogSearchOutcome,
  LibraryModelMetadataOutcome,
  LibraryStatusResponse as DesktopLibraryStatusResponse,
  NetworkStatusResponse as DesktopNetworkStatusResponse,
} from '@pumas/desktop-contract';
import type {
  BackgroundLookupState as BackgroundLookupStateWire,
  BackgroundLookupStatus as BackgroundLookupStatusWire,
  BundleFormat as BundleFormatWire,
  ExternalDiffusersImportParams,
  FileTypeValidationResponse as FileTypeValidationResponseWire,
  RecordedSourceLookup as RecordedSourceLookupWire,
  SourceImportStarted as SourceImportStartedWire,
  SourceLookupRecord as SourceLookupRecordWire,
  SourceLookupStatusOutcome,
  StartSourceImportParams,
} from '@pumas/desktop-contract';
import type { FileLinkCountOutcome, FilesWritableOutcome } from '@pumas/desktop-contract';

// ============================================================================
// Model Library Types (Phase 1A - Part 6)
// ============================================================================

/**
 * Match methods indicating how metadata was matched
 */
export type MatchMethod = 'hash' | 'filename_exact' | 'filename_fuzzy' | 'manual' | 'none';

/**
 * Import stages for progress tracking
 */
export type ImportStage = 'copying' | 'hashing' | 'writing_metadata' | 'indexing' | 'syncing' | 'complete';

/**
 * Security tier for pickle scanning
 */
export type SecurityTier = 'safe' | 'unknown' | 'pickle';

/**
 * Library status including indexing state
 */
export interface LibraryStatusResponse extends BaseResponse {
  indexing: boolean;
  deep_scan_in_progress: boolean;
  deep_scan_progress?: {
    current: number;
    total: number;
    stage: string;
  };
  model_count: number;
  last_scan?: string;
}

/**
 * HuggingFace metadata lookup result
 */
export interface HFMetadataLookupResponse extends BaseResponse {
  found: boolean;
  match_method?: MatchMethod;
  confidence?: number;
  metadata?: HFMetadataLookupResult;
  related_files?: Array<{
    filename: string;
    size_bytes: number;
    quant?: string;
  }>;
}

/**
 * Individual model import specification
 */
export interface ModelImportSpec {
  path: string;
  family: string;
  official_name: string;
  repo_id?: string;
  model_type?: string;
  subtype?: string;
  tags?: string[];
  security_acknowledged?: boolean;
}

export type ExternalDiffusersImportSpec = ExternalDiffusersImportParams;

/**
 * Individual model import result
 */
export interface ModelImportResult {
  path: string;
  success: boolean;
  model_id?: string;
  model_path?: string;
  error?: string;
  security_tier?: SecurityTier;
}

export type ImportPathClassificationKind =
  | 'single_file'
  | 'single_bundle'
  | 'single_model_directory'
  | 'multi_model_container'
  | 'ambiguous'
  | 'unsupported';

export type ImportPathCandidateKind =
  | 'file_model'
  | 'directory_model'
  | 'external_diffusers_bundle';

export interface ImportPathCandidate {
  path: string;
  kind: ImportPathCandidateKind;
  display_name: string;
  model_type?: string | null;
  bundle_format?: BundleFormat | null;
  pipeline_class?: string | null;
  component_manifest?: BundleComponentManifestEntry[] | null;
  reasons: string[];
}

export interface ImportPathClassification {
  path: string;
  kind: ImportPathClassificationKind;
  suggested_family?: string | null;
  suggested_official_name?: string | null;
  model_type?: string | null;
  bundle_format?: BundleFormat | null;
  pipeline_class?: string | null;
  component_manifest?: BundleComponentManifestEntry[] | null;
  reasons: string[];
  candidates: ImportPathCandidate[];
}

export type StorageKind = 'library_owned' | 'external_reference';

export type BundleFormat = BundleFormatWire;

export type ImportState = 'pending' | 'ready' | 'failed';

export type AssetValidationState = 'valid' | 'degraded' | 'invalid';

export interface AssetValidationError {
  code: string;
  message: string;
  path?: string | null;
}

export type BundleComponentState =
  | 'present'
  | 'missing'
  | 'unreadable'
  | 'path_escape';

export interface BundleComponentManifestEntry {
  name: string;
  relative_path: string;
  source_library?: string | null;
  class_name?: string | null;
  state: BundleComponentState;
}

export type LibraryEmbeddedMetadataResponse = NonNullable<LibraryModelMetadataOutcome['embedded_metadata']>;

export type LibraryModelMetadataResponse = LibraryModelMetadataOutcome;

export interface ModelExecutionDescriptor {
  execution_contract_version: number;
  model_id: string;
  entry_path: string;
  model_type: string;
  task_type_primary: string;
  recommended_backend?: string | null;
  runtime_engine_hints: string[];
  storage_kind: StorageKind;
  validation_state: AssetValidationState;
  dependency_resolution?: Record<string, unknown> | null;
}

/**
 * Batch import response
 */
export interface ImportBatchResponse extends BaseResponse {
  imported: number;
  failed: number;
  results: ModelImportResult[];
}

/**
 * Network status including circuit breaker state
 */
export type NetworkStatusResponse = DesktopNetworkStatusResponse;

/**
 * FTS5 search response for local model library
 */
export type FTSSearchResponse = CatalogSearchOutcome;

/**
 * File writability check response
 */
export interface FileWritableResponse extends BaseResponse {
  writable: boolean;
  reason?: string;
}

/**
 * File link count response (hard links to the file; 1 when unknown)
 */
export type FileLinkCountResponse = FileLinkCountOutcome;

/**
 * HuggingFace metadata lookup result (Phase 2 - Model Import)
 */
export interface HFMetadataLookupResult {
  repo_id: string;
  official_name: string;
  family: string;
  model_type?: string;
  subtype?: string;
  variant?: string;
  precision?: string;
  tags?: string[];
  base_model?: string;
  download_url?: string;
  description?: string;
  match_confidence?: number;
  match_method?: 'hash' | 'filename_exact' | 'filename_fuzzy';
  requires_confirmation?: boolean;
  hash_mismatch?: boolean;
  matched_filename?: string;
  pending_full_verification?: boolean;
  fast_hash?: string;
  expected_sha256?: string;
}

/**
 * Shard validation result
 */
export interface ShardValidation {
  complete: boolean;
  missing_shards: number[];
  total_expected: number;
  total_found: number;
  error?: string;
}

/**
 * Sharded set group info
 */
export interface ShardedSetGroup {
  files: string[];
  validation: ShardValidation;
}

/**
 * Detect sharded sets response
 */
export interface DetectShardedSetsResponse extends BaseResponse {
  groups: Record<string, ShardedSetGroup>;
}

/**
 * File type validation response
 */
export type FileTypeValidationResponse = FileTypeValidationResponseWire;

/**
 * Embedded metadata response (GGUF or safetensors)
 */
export interface EmbeddedMetadataResponse extends BaseResponse {
  file_type: 'gguf' | 'safetensors' | 'unsupported' | 'unknown';
  metadata: Record<string, unknown> | null;
}

/**
 * Library status response
 */
export type GetLibraryStatusResponse = DesktopLibraryStatusResponse;

/**
 * Check files writable response
 */
export type CheckFilesWritableResponse = FilesWritableOutcome;

// ============================================================================
// Import as download (backend-owned identification and planning)
// ============================================================================

export type SourceIdentificationStatus =
  | 'confirmed'
  | 'ambiguous'
  | 'needs_confirmation'
  | 'unidentified'
  | 'unavailable';

export type SourceMatchKind =
  | 'all_files_match'
  | 'truncated'
  | 'some_files_match'
  | 'name_only'
  | 'no_match'
  | 'unchecked';

export interface SourceFileMatch {
  local_path: string;
  repo_path: string;
  size: number;
  sha256: string;
  git_oid?: string | null;
}

export interface SourceCandidate {
  repo_id: string;
  revision?: string | null;
  origins: Array<'claimed' | 'embedded_repo_url' | 'embedded_base_model' | 'search'>;
  match_kind: SourceMatchKind;
  matched_files: SourceFileMatch[];
  truncated_files: Array<{
    local_path: string;
    repo_path: string;
    local_size: number;
    published_size: number;
  }>;
  unmatched_files: string[];
  requires_confirmation: boolean;
  reasons: string[];
}

export interface SourceIdentification {
  status: SourceIdentificationStatus;
  source?: SourceCandidate | null;
  candidates: SourceCandidate[];
  local_files: Array<{
    path: string;
    original_name: string;
    size: number;
    sha256?: string | null;
    weight: boolean;
  }>;
  embedded_metadata: Record<string, string>;
  reasons: string[];
}

export interface PlannedPackageFile {
  repo_path: string;
  size?: number | null;
  sha256?: string | null;
  state: 'local' | 'truncated' | 'missing';
  local_path?: string | null;
  /** How a local copy was verified: LFS SHA-256 or size and Git blob id. */
  verification?: 'lfs_sha256' | 'git_blob_oid' | null;
  /** Bytes on disk the import reuses (a truncated file's prefix). */
  reused_bytes?: number | null;
  /** Bytes the import fetches for this file (a truncated file's rest). */
  fetch_bytes?: number | null;
}

export interface ImportPackagePlan {
  repo_id: string;
  revision: string;
  requested_files: string[];
  model_id: string;
  selected_artifact_id: string;
  model_type: string;
  pipeline_tag?: string | null;
  destination: string;
  files: PlannedPackageFile[];
  missing_files: string[];
  missing_bytes?: number | null;
  existing_model_id?: string | null;
}

export interface ModelImportPlan {
  path: string;
  identification: SourceIdentification;
  package?: ImportPackagePlan | null;
  ingest: 'download' | 'copy';
  requires_fetch_consent: boolean;
  reasons: string[];
}

export interface PlanModelImportResponse extends BaseResponse {
  plans: ModelImportPlan[];
}

export type SourceImportRequest = StartSourceImportParams;

export type SourceImportStarted = SourceImportStartedWire;

export interface StartSourceImportResponse extends BaseResponse {
  import?: SourceImportStarted;
}

/** Persisted answer of a reverse source lookup on a library record. */
export type SourceLookupRecord = SourceLookupRecordWire;

export type BackgroundLookupState = BackgroundLookupStateWire;

/** Progress of the automatic background source lookup. */
export type BackgroundLookupStatus = BackgroundLookupStatusWire;

/** The lookup answer one library record holds, whoever recorded it. */
export type RecordedSourceLookup = RecordedSourceLookupWire;

export type SourceLookupStatusResponse = SourceLookupStatusOutcome;
