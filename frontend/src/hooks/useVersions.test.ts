import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  CacheStatus,
  InstallNetworkStatus,
  InstallationProgress,
  VersionRelease,
  VersionStatus,
} from '../types/versions';

const {
  isApiAvailableMock,
  useInstallationManagerMock,
  useRuntimeInstallsMock,
  useVersionFetchingMock,
} = vi.hoisted(() => ({
  isApiAvailableMock: vi.fn<() => boolean>(),
  useInstallationManagerMock: vi.fn(),
  useRuntimeInstallsMock: vi.fn(),
  useVersionFetchingMock: vi.fn(),
}));

vi.mock('../api/adapter', () => ({
  isAPIAvailable: isApiAvailableMock,
}));

vi.mock('./useRuntimeInstalls', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./useRuntimeInstalls')>()),
  useRuntimeInstalls: useRuntimeInstallsMock,
}));

vi.mock('./useVersionFetching', () => ({
  useVersionFetching: useVersionFetchingMock,
}));

vi.mock('./useInstallationManager', () => ({
  useInstallationManager: useInstallationManagerMock,
}));

import { useVersions } from './useVersions';

const availableVersions: VersionRelease[] = [
  {
    tagName: 'v1.2.3',
    name: 'Version 1.2.3',
    publishedAt: '2026-04-12T00:00:00Z',
    prerelease: false,
  },
];

const versionStatus: VersionStatus = {
  installedCount: 1,
  activeVersion: 'v1.2.3',
  defaultVersion: 'v1.2.3',
  versions: {
    'v1.2.3': {
      isActive: true,
      dependencies: {
        installed: ['torch'],
        missing: [],
      },
    },
  },
};

const cacheStatus: CacheStatus = {
  has_cache: true,
  is_valid: true,
  is_fetching: false,
  age_seconds: null,
  last_fetched: null,
  releases_count: null,
  refresh_error: null,
};

const installationProgress: InstallationProgress = {
  tag: 'v1.2.3',
  started_at: '2026-04-12T00:00:00Z',
  stage: 'download',
  stage_progress: 50,
  overall_progress: 25,
  current_item: 'archive.zip',
  download_speed: 1024,
  eta_seconds: 30,
  total_size: 4096,
  downloaded_bytes: 1024,
  dependency_count: null,
  completed_dependencies: 0,
  completed_items: [],
  error: null,
};

describe('useVersions', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();

    isApiAvailableMock.mockReturnValue(true);
    useVersionFetchingMock.mockReturnValue({
      installedVersions: ['v1.2.3'],
      activeVersion: 'v1.2.3',
      availableVersions,
      versionStatus,
      defaultVersion: 'v1.2.3',
      cacheStatus,
      isLoading: false,
      error: null,
      isRateLimited: false,
      rateLimitRetryAfter: null,
      fetchInstalledVersions: vi.fn().mockResolvedValue(undefined),
      fetchActiveVersion: vi.fn().mockResolvedValue(undefined),
      fetchVersionStatus: vi.fn().mockResolvedValue(undefined),
      refreshAll: vi.fn().mockResolvedValue(undefined),
      fetchAvailableVersions: vi.fn().mockResolvedValue(undefined),
      setDefaultVersion: vi.fn().mockResolvedValue(undefined),
    });
    useRuntimeInstallsMock.mockReturnValue({ installs: [], loaded: true, error: null });
    useInstallationManagerMock.mockReturnValue({
      installingTag: null,
      installationProgress,
      installNetworkStatus: 'downloading' as InstallNetworkStatus,
      switchVersion: vi.fn().mockResolvedValue(true),
      installVersion: vi.fn().mockResolvedValue(true),
      cancelInstallation: vi.fn().mockResolvedValue(true),
      removeVersion: vi.fn().mockResolvedValue(true),
      getVersionInfo: vi.fn().mockResolvedValue({ tag: 'v1.2.3', installed: true, size: null }),
      openPath: vi.fn().mockResolvedValue(true),
      openActiveInstall: vi.fn().mockResolvedValue(true),
    });
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('waits for the API and triggers the top-level refresh when availability appears', async () => {
    isApiAvailableMock.mockReturnValue(false);
    const refreshAllMock = vi.fn().mockResolvedValue(undefined);
    useVersionFetchingMock.mockReturnValue({
      ...useVersionFetchingMock.mock.results[0]?.value,
      installedVersions: ['v1.2.3'],
      activeVersion: 'v1.2.3',
      availableVersions,
      versionStatus,
      defaultVersion: 'v1.2.3',
      cacheStatus,
      isLoading: false,
      error: null,
      isRateLimited: false,
      rateLimitRetryAfter: null,
      fetchInstalledVersions: vi.fn().mockResolvedValue(undefined),
      fetchActiveVersion: vi.fn().mockResolvedValue(undefined),
      fetchVersionStatus: vi.fn().mockResolvedValue(undefined),
      refreshAll: refreshAllMock,
      fetchAvailableVersions: vi.fn().mockResolvedValue(undefined),
      setDefaultVersion: vi.fn().mockResolvedValue(undefined),
    });

    renderHook(() => useVersions({ appId: 'torch' }));

    expect(refreshAllMock).not.toHaveBeenCalled();

    isApiAvailableMock.mockReturnValue(true);

    await act(async () => {
      vi.advanceTimersByTime(100);
    });

    expect(refreshAllMock).toHaveBeenCalledTimes(1);
  });

  it('hands the manager the install the backend lists for its app only', () => {
    const torchInstall = { appId: 'torch', tag: 'v2.0.0', progress: null };
    useRuntimeInstallsMock.mockReturnValue({
      installs: [{ appId: 'llama-cpp', tag: 'b1', progress: null }, torchInstall],
      loaded: true,
      error: null,
    });

    renderHook(() => useVersions({ appId: 'torch' }));

    expect(useInstallationManagerMock).toHaveBeenLastCalledWith(
      expect.objectContaining({ appId: 'torch', activeInstall: torchInstall })
    );
  });

  it('projects installation identity only from the installation manager', () => {
    useInstallationManagerMock.mockReturnValue({
      installingTag: 'v2.0.0',
      installationProgress,
      installNetworkStatus: 'downloading' as InstallNetworkStatus,
      switchVersion: vi.fn().mockResolvedValue(true),
      installVersion: vi.fn().mockResolvedValue(true),
      cancelInstallation: vi.fn().mockResolvedValue(true),
      removeVersion: vi.fn().mockResolvedValue(true),
      getVersionInfo: vi.fn().mockResolvedValue(null),
      openPath: vi.fn().mockResolvedValue(true),
      openActiveInstall: vi.fn().mockResolvedValue(true),
    });

    const { result } = renderHook(() => useVersions({ appId: 'torch' }));

    expect(result.current.installingTag).toBe('v2.0.0');
  });

  it('wires installation refreshes through the fetching helpers', async () => {
    const fetchInstalledVersions = vi.fn().mockResolvedValue(undefined);
    const fetchActiveVersion = vi.fn().mockResolvedValue(undefined);
    const fetchVersionStatus = vi.fn().mockResolvedValue(undefined);
    const fetchAvailableVersions = vi.fn().mockResolvedValue(undefined);
    let capturedOnRefreshVersions: (() => Promise<void>) | undefined;

    useVersionFetchingMock.mockReturnValue({
      installedVersions: ['v1.2.3'],
      activeVersion: 'v1.2.3',
      availableVersions,
      versionStatus,
      defaultVersion: 'v1.2.3',
      cacheStatus,
      isLoading: false,
      error: null,
      isRateLimited: false,
      rateLimitRetryAfter: null,
      fetchInstalledVersions,
      fetchActiveVersion,
      fetchVersionStatus,
      refreshAll: vi.fn().mockResolvedValue(undefined),
      fetchAvailableVersions,
      setDefaultVersion: vi.fn().mockResolvedValue(undefined),
    });

    useInstallationManagerMock.mockImplementation((options: { onRefreshVersions: () => Promise<void> }) => {
      capturedOnRefreshVersions = options.onRefreshVersions;
      return {
        installingTag: null,
        installationProgress,
        installNetworkStatus: 'downloading' as InstallNetworkStatus,
        switchVersion: vi.fn().mockResolvedValue(true),
        installVersion: vi.fn().mockResolvedValue(true),
        cancelInstallation: vi.fn().mockResolvedValue(true),
        removeVersion: vi.fn().mockResolvedValue(true),
        getVersionInfo: vi.fn().mockResolvedValue(null),
        openPath: vi.fn().mockResolvedValue(true),
        openActiveInstall: vi.fn().mockResolvedValue(true),
      };
    });

    renderHook(() => useVersions({ appId: 'torch' }));

    await act(async () => {
      await capturedOnRefreshVersions?.();
    });

    expect(fetchInstalledVersions).toHaveBeenCalledTimes(1);
    expect(fetchActiveVersion).toHaveBeenCalledTimes(1);
    expect(fetchVersionStatus).toHaveBeenCalledTimes(1);
    // The listing is read again, from its cache, so the backend's
    // new-version comparison follows the installed versions.
    expect(fetchAvailableVersions).toHaveBeenCalledWith(false);

    // A view that does not track the listing does not read it.
    fetchAvailableVersions.mockClear();
    renderHook(() => useVersions({ appId: 'torch', trackAvailableVersions: false }));
    await act(async () => {
      await capturedOnRefreshVersions?.();
    });
    expect(fetchAvailableVersions).not.toHaveBeenCalled();
  });
});
