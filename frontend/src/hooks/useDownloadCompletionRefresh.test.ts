import { renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DownloadStatus } from './modelDownloadState';
import { useDownloadCompletionRefresh } from './useDownloadCompletionRefresh';

function downloadStatus(status: DownloadStatus['status']): DownloadStatus {
  return {
    downloadId: 'download-1',
    status,
    progress: status === 'completed' ? 1 : 0.5,
  };
}

describe('useDownloadCompletionRefresh', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
  });

  it('refreshes models after a tracked download completes', () => {
    const onModelsImported = vi.fn();
    const { rerender } = renderHook(
      ({ statuses }) => useDownloadCompletionRefresh({
        delayMs: 100,
        downloadStatusByRepo: statuses,
        onModelsImported,
      }),
      { initialProps: { statuses: { 'org/model': downloadStatus('downloading') } } }
    );

    rerender({ statuses: { 'org/model': downloadStatus('completed') } });

    expect(onModelsImported).not.toHaveBeenCalled();
    vi.advanceTimersByTime(100);

    expect(onModelsImported).toHaveBeenCalledTimes(1);
  });

  it('names the repositories whose downloads finished or left tracking', () => {
    const onReposDownloaded = vi.fn();
    const tracked = (status: DownloadStatus['status'], repoId: string): DownloadStatus => ({
      ...downloadStatus(status), repoId,
    });
    const initial: Record<string, DownloadStatus> = {
      a: tracked('downloading', 'org/a'),
      b: tracked('queued', 'org/b'),
      c: tracked('downloading', 'org/c'),
    };
    const { rerender } = renderHook(
      ({ statuses }) => useDownloadCompletionRefresh({ delayMs: 100, downloadStatusByRepo: statuses, onReposDownloaded }),
      { initialProps: { statuses: initial } }
    );
    rerender({ statuses: { a: tracked('completed', 'org/a'), c: tracked('downloading', 'org/c') } });
    vi.advanceTimersByTime(100);
    expect(onReposDownloaded).toHaveBeenCalledTimes(1);
    expect(onReposDownloaded).toHaveBeenCalledWith(['org/a', 'org/b']);
  });

  it('waits for backend completion after transfer progress reaches 100 percent', () => {
    const onModelsImported = vi.fn();
    const { rerender } = renderHook(
      ({ statuses }) => useDownloadCompletionRefresh({
        delayMs: 100,
        downloadStatusByRepo: statuses,
        onModelsImported,
      }),
      { initialProps: { statuses: { 'org/model': downloadStatus('downloading') } } }
    );

    const transferFinished: DownloadStatus = {
      ...downloadStatus('downloading'), progress: 100, downloadedBytes: 10, totalBytes: 10,
    };
    rerender({ statuses: { 'org/model': transferFinished } });
    vi.advanceTimersByTime(1000);
    expect(onModelsImported).not.toHaveBeenCalled();

    rerender({ statuses: { 'org/model': { ...transferFinished, status: 'completed' } } });
    expect(onModelsImported).not.toHaveBeenCalled();
    vi.advanceTimersByTime(100);
    expect(onModelsImported).toHaveBeenCalledTimes(1);
  });

  it('refreshes models when a queued or downloading entry disappears', () => {
    const onModelsImported = vi.fn();
    const { rerender } = renderHook(
      ({ statuses }) => useDownloadCompletionRefresh({
        delayMs: 100,
        downloadStatusByRepo: statuses,
        onModelsImported,
      }),
      {
        initialProps: {
          // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- widens the inferred type that later updates rely on
          statuses: { 'org/model': downloadStatus('queued') } as Record<string, DownloadStatus>,
        },
      }
    );

    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- widens the inferred type that later updates rely on
    rerender({ statuses: {} as Record<string, DownloadStatus> });
    vi.advanceTimersByTime(100);

    expect(onModelsImported).toHaveBeenCalledTimes(1);
  });

  it('does not refresh for an initially completed download', () => {
    const onModelsImported = vi.fn();
    renderHook(() => useDownloadCompletionRefresh({
      delayMs: 100,
      downloadStatusByRepo: { 'org/model': downloadStatus('completed') },
      onModelsImported,
    }));

    vi.advanceTimersByTime(100);

    expect(onModelsImported).not.toHaveBeenCalled();
  });

  it('clears a pending refresh timer on unmount', () => {
    const onModelsImported = vi.fn();
    const { rerender, unmount } = renderHook(
      ({ statuses }) => useDownloadCompletionRefresh({
        delayMs: 100,
        downloadStatusByRepo: statuses,
        onModelsImported,
      }),
      { initialProps: { statuses: { 'org/model': downloadStatus('downloading') } } }
    );

    rerender({ statuses: { 'org/model': downloadStatus('completed') } });
    unmount();
    vi.advanceTimersByTime(100);

    expect(onModelsImported).not.toHaveBeenCalled();
  });
});
