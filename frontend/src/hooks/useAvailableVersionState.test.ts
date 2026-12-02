import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const {
  getAvailableVersionsMock,
  getGithubCacheStatusMock,
  isApiAvailableMock,
  resetBackgroundFetchFlagMock,
  shouldUpdateUiFromBackgroundFetchMock,
} = vi.hoisted(() => ({
  getAvailableVersionsMock: vi.fn(),
  getGithubCacheStatusMock: vi.fn(),
  isApiAvailableMock: vi.fn<() => boolean>(),
  resetBackgroundFetchFlagMock: vi.fn(),
  shouldUpdateUiFromBackgroundFetchMock: vi.fn(),
}));

vi.mock('../api/adapter', () => ({
  api: {
    get_available_versions: getAvailableVersionsMock,
    get_github_cache_status: getGithubCacheStatusMock,
    reset_background_fetch_flag: resetBackgroundFetchFlagMock,
    should_update_ui_from_background_fetch: shouldUpdateUiFromBackgroundFetchMock,
  },
  isAPIAvailable: isApiAvailableMock,
}));

import { useAvailableVersionState } from './useAvailableVersionState';

describe('useAvailableVersionState', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    isApiAvailableMock.mockReturnValue(true);
    getAvailableVersionsMock.mockResolvedValue({
      success: true,
      refresh_failure: null,
      versions: [
        {
          tagName: 'v1.2.3',
          name: 'Version 1.2.3',
          publishedAt: '2026-04-12T00:00:00Z',
          prerelease: false,
          body: '',
          htmlUrl: 'https://github.com/example/app/releases/tag/v1.2.3',
          totalSize: 4096,
          archiveSize: 2048,
          dependenciesSize: 2048,
          installing: true,
          assets: [],
        },
      ],
    });
    getGithubCacheStatusMock.mockResolvedValue({
      has_cache: true,
      is_valid: true,
      is_fetching: false,
      age_seconds: 10,
      last_fetched: null,
      releases_count: null,
    });
    shouldUpdateUiFromBackgroundFetchMock.mockResolvedValue(false);
    resetBackgroundFetchFlagMock.mockResolvedValue({ success: true });
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('maps available versions and schedules follow-up refreshes', async () => {
    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));

    await act(async () => {
      await result.current.fetchAvailableVersions(true);
    });

    expect(getAvailableVersionsMock).toHaveBeenCalledWith(true, 'ollama');
    expect(result.current.availableVersions).toEqual([
      expect.objectContaining({
        tagName: 'v1.2.3',
        htmlUrl: 'https://github.com/example/app/releases/tag/v1.2.3',
        totalSize: 4096,
        installing: true,
      }),
    ]);
    await act(async () => {
      vi.advanceTimersByTime(1500);
    });

    expect(getAvailableVersionsMock).toHaveBeenNthCalledWith(2, false, 'ollama');
  });

  it('tracks rate-limit state when version fetching is throttled', async () => {
    getAvailableVersionsMock.mockResolvedValue({
      success: false,
      rate_limited: true,
      retry_after_secs: 120,
      error: 'Rate limited',
    });

    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));

    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });

    expect(result.current.isRateLimited).toBe(true);
    expect(result.current.rateLimitRetryAfter).toBe(120);
  });

  it('does not run the discontinued native-app background refresh path', async () => {
    shouldUpdateUiFromBackgroundFetchMock
      .mockResolvedValueOnce(true)
      .mockResolvedValue(false);

    renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));

    await act(async () => {
      vi.advanceTimersByTime(2000);
    });

    expect(getGithubCacheStatusMock).toHaveBeenCalledWith('ollama');
    expect(shouldUpdateUiFromBackgroundFetchMock).not.toHaveBeenCalled();
    expect(resetBackgroundFetchFlagMock).not.toHaveBeenCalled();
  });

  it('preserves exact producer strings and maps nullable presentation fields', async () => {
    getAvailableVersionsMock.mockResolvedValue({
      success: true,
      refresh_failure: null,
      versions: [
        {
          tagName: ' v0.8.0 λ ',
          name: '',
          publishedAt: '2026-04-13T00:00:00Z',
          prerelease: false,
          htmlUrl: 'https://github.com/ollama/ollama/releases/tag/v0.8.0',
          totalSize: 1024,
          archiveSize: 512,
          dependenciesSize: 512,
          installing: null,
          body: null,
          assets: [],
        },
      ],
    });

    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));

    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });

    expect(result.current.availableVersions).toEqual([
      expect.objectContaining({
        tagName: ' v0.8.0 λ ',
        name: '',
        publishedAt: '2026-04-13T00:00:00Z',
        htmlUrl: 'https://github.com/ollama/ollama/releases/tag/v0.8.0',
        totalSize: 1024,
        body: undefined,
        installing: false,
      }),
    ]);
  });

  it('does not poll background cache state when available-version tracking is disabled', async () => {
    renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: false,
    }));

    await act(async () => {
      vi.advanceTimersByTime(4000);
    });

    expect(getGithubCacheStatusMock).not.toHaveBeenCalled();
  });

  it('reloads a listing served from an expired cache once the refresh completes', async () => {
    const stale = { has_cache: true, is_valid: false, is_fetching: false, age_seconds: 7200, last_fetched: null, releases_count: 1 };
    const fresh = { ...stale, is_valid: true, age_seconds: 1 };
    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));
    // Listing reads the expired cache; the refresh then starts and ends
    // between polls, so no poll ever sees it fetching.
    getGithubCacheStatusMock.mockReset();
    getGithubCacheStatusMock.mockResolvedValueOnce(stale).mockResolvedValue(fresh);
    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(1);
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(2);
    expect(getAvailableVersionsMock).toHaveBeenLastCalledWith(false, 'ollama');
    await act(async () => {
      vi.advanceTimersByTime(4000);
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(2);
  });

  it('reloads a stale listing with the reason once its background refresh fails, and only once', async () => {
    const stale = { has_cache: true, is_valid: false, is_fetching: false, age_seconds: 7200, last_fetched: '2026-11-30T12:00:00Z', releases_count: 1, refresh_error: null };
    const failed = { ...stale, refresh_error: 'Network error: GitHub stopped sending the ollama/ollama release list (page 1) for 30 seconds' };
    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));
    getGithubCacheStatusMock.mockReset();
    getGithubCacheStatusMock.mockResolvedValueOnce(stale).mockResolvedValue(failed);
    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });
    expect(result.current.listingRefreshFailure).toBeNull();
    const listing = await getAvailableVersionsMock.mock.results[0]?.value as Record<string, unknown>;
    getAvailableVersionsMock.mockResolvedValue({
      ...listing,
      refresh_failure: { reason: failed.refresh_error, cached_at: stale.last_fetched },
    });
    await act(async () => {
      vi.advanceTimersByTime(2000);
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(2);
    expect(result.current.listingRefreshFailure).toEqual({
      reason: failed.refresh_error,
      cachedAt: '2026-11-30T12:00:00Z',
    });
    expect(result.current.availableVersions).toHaveLength(1);
    await act(async () => {
      vi.advanceTimersByTime(6000);
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(2);
  });

  it('keeps the reason no versions could be listed until a listing succeeds', async () => {
    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: false,
    }));
    const listing = await getAvailableVersionsMock() as Record<string, unknown>;
    getAvailableVersionsMock.mockRejectedValueOnce(new Error('GitHub stopped sending the release list for 30 seconds'));
    await act(async () => {
      await expect(result.current.fetchAvailableVersions(true)).rejects.toThrow('stopped sending');
    });
    expect(result.current.listingError).toBe('GitHub stopped sending the release list for 30 seconds');
    getAvailableVersionsMock.mockResolvedValueOnce(listing);
    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });
    expect(result.current.listingError).toBeNull();
  });

  it('does not reload a listing served from a valid cache', async () => {
    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'ollama',
      trackAvailableVersions: true,
    }));
    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });
    await act(async () => {
      vi.advanceTimersByTime(6000);
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(1);
  });

  it('asks again while the backend reports builds it is still checking', async () => {
    const cudaRelease = {
      tagName: 'v1.31.1+cuda13',
      name: 'v1.31.1',
      publishedAt: '2026-10-01T00:00:00Z',
      prerelease: false,
      body: null,
      htmlUrl: 'https://github.com/microsoft/onnxruntime/releases/tag/v1.31.1',
      totalSize: null,
      archiveSize: null,
      dependenciesSize: null,
      installing: null,
      assets: [],
      unavailableReason: null,
    };
    getAvailableVersionsMock
      .mockResolvedValueOnce({
        success: true,
        refresh_failure: null,
        availability_pending: true,
        versions: [{ ...cudaRelease, installAvailability: 'checking' }],
      })
      .mockResolvedValueOnce({
        success: true,
        refresh_failure: null,
        availability_pending: true,
        versions: [{ ...cudaRelease, installAvailability: 'checking' }],
      })
      .mockResolvedValueOnce({
        success: true,
        refresh_failure: null,
        availability_pending: false,
        versions: [{ ...cudaRelease, installAvailability: 'available' }],
      });
    const { result } = renderHook(() => useAvailableVersionState({
      isEnabled: true,
      resolvedAppId: 'onnx-runtime',
      trackAvailableVersions: false,
    }));

    await act(async () => {
      await result.current.fetchAvailableVersions(false);
    });
    // No timer: each answer that is still pending asks again at once.
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });
    await vi.waitFor(() => {
      expect(getAvailableVersionsMock).toHaveBeenCalledTimes(3);
    });
    await vi.waitFor(() => {
      expect(result.current.availableVersions).toEqual([
        expect.objectContaining({ tagName: 'v1.31.1+cuda13', installAvailability: 'available' }),
      ]);
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(getAvailableVersionsMock).toHaveBeenCalledTimes(3);
  });
});
