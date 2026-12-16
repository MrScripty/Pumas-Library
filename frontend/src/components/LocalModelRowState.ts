import type { ModelInfo, RelatedModelsState } from '../types/apps';

/**
 * How far a retained partial download got, as the backend reports it: a
 * percentage when the total is known, otherwise the bytes on disk, otherwise
 * nothing.
 */
export type PartialProgress =
  /** `belowOne`: some bytes are there, but fewer than rounds to 1%. */
  | { kind: 'percent'; percent: number; belowOne: boolean }
  | { kind: 'bytes'; bytes: number }
  | { kind: 'unknown' };

export interface LocalModelRowState {
  downloadError?: string;
  canPause: boolean;
  canRecoverPartial: boolean;
  /** The backend offers removal as the way out of an unresumable partial. */
  canRemovePartial: boolean;
  /** The backend offers checking again once the user fixes what it names. */
  canRetryRecovery: boolean;
  canResume: boolean;
  canShowRelated: boolean;
  hasRetainedProgressRing: boolean;
  isActiveDownload: boolean;
  isDownloading: boolean;
  isExpanded: boolean;
  isLinked: boolean;
  isPartialDownload: boolean;
  isPaused: boolean;
  isQueued: boolean;
  isRecoveringPartial: boolean;
  isStarred: boolean;
  partialError?: string;
  partialProgress: PartialProgress;
  /** The backend reports this retained partial download cannot be resumed. */
  recoveryUnavailable: boolean;
  relatedModels: RelatedModelsState['models'];
  relatedStatus: RelatedModelsState['status'];
  relatedState?: RelatedModelsState;
  ringDegrees: number;
  /**
   * Whether the download's total is known. Without it no percentage is
   * shown: the row reports the bytes downloaded and the speed instead.
   */
  hasKnownTotal: boolean;
}

/** A download's total is known when it is a positive byte count. */
export function hasKnownDownloadTotal(model: ModelInfo): boolean {
  return typeof model.downloadTotalBytes === 'number' && model.downloadTotalBytes > 0;
}

interface DownloadCapabilities {
  canPause: boolean;
  canResume: boolean;
  hasRetainedProgressRing: boolean;
  isActiveDownload: boolean;
  isPaused: boolean;
  isQueued: boolean;
  ringDegrees: number;
}

interface PartialDownloadState {
  canRecoverPartial: boolean;
  canRemovePartial: boolean;
  canRetryRecovery: boolean;
  isRecoveringPartial: boolean;
  partialError?: string;
  recoveryUnavailable: boolean;
}

function getRingDegrees(model: ModelInfo, isQueued: boolean): number {
  const maximumProgress = model.isPartialDownload ? 0.99 : 1;
  const progressValue = Math.min(maximumProgress, Math.max(0, model.downloadProgress ?? 0));
  const progressDegrees = Math.round(progressValue * 360);
  return isQueued ? 60 : Math.min(360, Math.max(0, progressDegrees));
}

function getPartialProgress(model: ModelInfo): PartialProgress {
  const fraction = model.downloadProgress;
  if (typeof fraction === 'number' && Number.isFinite(fraction)) {
    // A partial download never reads as complete.
    const percent = Math.min(99, Math.round(Math.max(0, fraction) * 100));
    return { kind: 'percent', percent, belowOne: percent === 0 && fraction > 0 };
  }
  const bytes = model.downloadedBytes;
  if (typeof bytes === 'number' && Number.isFinite(bytes) && bytes >= 0) {
    return { kind: 'bytes', bytes };
  }
  return { kind: 'unknown' };
}

function getDownloadCapabilities({
  canPauseDownload,
  canResumeDownload,
  isDownloading,
  model,
}: {
  canPauseDownload: boolean;
  canResumeDownload: boolean;
  isDownloading: boolean;
  model: ModelInfo;
}): DownloadCapabilities {
  const isQueued = model.downloadStatus === 'queued';
  const isPaused = model.downloadStatus === 'paused';
  const hasDownloadKey = Boolean(model.downloadKey ?? model.downloadRepoId);
  const hasRetainedProgressRing = !isDownloading && Boolean(model.isPartialDownload);

  return {
    canPause:
      isDownloading &&
      (model.downloadStatus === 'downloading' || model.downloadStatus === 'queued') &&
      canPauseDownload &&
      hasDownloadKey,
    canResume:
      isDownloading &&
      (isPaused || model.downloadStatus === 'error') &&
      canResumeDownload &&
      hasDownloadKey,
    hasRetainedProgressRing,
    isActiveDownload: ['queued', 'downloading', 'pausing', 'cancelling'].includes(model.downloadStatus ?? ''),
    isPaused,
    isQueued,
    ringDegrees: getRingDegrees(model, isQueued),
  };
}

function getPartialDownloadState({
  canRecoverDownload,
  downloadErrors,
  isDownloading,
  isPartialDownload,
  model,
  recoveringPartialModelIds,
}: {
  canRecoverDownload: boolean;
  downloadErrors?: Record<string, string>;
  isDownloading: boolean;
  isPartialDownload: boolean;
  model: ModelInfo;
  recoveringPartialModelIds?: Set<string>;
}): PartialDownloadState {
  const isCatalog = model.provenance === 'catalog';
  const hasRecovery = isCatalog && Boolean(model.recovery);
  const isRetainedPartial = !isDownloading && isPartialDownload;
  // The backend says why a partial download cannot be resumed and what can be
  // done instead. Rows without that current projection claim nothing.
  const unavailable = isCatalog && isRetainedPartial && !hasRecovery
    ? model.recoveryUnavailable
    : undefined;

  return {
    canRecoverPartial:
      isRetainedPartial &&
      canRecoverDownload &&
      hasRecovery,
    canRemovePartial: Boolean(unavailable?.actions.includes('remove')),
    canRetryRecovery: Boolean(unavailable?.actions.includes('retry')),
    isRecoveringPartial: Boolean(recoveringPartialModelIds?.has(model.id)),
    // The current backend reason outranks an earlier attempt's error: once a row
    // cannot be resumed there is no Resume to clear that error with.
    partialError: unavailable?.message ?? downloadErrors?.[model.id],
    recoveryUnavailable: unavailable !== undefined,
  };
}

export function getLocalModelRowState({
  downloadErrors,
  excludedModels,
  expandedRelated,
  model,
  recoveringPartialModelIds,
  relatedModelsById,
  starredModels,
  canPauseDownload,
  canRecoverDownload,
  canResumeDownload,
}: {
  downloadErrors?: Record<string, string>;
  excludedModels: Set<string>;
  expandedRelated: Set<string>;
  model: ModelInfo;
  recoveringPartialModelIds?: Set<string>;
  relatedModelsById: Record<string, RelatedModelsState>;
  starredModels: Set<string>;
  canPauseDownload: boolean;
  canRecoverDownload: boolean;
  canResumeDownload: boolean;
}): LocalModelRowState {
  const isPartialDownload = Boolean(model.isPartialDownload);
  const isDownloading = Boolean(model.isDownloading);
  const relatedState = relatedModelsById[model.id];
  const download = getDownloadCapabilities({
    canPauseDownload,
    canResumeDownload,
    isDownloading,
    model,
  });
  const partial = getPartialDownloadState({
    canRecoverDownload,
    downloadErrors,
    isDownloading,
    isPartialDownload,
    model,
    recoveringPartialModelIds,
  });

  return {
    downloadError: isDownloading && model.downloadKey
      ? downloadErrors?.[model.downloadKey]
      : undefined,
    canPause: download.canPause,
    canRecoverPartial: partial.canRecoverPartial,
    canRemovePartial: partial.canRemovePartial,
    canRetryRecovery: partial.canRetryRecovery,
    canResume: download.canResume,
    canShowRelated: Boolean(model.relatedAvailable) && !isDownloading && !isPartialDownload,
    hasRetainedProgressRing: download.hasRetainedProgressRing,
    isActiveDownload: download.isActiveDownload,
    isDownloading,
    isExpanded: expandedRelated.has(model.id),
    isLinked: model.provenance !== 'cached' && !excludedModels.has(model.id),
    isPartialDownload,
    isPaused: download.isPaused,
    isQueued: download.isQueued,
    isRecoveringPartial: partial.isRecoveringPartial,
    isStarred: model.provenance !== 'cached' && starredModels.has(model.id),
    partialError: partial.partialError,
    partialProgress: getPartialProgress(model),
    recoveryUnavailable: partial.recoveryUnavailable,
    relatedModels: relatedState?.models ?? [],
    relatedStatus: relatedState?.status ?? 'idle',
    relatedState,
    ringDegrees: download.ringDegrees,
    hasKnownTotal: hasKnownDownloadTotal(model),
  };
}
