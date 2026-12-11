import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { RuntimeInstallationProgress, RuntimeInstallsOutcome } from '@pumas/desktop-contract';

const { listRuntimeInstallsMock, getInstallationProgressMock, isApiAvailableMock } = vi.hoisted(() => ({
  listRuntimeInstallsMock: vi.fn<() => Promise<RuntimeInstallsOutcome>>(),
  getInstallationProgressMock: vi.fn<(appId: string) => Promise<RuntimeInstallationProgress | null>>(),
  isApiAvailableMock: vi.fn<() => boolean>(),
}));

vi.mock('../api/adapter', () => ({
  api: { list_runtime_installs: listRuntimeInstallsMock, get_installation_progress: getInstallationProgressMock },
  isAPIAvailable: isApiAvailableMock,
}));

import {
  ACTIVE_INSTALLS_POLL_MS,
  IDLE_INSTALLS_POLL_MS,
  dismissRuntimeInstallFailure,
  findRuntimeInstall,
  projectRuntimeInstalls,
  refreshRuntimeInstalls,
  resetRuntimeInstallsForTests,
  useRuntimeInstalls,
} from './useRuntimeInstalls';

const downloading: RuntimeInstallationProgress = {
  tag: 'v1.1.1+cuda-13',
  startedAt: '2026-12-10T10:00:00Z',
  stage: 'download',
  stageProgress: 40,
  overallProgress: 20,
  currentItem: 'llama-v1.1.1-bin-ubuntu-cuda-13.tar.gz',
  downloadSourceUrl: null,
  downloadActive: true,
  downloadMeasurementAvailable: true,
  downloadSpeed: 2_000_000,
  etaSeconds: 30,
  totalSize: 100_000_000,
  downloadedBytes: 40_000_000,
  dependencyCount: null,
  completedDependencies: 0,
  completedItems: [],
  error: null,
  completedAt: null,
  success: null,
  logPath: null,
};

const ACTIVE: RuntimeInstallsOutcome = {
  success: true,
  installs: [{ app_id: 'llama-cpp', tag: 'v1.1.1+cuda-13', progress: downloading }],
};
const NONE: RuntimeInstallsOutcome = { success: true, installs: [] };

async function flush() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe('useRuntimeInstalls', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    listRuntimeInstallsMock.mockReset();
    getInstallationProgressMock.mockReset();
    getInstallationProgressMock.mockResolvedValue(null);
    isApiAvailableMock.mockReturnValue(true);
    resetRuntimeInstallsForTests();
  });

  afterEach(() => {
    resetRuntimeInstallsForTests();
    vi.useRealTimers();
  });

  it('projects the backend list into entries with renderer progress', () => {
    const [entry] = projectRuntimeInstalls(ACTIVE);
    expect(entry).toMatchObject({ appId: 'llama-cpp', tag: 'v1.1.1+cuda-13' });
    expect(entry?.progress).toMatchObject({
      tag: 'v1.1.1+cuda-13',
      stage: 'download',
      downloaded_bytes: 40_000_000,
      total_size: 100_000_000,
      download_active: true,
    });
    expect(projectRuntimeInstalls({ success: true, installs: [{ app_id: 'torch', tag: '2.11.0', progress: null }] }))
      .toEqual([{ appId: 'torch', tag: '2.11.0', progress: null }]);
    expect(findRuntimeInstall(projectRuntimeInstalls(ACTIVE), 'llama-cpp')?.tag).toBe('v1.1.1+cuda-13');
    expect(findRuntimeInstall(projectRuntimeInstalls(ACTIVE), 'torch')).toBeNull();
  });

  it('reads often while an install runs, seldom while none does, and stops when unused', async () => {
    listRuntimeInstallsMock.mockResolvedValueOnce(ACTIVE).mockResolvedValue(NONE);
    const { result, unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(1);
    expect(result.current.loaded).toBe(true);
    expect(result.current.installs.map((install) => install.appId)).toEqual(['llama-cpp']);

    await act(async () => {
      vi.advanceTimersByTime(ACTIVE_INSTALLS_POLL_MS);
    });
    await flush();
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(2);
    expect(result.current.installs).toEqual([]);

    await act(async () => {
      vi.advanceTimersByTime(ACTIVE_INSTALLS_POLL_MS);
    });
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(2);
    await act(async () => {
      vi.advanceTimersByTime(IDLE_INSTALLS_POLL_MS - ACTIVE_INSTALLS_POLL_MS);
    });
    await flush();
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(3);

    unmount();
    await act(async () => {
      vi.advanceTimersByTime(IDLE_INSTALLS_POLL_MS * 3);
    });
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(3);
  });

  it('shares one reader between consumers', async () => {
    listRuntimeInstallsMock.mockResolvedValue(ACTIVE);
    const first = renderHook(() => useRuntimeInstalls());
    const second = renderHook(() => useRuntimeInstalls());
    await flush();
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(1);
    expect(second.result.current.installs).toHaveLength(1);
    first.unmount();
    second.unmount();
  });

  it('drops an answer that arrives after the last consumer left', async () => {
    let answer!: (value: RuntimeInstallsOutcome) => void;
    listRuntimeInstallsMock.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
    const { unmount } = renderHook(() => useRuntimeInstalls());
    unmount();
    await act(async () => {
      answer(ACTIVE);
    });
    await flush();
    listRuntimeInstallsMock.mockResolvedValue(NONE);
    const late = renderHook(() => useRuntimeInstalls());
    expect(late.result.current.installs).toEqual([]);
    await flush();
    expect(late.result.current.loaded).toBe(true);
    expect(late.result.current.installs).toEqual([]);
    late.unmount();
  });

  it('starts its own read for a consumer that arrives while a dropped read is pending', async () => {
    let stale!: (value: RuntimeInstallsOutcome) => void;
    listRuntimeInstallsMock
      .mockReturnValueOnce(new Promise((resolve) => { stale = resolve; }))
      .mockResolvedValue(ACTIVE);
    const first = renderHook(() => useRuntimeInstalls());
    first.unmount();
    const second = renderHook(() => useRuntimeInstalls());
    await flush();
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(2);
    expect(second.result.current.installs).toHaveLength(1);
    await act(async () => {
      stale(NONE);
    });
    await flush();
    expect(second.result.current.installs).toHaveLength(1);
    second.unmount();
  });

  it('keeps a failed install with its reason until it is dismissed', async () => {
    listRuntimeInstallsMock.mockResolvedValueOnce(ACTIVE).mockResolvedValue(NONE);
    getInstallationProgressMock.mockResolvedValue({
      ...downloading,
      completedAt: '2026-12-10T10:05:00Z',
      success: false,
      error: 'Archive digest did not match',
    });
    const { result, unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    await act(async () => {
      await refreshRuntimeInstalls();
    });
    await flush();

    expect(getInstallationProgressMock).toHaveBeenCalledWith('llama-cpp');
    expect(result.current.installs).toEqual([]);
    expect(result.current.failures).toEqual([{
      appId: 'llama-cpp',
      tag: 'v1.1.1+cuda-13',
      error: 'Archive digest did not match',
      startedAt: '2026-12-10T10:00:00Z',
    }]);

    act(() => dismissRuntimeInstallFailure('llama-cpp', '2026-12-10T10:00:00Z'));
    expect(result.current.failures).toEqual([]);
    unmount();
  });

  it('keeps no failure for an install that succeeded, was cancelled or was replaced', async () => {
    for (const ended of [
      { ...downloading, completedAt: '2026-12-10T10:05:00Z', success: true },
      { ...downloading, completedAt: '2026-12-10T10:05:00Z', success: false, error: 'Installation cancelled by user' },
      { ...downloading, tag: 'b2', completedAt: '2026-12-10T10:05:00Z', success: false, error: 'other attempt' },
    ]) {
      resetRuntimeInstallsForTests();
      listRuntimeInstallsMock.mockReset();
      listRuntimeInstallsMock.mockResolvedValueOnce(ACTIVE).mockResolvedValue(NONE);
      getInstallationProgressMock.mockResolvedValue(ended);
      const { result, unmount } = renderHook(() => useRuntimeInstalls());
      await flush();
      await act(async () => {
        await refreshRuntimeInstalls();
      });
      await flush();
      expect(result.current.failures).toEqual([]);
      unmount();
    }
  });

  it('keeps the last list and says why when a read fails', async () => {
    listRuntimeInstallsMock.mockResolvedValueOnce(ACTIVE).mockRejectedValueOnce(new Error('backend restarting'));
    const { result, unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    await act(async () => {
      await refreshRuntimeInstalls();
    });
    expect(result.current.error).toBe('backend restarting');
    expect(result.current.installs).toHaveLength(1);
    unmount();
  });
});
