import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { APIError } from '../errors';
import type { InstallVersionOutcome, RuntimeInstallationProgress } from '@pumas/desktop-contract';
import type { InstallationProgress, VersionRelease } from '../types/versions';
import type { RuntimeInstallEntry } from './useRuntimeInstalls';

const {
  cancelInstallationApiMock,
  getInstallationProgressMock,
  installVersionApiMock,
  isApiAvailableMock,
  openActiveInstallMock,
  openPathMock,
  getVersionInfoMock,
  normalizeInstallationProgressMock,
  resetInstallationProgressTrackingMock,
  removeVersionApiMock,
  switchVersionApiMock,
} = vi.hoisted(() => ({
  cancelInstallationApiMock: vi.fn<(_appId: string) => Promise<{ success: boolean; error?: string }>>(),
  getInstallationProgressMock: vi.fn<(
    _appId: string
  ) => Promise<InstallationProgress | RuntimeInstallationProgress | null>>(),
  installVersionApiMock: vi.fn<(_tag: string, _appId: string) => Promise<InstallVersionOutcome>>(),
  isApiAvailableMock: vi.fn<() => boolean>(),
  openActiveInstallMock: vi.fn<() => Promise<boolean>>(),
  openPathMock: vi.fn<(_path: string) => Promise<boolean>>(),
  getVersionInfoMock: vi.fn<(_tag: string) => Promise<unknown>>(),
  normalizeInstallationProgressMock: vi.fn(),
  resetInstallationProgressTrackingMock: vi.fn<(_state: unknown) => void>(),
  removeVersionApiMock: vi.fn<(_tag: string, _appId: string) => Promise<{ success: boolean }>>(),
  switchVersionApiMock: vi.fn<(_tag: string, _appId: string) => Promise<{ success: boolean }>>(),
}));

vi.mock('../api/adapter', () => ({
  api: {
    cancel_installation: cancelInstallationApiMock,
    get_installation_progress: getInstallationProgressMock,
    install_version: installVersionApiMock,
    remove_version: removeVersionApiMock,
    switch_version: switchVersionApiMock,
  },
  isAPIAvailable: isApiAvailableMock,
}));

vi.mock('./useInstallationAccess', () => ({
  useInstallationAccess: () => ({
    getVersionInfo: getVersionInfoMock,
    openActiveInstall: openActiveInstallMock,
    openPath: openPathMock,
  }),
}));

vi.mock('./installationProgressTracking', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./installationProgressTracking')>();
  return {
    ...actual,
    normalizeInstallationProgress: normalizeInstallationProgressMock,
    projectInstallationProgress: (
      progress: InstallationProgress | RuntimeInstallationProgress
    ) => 'startedAt' in progress ? actual.projectInstallationProgress(progress) : progress,
    resetInstallationProgressTracking: resetInstallationProgressTrackingMock,
  };
});

import {
  getInstallationPollDelay,
  MAX_CONSECUTIVE_PROGRESS_FAILURES,
  useInstallationManager,
} from './useInstallationManager';

interface Deferred<T> {
  promise: Promise<T>;
  reject: (error: unknown) => void;
  resolve: (value: T) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((promiseResolve, promiseReject) => {
    resolve = promiseResolve;
    reject = promiseReject;
  });
  return { promise, reject, resolve };
}

const availableVersions: VersionRelease[] = [
  {
    tagName: 'v1.2.3',
    name: 'Version 1.2.3',
    publishedAt: '2026-04-12T00:00:00Z',
    prerelease: false,
    totalSize: 4096,
    archiveSize: 2048,
  },
];
function listedInstall(appId: string, tag: string): RuntimeInstallEntry {
  return { appId, tag, progress: null };
}

const activeProgress: InstallationProgress = {
  tag: 'v1.2.3',
  started_at: '2026-04-12T00:00:00Z',
  stage: 'download',
  stage_progress: 50,
  overall_progress: 25,
  current_item: 'archive.zip',
  download_source_url: null,
  download_active: true,
  download_measurement_available: null,
  download_speed: 1024,
  eta_seconds: 30,
  total_size: 4096,
  downloaded_bytes: 1024,
  dependency_count: null,
  completed_dependencies: 0,
  completed_items: [],
  error: null,
};

const activeWireProgress: RuntimeInstallationProgress = {
  tag: activeProgress.tag,
  startedAt: activeProgress.started_at,
  stage: activeProgress.stage,
  stageProgress: activeProgress.stage_progress,
  overallProgress: activeProgress.overall_progress,
  currentItem: activeProgress.current_item,
  downloadSourceUrl: activeProgress.download_source_url ?? null,
  downloadActive: activeProgress.download_active ?? false,
  downloadMeasurementAvailable: activeProgress.download_measurement_available ?? null,
  downloadSpeed: activeProgress.download_speed,
  etaSeconds: activeProgress.eta_seconds,
  totalSize: activeProgress.total_size,
  downloadedBytes: activeProgress.downloaded_bytes,
  dependencyCount: activeProgress.dependency_count,
  completedDependencies: activeProgress.completed_dependencies,
  completedItems: [],
  error: activeProgress.error,
  completedAt: null,
  success: null,
  logPath: null,
};

function progressFor(tag: string): InstallationProgress {
  return { ...activeProgress, tag };
}

describe('useInstallationManager', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    isApiAvailableMock.mockReturnValue(true);
    normalizeInstallationProgressMock.mockImplementation((progress: InstallationProgress) => ({
      adjustedProgress: { ...progress, eta_seconds: 15 },
      networkStatus: 'downloading',
    }));
    cancelInstallationApiMock.mockResolvedValue({ success: true });
    installVersionApiMock.mockResolvedValue({ success: true, message: 'Installation of v1.2.3 started' });
    switchVersionApiMock.mockResolvedValue({ success: true });
    removeVersionApiMock.mockResolvedValue({ success: true });
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('follows the install the backend lists for this app', async () => {
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      activeInstall: listedInstall('torch', 'v1.2.3'),
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await Promise.resolve();
    });

    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
    expect(getInstallationProgressMock).toHaveBeenCalledWith('torch');
    expect(result.current.installingTag).toBe('v1.2.3');
    expect(result.current.installationProgress).toEqual({
      ...activeProgress,
      eta_seconds: 15,
      completed_at: undefined,
      success: undefined,
      log_path: null,
    });
    expect(result.current.installNetworkStatus).toBe('downloading');
  });

  it('ignores an install the backend lists for another app', async () => {
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      activeInstall: listedInstall('llama-cpp', 'b1'),
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await Promise.resolve();
    });

    expect(getInstallationProgressMock).not.toHaveBeenCalled();
    expect(result.current.installingTag).toBeNull();
  });

  it('keeps the running install shown while a second start of the same version is refused', async () => {
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);
    installVersionApiMock.mockResolvedValue({
      success: false,
      error: 'Version installation failed: torch v1.2.3 is already being installed',
    });
    const shown: (string | null)[] = [];
    const { result } = renderHook(() => {
      const manager = useInstallationManager({
        appId: 'torch',
        availableVersions,
        activeInstall: listedInstall('torch', 'v1.2.3'),
        onRefreshVersions: vi.fn(),
      });
      shown.push(manager.installationProgress?.tag ?? null);
      return manager;
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBe('v1.2.3');
    const pollsBefore = getInstallationProgressMock.mock.calls.length;
    shown.length = 0;

    let refusal: unknown;
    await act(async () => {
      refusal = await result.current.installVersion('v1.2.3').catch((error: unknown) => error);
    });
    await act(async () => {
      await Promise.resolve();
    });

    expect(refusal).toBeInstanceOf(APIError);
    expect((refusal as APIError).message).toContain('already being installed');
    expect(shown.every((tag) => tag === 'v1.2.3')).toBe(true);
    expect(result.current.installingTag).toBe('v1.2.3');
    expect(result.current.installationProgress?.tag).toBe('v1.2.3');
    expect(getInstallationProgressMock.mock.calls.length).toBe(pollsBefore);
  });

  it('keeps the running install shown while a start of another version is refused', async () => {
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);
    installVersionApiMock.mockResolvedValue({
      success: false,
      error: 'Version installation failed: torch v1.2.3 is already being installed',
    });
    const shown: (string | null)[] = [];
    const { result } = renderHook(() => {
      const manager = useInstallationManager({
        appId: 'torch',
        availableVersions,
        activeInstall: listedInstall('torch', 'v1.2.3'),
        onRefreshVersions: vi.fn(),
      });
      shown.push(manager.installationProgress?.tag ?? null);
      return manager;
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.installationProgress?.tag).toBe('v1.2.3');
    shown.length = 0;

    await act(async () => {
      await result.current.installVersion('v2.0.0').catch(() => undefined);
    });

    expect(installVersionApiMock).toHaveBeenCalledWith('v2.0.0', 'torch', undefined);
    expect(shown.every((tag) => tag === 'v1.2.3')).toBe(true);
    expect(result.current.installingTag).toBe('v1.2.3');
  });

  it('leaves another app shown alone when a start accepted after the switch was asked first', async () => {
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);
    const admission = deferred<InstallVersionOutcome>();
    installVersionApiMock.mockReturnValue(admission.promise);
    const { result, rerender } = renderHook<
      ReturnType<typeof useInstallationManager>,
      { appId: string; activeInstall: RuntimeInstallEntry | null }
    >(
      ({ appId, activeInstall }) => useInstallationManager({
        appId,
        availableVersions,
        activeInstall,
        onRefreshVersions: vi.fn().mockResolvedValue(undefined),
      }),
      { initialProps: { appId: 'torch', activeInstall: listedInstall('torch', 'v1.2.3') } }
    );
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBe('v1.2.3');

    let installation: Promise<boolean> | undefined;
    await act(async () => {
      installation = result.current.installVersion('v2.0.0');
      await Promise.resolve();
    });
    rerender({ appId: 'llama-cpp', activeInstall: null });
    getInstallationProgressMock.mockClear();
    await act(async () => {
      admission.resolve({ success: true, message: 'Installation of v2.0.0 started' });
      await installation;
      await Promise.resolve();
    });

    expect(result.current.installingTag).toBeNull();
    expect(result.current.installationProgress).toBeNull();
    expect(getInstallationProgressMock).not.toHaveBeenCalled();
  });

  it('refreshes versions and follows the new attempt when a start asked first is accepted', async () => {
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);
    const onRefreshVersions = vi.fn().mockResolvedValue(undefined);
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      activeInstall: listedInstall('torch', 'v1.2.3'),
      onRefreshVersions,
    }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBe('v1.2.3');

    getInstallationProgressMock.mockResolvedValue({ ...activeWireProgress, tag: 'v2.0.0' });
    await act(async () => {
      await result.current.installVersion('v2.0.0');
      await Promise.resolve();
    });

    expect(onRefreshVersions).toHaveBeenCalledTimes(1);
    expect(result.current.installingTag).toBe('v2.0.0');
    expect(result.current.installationProgress?.tag).toBe('v2.0.0');
  });

  it('follows a listed install after its own refused start, not as lost contact', async () => {
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);
    const admission = deferred<InstallVersionOutcome>();
    installVersionApiMock.mockReturnValue(admission.promise);
    const { result, rerender } = renderHook(
      ({ activeInstall }) => useInstallationManager({
        appId: 'torch',
        availableVersions,
        activeInstall,
        onRefreshVersions: vi.fn().mockResolvedValue(undefined),
      }),
      { initialProps: { activeInstall: null as RuntimeInstallEntry | null } }
    );

    let refusal: Promise<unknown> | undefined;
    await act(async () => {
      refusal = result.current.installVersion('v1.2.3').catch((error: unknown) => error);
      await Promise.resolve();
    });
    // Another window started the same version meanwhile; the list names it.
    rerender({ activeInstall: listedInstall('torch', 'v1.2.3') });
    await act(async () => {
      admission.resolve({
        success: false,
        error: 'Version installation failed: torch v1.2.3 is already being installed',
      });
      await refusal;
      await Promise.resolve();
    });
    await act(async () => {
      await Promise.resolve();
    });

    expect(await refusal).toBeInstanceOf(APIError);
    expect(result.current.installingTag).toBe('v1.2.3');
    expect(result.current.installationProgress?.tag).toBe('v1.2.3');
  });

  it('does not follow a finished install again from the answer that listed it', async () => {
    getInstallationProgressMock.mockResolvedValue({
      ...activeWireProgress,
      completedAt: '2026-04-12T00:05:00Z',
      success: true,
    });
    const onRefreshVersions = vi.fn().mockResolvedValue(undefined);
    const listed = listedInstall('torch', 'v1.2.3');
    const { result, rerender } = renderHook(
      ({ activeInstall }) => useInstallationManager({
        appId: 'torch',
        availableVersions,
        activeInstall,
        onRefreshVersions,
      }),
      { initialProps: { activeInstall: listed } }
    );
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(onRefreshVersions).toHaveBeenCalledTimes(1);
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installationProgress?.success).toBe(true);

    rerender({ activeInstall: listed });
    await act(async () => {
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);

    // A list answer read before the end arrives late: same attempt, not followed.
    rerender({ activeInstall: { ...listedInstall('torch', 'v1.2.3'), progress: activeProgress } });
    await act(async () => {
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
    expect(result.current.installingTag).toBeNull();

    // A later attempt of the same tag starts at another time: followed.
    getInstallationProgressMock.mockResolvedValue({ ...activeWireProgress, startedAt: '2026-04-12T01:00:00Z' });
    rerender({
      activeInstall: {
        ...listedInstall('torch', 'v1.2.3'),
        progress: { ...activeProgress, started_at: '2026-04-12T01:00:00Z' },
      },
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(2);
  });

  it('starts polling a requested install only after the backend accepts its lifecycle', async () => {
    const installAdmission = deferred<InstallVersionOutcome>();
    installVersionApiMock.mockReturnValue(installAdmission.promise);
    getInstallationProgressMock.mockResolvedValue(activeProgress);

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    let installation: Promise<boolean> | undefined;
    await act(async () => {
      installation = result.current.installVersion('v1.2.3');
      await Promise.resolve();
    });

    expect(getInstallationProgressMock).not.toHaveBeenCalled();

    await act(async () => {
      installAdmission.resolve({ success: true, message: 'Installation of v1.2.3 started' });
      await installation;
      await Promise.resolve();
    });

    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
    expect(getInstallationProgressMock).toHaveBeenCalledWith('torch');
    expect(result.current.installingTag).toBe('v1.2.3');
    expect(result.current.installationProgress?.tag).toBe('v1.2.3');
  });

  it('never overlaps progress requests and schedules the next poll only after settlement', async () => {
    const firstProgress = deferred<InstallationProgress | null>();
    const secondProgress = deferred<InstallationProgress | null>();
    let activeRequests = 0;
    let maximumActiveRequests = 0;
    getInstallationProgressMock
      .mockImplementationOnce(async () => {
        activeRequests += 1;
        maximumActiveRequests = Math.max(maximumActiveRequests, activeRequests);
        try {
          return await firstProgress.promise;
        } finally {
          activeRequests -= 1;
        }
      })
      .mockImplementationOnce(async () => {
        activeRequests += 1;
        maximumActiveRequests = Math.max(maximumActiveRequests, activeRequests);
        try {
          return await secondProgress.promise;
        } finally {
          activeRequests -= 1;
        }
      });

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
    });

    await act(async () => {
      vi.advanceTimersByTime(4000);
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);

    await act(async () => {
      firstProgress.resolve(activeProgress);
      await firstProgress.promise;
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);

    await act(async () => {
      vi.advanceTimersByTime(800);
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(2);
    expect(maximumActiveRequests).toBe(1);

    await act(async () => {
      secondProgress.resolve(activeProgress);
      await secondProgress.promise;
    });
  });

  it('serializes a new app lifecycle behind an old request and ignores the old completion', async () => {
    const oldProgress = deferred<InstallationProgress | null>();
    const newProgress = deferred<InstallationProgress | null>();
    getInstallationProgressMock
      .mockReturnValueOnce(oldProgress.promise)
      .mockReturnValueOnce(newProgress.promise);

    const { result, rerender } = renderHook(
      ({ appId }) => useInstallationManager({
        appId,
        availableVersions,
        onRefreshVersions: vi.fn(),
      }),
      { initialProps: { appId: 'torch' } }
    );

    await act(async () => {
      await result.current.installVersion('old-tag');
    });
    expect(getInstallationProgressMock).toHaveBeenCalledWith('torch');

    rerender({ appId: 'llama-cpp' });
    await act(async () => {
      await result.current.installVersion('new-tag');
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);

    await act(async () => {
      oldProgress.resolve({
        ...progressFor('old-tag'),
        completed_at: '2026-04-12T00:05:00Z',
        success: true,
      });
      await oldProgress.promise;
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenNthCalledWith(2, 'llama-cpp');
    expect(result.current.installationProgress).toBeNull();

    await act(async () => {
      newProgress.resolve(progressFor('new-tag'));
      await newProgress.promise;
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBe('new-tag');
    expect(result.current.installationProgress?.tag).toBe('new-tag');
  });

  it('supersedes an old tag lifecycle without overlapping its request', async () => {
    const oldProgress = deferred<InstallationProgress | null>();
    const newProgress = deferred<InstallationProgress | null>();
    getInstallationProgressMock
      .mockReturnValueOnce(oldProgress.promise)
      .mockReturnValueOnce(newProgress.promise);

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('old-tag');
      await result.current.installVersion('new-tag');
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);

    await act(async () => {
      oldProgress.resolve(progressFor('old-tag'));
      await oldProgress.promise;
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(2);
    expect(result.current.installationProgress).toBeNull();

    await act(async () => {
      newProgress.resolve(progressFor('new-tag'));
      await newProgress.promise;
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBe('new-tag');
    expect(result.current.installationProgress?.tag).toBe('new-tag');
  });

  it('prevents a completion after disable or unmount from mutating state or restarting polling', async () => {
    const disabledProgress = deferred<InstallationProgress | null>();
    getInstallationProgressMock.mockReturnValueOnce(disabledProgress.promise);

    const { result, rerender, unmount } = renderHook(
      ({ enabled }) => useInstallationManager({
        appId: 'torch',
        enabled,
        availableVersions,
        onRefreshVersions: vi.fn(),
      }),
      { initialProps: { enabled: true } }
    );

    await act(async () => {
      await result.current.installVersion('v1.2.3');
    });
    rerender({ enabled: false });

    await act(async () => {
      disabledProgress.resolve(activeProgress);
      await disabledProgress.promise;
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installationProgress).toBeNull();

    unmount();
    await act(async () => {
      vi.advanceTimersByTime(4000);
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
  });

  it('observes a rejected request after unmount without scheduling more work', async () => {
    const pendingProgress = deferred<InstallationProgress | null>();
    getInstallationProgressMock.mockReturnValueOnce(pendingProgress.promise);

    const { result, unmount } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
    });
    unmount();

    await act(async () => {
      pendingProgress.reject(new APIError('late failure', 'get_installation_progress'));
      await pendingProgress.promise.catch(() => undefined);
      await Promise.resolve();
      vi.advanceTimersByTime(4000);
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
  });

  it('refreshes versions and retains successful terminal progress for presentation', async () => {
    const onRefreshVersions = vi.fn().mockResolvedValue(undefined);
    getInstallationProgressMock
      .mockResolvedValueOnce(activeProgress)
      .mockResolvedValueOnce({
        ...activeProgress,
        completed_at: '2026-04-12T00:05:00Z',
        success: true,
      });

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions,
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
      await Promise.resolve();
    });
    expect(result.current.installationProgress?.tag).toBe('v1.2.3');

    await act(async () => {
      vi.advanceTimersByTime(800);
      await Promise.resolve();
    });

    expect(onRefreshVersions).toHaveBeenCalledTimes(1);
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installationProgress).toEqual({
      ...activeProgress,
      completed_at: '2026-04-12T00:05:00Z',
      eta_seconds: 15,
      success: true,
    });
    expect(result.current.installNetworkStatus).toBe('idle');
  });

  it('backs off between failing progress polls and recovers the cadence after a success', async () => {
    getInstallationProgressMock
      .mockRejectedValueOnce(new APIError('bridge closed', 'get_installation_progress'))
      .mockRejectedValueOnce(new APIError('bridge closed', 'get_installation_progress'))
      .mockResolvedValue(activeProgress);

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
    expect(result.current.installNetworkStatus).toBe('failed');

    await act(async () => {
      vi.advanceTimersByTime(getInstallationPollDelay(1) - 1);
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1);
    await act(async () => {
      vi.advanceTimersByTime(1);
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(2);

    await act(async () => {
      vi.advanceTimersByTime(getInstallationPollDelay(2));
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(3);
    expect(result.current.installNetworkStatus).toBe('downloading');

    await act(async () => {
      vi.advanceTimersByTime(getInstallationPollDelay(0));
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(4);
  });

  it('follows a listed install again after losing contact with it', async () => {
    getInstallationProgressMock.mockRejectedValue(new APIError('bridge closed', 'get_installation_progress'));
    const listed = { ...listedInstall('torch', 'v1.2.3'), progress: activeProgress };
    const { result, rerender } = renderHook(
      ({ activeInstall }) => useInstallationManager({
        appId: 'torch',
        availableVersions,
        activeInstall,
        onRefreshVersions: vi.fn(),
      }),
      { initialProps: { activeInstall: listed } }
    );
    await act(async () => {
      await Promise.resolve();
    });
    for (let failures = 1; failures < MAX_CONSECUTIVE_PROGRESS_FAILURES; failures += 1) {
      await act(async () => {
        vi.advanceTimersByTime(getInstallationPollDelay(failures));
        await Promise.resolve();
      });
    }
    // The lifecycle gave up. The list's last answer (unchanged) is not
    // followed again, so the lost contact stays visible.
    await act(async () => {
      vi.advanceTimersByTime(getInstallationPollDelay(MAX_CONSECUTIVE_PROGRESS_FAILURES) * 4);
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(MAX_CONSECUTIVE_PROGRESS_FAILURES);
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installNetworkStatus).toBe('failed');
    expect(result.current.installationProgress?.success).toBe(false);

    // A newer answer still names the attempt: it is followed again.
    getInstallationProgressMock.mockResolvedValue(activeWireProgress);
    rerender({ activeInstall: { ...listed } });
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.installingTag).toBe('v1.2.3');
    expect(result.current.installationProgress?.tag).toBe('v1.2.3');
    expect(result.current.installNetworkStatus).toBe('downloading');
  });

  it('ends the lifecycle with a visible error after repeated transport failures', async () => {
    getInstallationProgressMock
      .mockResolvedValueOnce(activeProgress)
      .mockRejectedValue(new APIError('bridge closed', 'get_installation_progress'));

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
      await Promise.resolve();
    });

    for (let failures = 0; failures < MAX_CONSECUTIVE_PROGRESS_FAILURES; failures += 1) {
      await act(async () => {
        vi.advanceTimersByTime(getInstallationPollDelay(failures));
        await Promise.resolve();
      });
    }

    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1 + MAX_CONSECUTIVE_PROGRESS_FAILURES);
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installNetworkStatus).toBe('failed');
    expect(result.current.installationProgress).toMatchObject({
      tag: 'v1.2.3',
      success: false,
      overall_progress: activeProgress.overall_progress,
    });
    expect(result.current.installationProgress?.error).toContain(
      `could not be read after ${MAX_CONSECUTIVE_PROGRESS_FAILURES} attempts (bridge closed)`
    );

    await act(async () => {
      vi.advanceTimersByTime(60_000);
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(1 + MAX_CONSECUTIVE_PROGRESS_FAILURES);
  });

  it('bounds the backed-off poll delay', () => {
    expect(getInstallationPollDelay(0)).toBe(800);
    expect(getInstallationPollDelay(1)).toBe(1600);
    expect(getInstallationPollDelay(20)).toBe(10_000);
  });

  it('preserves terminal failure for presentation', async () => {
    const failedProgress: InstallationProgress = {
      ...activeProgress,
      completed_at: '2026-04-12T00:05:00Z',
      success: false,
      error: 'Archive checksum mismatch',
    };
    normalizeInstallationProgressMock.mockImplementation((progress: InstallationProgress) => ({
      adjustedProgress: progress,
      networkStatus: 'failed',
    }));
    getInstallationProgressMock.mockResolvedValue(failedProgress);

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
      await Promise.resolve();
    });

    expect(result.current.installingTag).toBeNull();
    expect(result.current.installNetworkStatus).toBe('failed');
    expect(result.current.installationProgress?.error).toBe('Archive checksum mismatch');
  });

  it('preserves terminal cancellation separately and scopes its action to the app', async () => {
    const cancelledProgress: InstallationProgress = {
      ...activeProgress,
      completed_at: '2026-04-12T00:05:00Z',
      success: false,
      error: 'User cancelled installation',
    };
    normalizeInstallationProgressMock.mockImplementation((progress: InstallationProgress) => ({
      adjustedProgress: progress,
      networkStatus: 'failed',
    }));
    getInstallationProgressMock.mockResolvedValue(cancelledProgress);

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
      await result.current.cancelInstallation();
      await Promise.resolve();
    });

    expect(cancelInstallationApiMock).toHaveBeenCalledWith('torch');
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installNetworkStatus).toBe('failed');
    expect(result.current.installationProgress?.error).toContain('cancel');
  });

  it('keeps polling after cancellation is requested until progress becomes terminal', async () => {
    getInstallationProgressMock.mockResolvedValue(activeProgress);
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await act(async () => {
      await result.current.installVersion('v1.2.3');
      await Promise.resolve();
      await result.current.cancelInstallation();
    });

    expect(result.current.installingTag).toBe('v1.2.3');
    expect(result.current.installationProgress?.completed_at).toBeUndefined();
    await act(async () => {
      vi.advanceTimersByTime(800);
      await Promise.resolve();
    });
    expect(getInstallationProgressMock).toHaveBeenCalledTimes(2);
  });

  it('resets transient state when the install request fails', async () => {
    const pendingProgress = deferred<InstallationProgress | null>();
    getInstallationProgressMock.mockReturnValueOnce(pendingProgress.promise);
    installVersionApiMock.mockResolvedValue({ success: false, error: 'install denied' });

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions: vi.fn(),
    }));

    await expect(act(async () => result.current.installVersion('v1.2.3'))).rejects.toBeInstanceOf(APIError);
    expect(result.current.installingTag).toBeNull();
    expect(result.current.installationProgress).toBeNull();
    expect(result.current.installNetworkStatus).toBe('idle');

    await act(async () => {
      pendingProgress.resolve(activeProgress);
      await pendingProgress.promise;
    });
  });

  it('keeps version actions and installation access behind the manager Interface', async () => {
    const onRefreshVersions = vi.fn().mockResolvedValue(undefined);
    openActiveInstallMock.mockResolvedValue(true);
    openPathMock.mockResolvedValue(true);
    getVersionInfoMock.mockResolvedValue({ tag: 'v1.2.3', installed: true, size: null });

    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch',
      availableVersions,
      onRefreshVersions,
    }));

    await act(async () => {
      await result.current.switchVersion('v1.2.3');
      await result.current.removeVersion('v1.2.3');
      await result.current.openActiveInstall();
      await result.current.openPath('/tmp/v1.2.3');
      await result.current.getVersionInfo('v1.2.3');
    });

    expect(switchVersionApiMock).toHaveBeenCalledWith('v1.2.3', 'torch');
    expect(removeVersionApiMock).toHaveBeenCalledWith('v1.2.3', 'torch');
    expect(onRefreshVersions).toHaveBeenCalledTimes(2);
    expect(openActiveInstallMock).toHaveBeenCalledTimes(1);
    expect(openPathMock).toHaveBeenCalledWith('/tmp/v1.2.3');
    expect(getVersionInfoMock).toHaveBeenCalledWith('v1.2.3');
  });

  it('awaits the version refresh after a confirmed switch', async () => {
    const refresh = deferred<undefined>();
    const onRefreshVersions = vi.fn(() => refresh.promise);
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch', availableVersions, onRefreshVersions,
    }));

    let settled = false;
    const switching = result.current.switchVersion('v1.2.3').then(value => {
      settled = true;
      return value;
    });
    await Promise.resolve();

    expect(settled).toBe(false);
    expect(switchVersionApiMock).toHaveBeenCalledTimes(1);
    expect(onRefreshVersions).toHaveBeenCalledTimes(1);

    refresh.resolve(undefined);
    await expect(switching).resolves.toBe(true);
  });

  it('rejects a false switch confirmation without refreshing or retrying', async () => {
    switchVersionApiMock.mockResolvedValue({ success: false });
    const onRefreshVersions = vi.fn();
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch', availableVersions, onRefreshVersions,
    }));

    await expect(result.current.switchVersion('v1.2.3')).rejects.toMatchObject({
      name: 'APIError', endpoint: 'switch_version', message: 'Failed to switch version',
    });
    expect(switchVersionApiMock).toHaveBeenCalledTimes(1);
    expect(onRefreshVersions).not.toHaveBeenCalled();
  });

  it('propagates a post-switch refresh failure without repeating selection', async () => {
    const refreshError = new Error('refresh failed');
    const onRefreshVersions = vi.fn().mockRejectedValue(refreshError);
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch', availableVersions, onRefreshVersions,
    }));

    await expect(result.current.switchVersion('v1.2.3')).rejects.toBe(refreshError);
    expect(switchVersionApiMock).toHaveBeenCalledTimes(1);
    expect(onRefreshVersions).toHaveBeenCalledTimes(1);
  });

  it('awaits the version refresh after a confirmed removal', async () => {
    const refresh = deferred<undefined>();
    const onRefreshVersions = vi.fn(() => refresh.promise);
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch', availableVersions, onRefreshVersions,
    }));

    let settled = false;
    const removal = result.current.removeVersion('v1.2.3').then(value => {
      settled = true;
      return value;
    });
    await Promise.resolve();

    expect(settled).toBe(false);
    expect(removeVersionApiMock).toHaveBeenCalledTimes(1);
    expect(onRefreshVersions).toHaveBeenCalledTimes(1);

    refresh.resolve(undefined);
    await expect(removal).resolves.toBe(true);
  });

  it('rejects a false removal confirmation without refreshing or retrying', async () => {
    removeVersionApiMock.mockResolvedValue({ success: false });
    const onRefreshVersions = vi.fn();
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch', availableVersions, onRefreshVersions,
    }));

    await expect(result.current.removeVersion('v1.2.3')).rejects.toMatchObject({
      name: 'APIError', endpoint: 'remove_version', message: 'Failed to remove version',
    });
    expect(removeVersionApiMock).toHaveBeenCalledTimes(1);
    expect(onRefreshVersions).not.toHaveBeenCalled();
  });

  it('propagates a post-removal refresh failure without repeating removal', async () => {
    const refreshError = new Error('refresh failed');
    const onRefreshVersions = vi.fn().mockRejectedValue(refreshError);
    const { result } = renderHook(() => useInstallationManager({
      appId: 'torch', availableVersions, onRefreshVersions,
    }));

    await expect(result.current.removeVersion('v1.2.3')).rejects.toBe(refreshError);
    expect(removeVersionApiMock).toHaveBeenCalledTimes(1);
    expect(onRefreshVersions).toHaveBeenCalledTimes(1);
  });
});
