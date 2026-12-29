import type { LucideIcon } from 'lucide-react';
import type { CatalogRecoveryIdentity, CatalogRecoveryUnavailable } from '@pumas/desktop-contract';
import type { ModelServeError } from './api-serving';
import type { RuntimeProviderId } from './api-runtime-profiles';

export type AppStatus = 'idle' | 'running' | 'installing' | 'error';
export type AppIconState = 'running' | 'offline' | 'uninstalled' | 'error' | 'starting' | 'stopping';

export interface AppConfig {
  id: string;
  name: string;
  displayName: string;
  icon: LucideIcon;
  status: AppStatus;
  iconState: AppIconState;
  installPath?: string;
  version?: string;
  description?: string;
  connectionUrl?: string;
  starred?: boolean;
  linked?: boolean;
  ramUsage?: number;      // RAM usage percentage (0-100)
  gpuUsage?: number;      // GPU usage percentage (0-100), derived from GPU memory
}

export interface ModelInfo {
  /** Cached rows are display-only and cannot authorize model actions. */
  provenance?: 'catalog' | 'cached' | 'activity';
  recovery?: CatalogRecoveryIdentity;
  /** Why a partial download cannot be resumed, and what can be done instead. */
  recoveryUnavailable?: CatalogRecoveryUnavailable;
  id: string;
  name: string;
  /** What the model is used for; see utils/modelCategories. */
  category: string;
  /** Input kinds the model accepts (text, image, audio, video, ...). */
  inputModalities?: readonly string[];
  /** Output kinds the model produces (text, image, video, embedding, decision, ...). */
  outputModalities?: readonly string[];
  /** A LoRA/PEFT adapter for another model, not usable on its own. */
  adapter?: boolean;
  path?: string;
  modelDir?: string;
  format?: string;
  quant?: string;
  size?: number;
  date?: string;
  starred?: boolean;
  linkedApps?: string[]; // App IDs this model is linked to
  relatedAvailable?: boolean;
  /** Why the model's files are not in the library; absent while they are. */
  filesMissing?: string;
  isPartialDownload?: boolean;
  isDownloading?: boolean;
  downloadProgress?: number;
  downloadStatus?: 'queued' | 'downloading' | 'pausing' | 'paused' | 'cancelling' | 'error';
  downloadKey?: string;
  downloadLibraryModelId?: string | null;
  downloadRepoId?: string;
  downloadSelectedArtifactId?: string | null;
  downloadArtifactId?: string | null;
  downloadTotalBytes?: number;
  /** Bytes already transferred, known even when the total is not. */
  downloadedBytes?: number;
  /** Current transfer speed in bytes per second. */
  downloadSpeed?: number;
  /** Non-fatal events the download reported, such as a file fetched whole. */
  downloadNotices?: string[];
  /** Why the download waits for the drive it goes to. */
  downloadWaitingForVolume?: string;
  wasDequantized?: boolean;
  convertedFrom?: string;
  repoId?: string;
  selectedArtifactId?: string | null;
  selectedArtifactFiles?: string[];
  selectedArtifactQuant?: string | null;
  hasDependencies?: boolean;
  dependencyCount?: number;
  hasIntegrityIssue?: boolean;
  integrityIssueMessage?: string;
  /** Format used for conversion actions when supported. */
  primaryFormat?: 'gguf' | 'safetensors' | 'onnx';
}

export interface ModelCategory {
  category: string;
  models: ModelInfo[];
}

export type RemoteSearchSource = 'huggingface' | 'cached';

/** Which local store an offline record came from. */
export type CachedDiscoverySource = 'anonymous-hf-detail-cache' | 'authenticated-hf-detail-cache' | 'hf-search-cache' | 'hf-file-tree-cache';
/** Access the record reported when it was observed; older search rows and file lists do not record it. */
export type CachedDiscoveryVisibility = 'public-ungated' | 'gated' | 'private' | 'unknown';
/** Whether the request that learned the record carried the user's Hugging Face token. */
export type CachedDiscoverySeenWith = 'anonymous' | 'token';

export interface CachedDiscoveryPresentation {
  source: CachedDiscoverySource;
  /** `null` when the record predates tagging. */
  seenWith: CachedDiscoverySeenWith | null;
  visibilityObserved: CachedDiscoveryVisibility;
  sourceUrl: string;
  observedAt: string;
  freshness: 'fresh' | 'stale';
  freshUntil: string | null;
  revisionObserved: string | null;
}

/** One engine's answer for a search result, owned by the backend's engine match. */
export interface RuntimeProviderMatch {
  provider: RuntimeProviderId;
  display_name: string;
  runnable: boolean;
  refusal?: ModelServeError | null;
}

export interface ModelServingTask {
  state: 'known' | 'unserved' | 'unknown';
  tasks: string[];
  category: string;
  declared_task?: string | null;
  reason: string;
}

export interface RemoteModelInfo {
  repoId: string;
  name: string;
  developer: string;
  kind: string;
  formats: string[];
  quants: string[];
  downloadOptions?: Array<{
    quant: string;
    selectedArtifactId?: string | null;
    artifactId?: string | null;
    sizeBytes?: number | null;
    /** Card, license, code and metadata files that download with this option. */
    companionSizeBytes?: number | null;
    fileGroup?: {
      filenames: string[];
      shardCount: number;
      label: string;
    } | null;
    /** Library models that already hold this choice; absent when the library was not checked. */
    libraryModelIds?: readonly string[] | null;
  }>;
  url: string;
  releaseDate?: string;
  downloads?: number | null;
  totalSizeBytes?: number | null;
  quantSizes?: Record<string, number>;
  /** Deprecated: a fixed format-to-engine table; read `runtimeProviders`. */
  compatibleEngines?: string[];
  /** Every registered engine's backend answer for this repository: its task and formats. */
  runtimeProviders?: RuntimeProviderMatch[];
  /** The task the engines were matched on; absent when the result was not matched. */
  servingTask?: ModelServingTask | null;
  modelCard?: Record<string, unknown> | null;
  /** When HuggingFace was observed (RFC 3339): the original search time for a cached result. */
  observedAt?: string;
  /** True when the result came from the local search cache rather than a live fetch. */
  cached?: boolean;
  /** How a cached result was seen; `token` can be a private or gated repository. */
  seenWith?: 'anonymous' | 'token';
  /** Consumer-owned presentation, populated only for an explicit cached search. */
  cachedDiscovery?: CachedDiscoveryPresentation | null;
}

export type RelatedModelsStatus = 'idle' | 'loading' | 'loaded' | 'error';

export interface RelatedModelsState {
  status: RelatedModelsStatus;
  models: RemoteModelInfo[];
  error?: string;
}

// The backend's resource sample, generated from its declaration.
export type { SystemResources } from './api-system';
