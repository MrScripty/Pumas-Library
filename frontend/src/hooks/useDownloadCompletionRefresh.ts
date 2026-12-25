import { useEffect, useRef } from 'react';
import type { DownloadStatus } from './modelDownloadState';
import { getLogger } from '../utils/logger';

const logger = getLogger('useDownloadCompletionRefresh');
const REFRESH_ON_DISAPPEAR_STATUSES = new Set(['queued', 'downloading', 'pausing']);

type UseDownloadCompletionRefreshOptions = {
  delayMs?: number;
  downloadStatusByRepo: Record<string, DownloadStatus>;
  onModelsImported?: () => void;
  /** Repositories whose download finished or left tracking, after the same delay. */
  onReposDownloaded?: (repoIds: string[]) => void;
};

export function useDownloadCompletionRefresh({
  delayMs = 1000,
  downloadStatusByRepo,
  onModelsImported,
  onReposDownloaded,
}: UseDownloadCompletionRefreshOptions) {
  const previousDownloadStatusRef = useRef<Record<string, { status: string; repoId?: string | undefined }>>({});
  const pendingRepoIdsRef = useRef<Set<string>>(new Set());
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    const previousStatuses = previousDownloadStatusRef.current;
    let shouldRefresh = false;

    for (const [downloadKey, status] of Object.entries(downloadStatusByRepo)) {
      if (
        status.status === 'completed'
        && previousStatuses[downloadKey]
        && previousStatuses[downloadKey].status !== 'completed'
      ) {
        shouldRefresh = true;
        if (status.repoId) pendingRepoIdsRef.current.add(status.repoId);
        logger.info('Download completed, will refresh model list', { downloadKey, repoId: status.repoId });
      }
    }

    for (const [downloadKey, previousStatus] of Object.entries(previousStatuses)) {
      if (
        !downloadStatusByRepo[downloadKey]
        && REFRESH_ON_DISAPPEAR_STATUSES.has(previousStatus.status)
      ) {
        shouldRefresh = true;
        if (previousStatus.repoId) pendingRepoIdsRef.current.add(previousStatus.repoId);
        logger.info('Download left tracked state, will refresh model list', {
          downloadKey,
          previousStatus: previousStatus.status,
        });
      }
    }

    previousDownloadStatusRef.current = Object.fromEntries(
      Object.entries(downloadStatusByRepo).map(([downloadKey, status]) => [
        downloadKey,
        { status: status.status, repoId: status.repoId },
      ])
    );

    if (shouldRefresh) {
      if (refreshTimerRef.current) {
        clearTimeout(refreshTimerRef.current);
      }
      refreshTimerRef.current = setTimeout(() => {
        refreshTimerRef.current = null;
        onModelsImported?.();
        const repoIds = [...pendingRepoIdsRef.current];
        pendingRepoIdsRef.current = new Set();
        if (repoIds.length > 0) onReposDownloaded?.(repoIds);
      }, delayMs);
    }
  }, [delayMs, downloadStatusByRepo, onModelsImported, onReposDownloaded]);

  useEffect(() => {
    return () => {
      if (refreshTimerRef.current) {
        clearTimeout(refreshTimerRef.current);
      }
    };
  }, []);
}
