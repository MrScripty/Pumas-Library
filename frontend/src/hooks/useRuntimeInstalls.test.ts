import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  DismissRuntimeInstallFailureOutcome,
  RuntimeInstallationProgress,
  RuntimeInstallsOutcome,
} from '@pumas/desktop-contract';

const { listRuntimeInstallsMock, dismissMock, isApiAvailableMock } = vi.hoisted(() => ({
  listRuntimeInstallsMock: vi.fn<() => Promise<RuntimeInstallsOutcome>>(),
  dismissMock: vi.fn<(appId: string, startedAt: string) => Promise<DismissRuntimeInstallFailureOutcome>>(),
  isApiAvailableMock: vi.fn<() => boolean>(),
}));

vi.mock('../api/adapter', () => ({
  api: { list_runtime_installs: listRuntimeInstallsMock, dismiss_runtime_install_failure: dismissMock },
  isAPIAvailable: isApiAvailableMock,
}));

import {
  ACTIVE_INSTALLS_POLL_MS,
  IDLE_INSTALLS_POLL_MS,
  dismissRuntimeInstallFailure,
  findRuntimeInstall,
  projectRuntimeInstallFailures,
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
  failures: [],
};
const NONE: RuntimeInstallsOutcome = { success: true, installs: [], failures: [] };
const FAILED: RuntimeInstallsOutcome = {
  success: true,
  installs: [],
  failures: [{
    app_id: 'llama-cpp',
    tag: 'v1.1.1+cuda-13',
    started_at: '2026-12-10T10:00:00Z',
    error: 'Network error: connection refused',
  }],
};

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
    dismissMock.mockReset();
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
    expect(projectRuntimeInstalls({ success: true, installs: [{ app_id: 'torch', tag: '2.11.0', progress: null }], failures: [] }))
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

  it('re-renders no one for an answer that says nothing new', async () => {
    listRuntimeInstallsMock.mockResolvedValue(ACTIVE);
    let renders = 0;
    const { result, unmount } = renderHook(() => {
      renders += 1;
      return useRuntimeInstalls();
    });
    await flush();
    const first = result.current;
    const rendersAfterFirstAnswer = renders;

    await act(async () => {
      vi.advanceTimersByTime(ACTIVE_INSTALLS_POLL_MS * 3);
    });
    await flush();

    expect(listRuntimeInstallsMock.mock.calls.length).toBeGreaterThan(1);
    expect(renders).toBe(rendersAfterFirstAnswer);
    expect(result.current).toBe(first);
    unmount();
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

  it('lists the failed attempts the backend keeps, across a reload of the store', async () => {
    expect(projectRuntimeInstallFailures(FAILED)).toEqual([{
      appId: 'llama-cpp',
      tag: 'v1.1.1+cuda-13',
      startedAt: '2026-12-10T10:00:00Z',
      error: 'Network error: connection refused',
    }]);
    listRuntimeInstallsMock.mockResolvedValue(FAILED);
    const first = renderHook(() => useRuntimeInstalls());
    await flush();
    expect(first.result.current.failures.map((failure) => failure.error)).toEqual(['Network error: connection refused']);
    first.unmount();
    // A renderer reload starts from nothing; the backend still reports the failure.
    resetRuntimeInstallsForTests();
    const reloaded = renderHook(() => useRuntimeInstalls());
    await flush();
    expect(reloaded.result.current.failures).toHaveLength(1);
    reloaded.unmount();
  });

  it('reads idly while only failures are listed', async () => {
    listRuntimeInstallsMock.mockResolvedValue(FAILED);
    const { unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    await act(async () => {
      vi.advanceTimersByTime(ACTIVE_INSTALLS_POLL_MS);
    });
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(1);
    await act(async () => {
      vi.advanceTimersByTime(IDLE_INSTALLS_POLL_MS - ACTIVE_INSTALLS_POLL_MS);
    });
    await flush();
    expect(listRuntimeInstallsMock).toHaveBeenCalledTimes(2);
    unmount();
  });

  it('dismisses through the backend and shows the list it then reports', async () => {
    listRuntimeInstallsMock.mockResolvedValueOnce(FAILED).mockResolvedValue(NONE);
    dismissMock.mockResolvedValue({ success: true, dismissed: true });
    const { result, unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    let reason: string | null = 'unset';
    await act(async () => {
      reason = await dismissRuntimeInstallFailure('llama-cpp', '2026-12-10T10:00:00Z');
    });
    expect(dismissMock).toHaveBeenCalledWith('llama-cpp', '2026-12-10T10:00:00Z');
    expect(reason).toBeNull();
    expect(result.current.failures).toEqual([]);
    unmount();
  });

  it('shows the list read after the dismissal, not one already under way', async () => {
    listRuntimeInstallsMock.mockResolvedValueOnce(FAILED);
    const { result, unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    // A poll starts before the dismissal and answers from before it.
    let early!: (value: RuntimeInstallsOutcome) => void;
    let after!: (value: RuntimeInstallsOutcome) => void;
    listRuntimeInstallsMock
      .mockReturnValueOnce(new Promise((resolve) => { early = resolve; }))
      .mockReturnValueOnce(new Promise((resolve) => { after = resolve; }))
      .mockResolvedValue(NONE);
    void refreshRuntimeInstalls();
    let dismissed!: (value: DismissRuntimeInstallFailureOutcome) => void;
    dismissMock.mockReturnValue(new Promise((resolve) => { dismissed = resolve; }));
    let reason: string | null = 'unset';
    let shownWhenDone: unknown = 'unset';
    const dismissal = dismissRuntimeInstallFailure('llama-cpp', '2026-12-10T10:00:00Z').then((value) => {
      reason = value;
      // What the row sees once its dismissal resolves.
      shownWhenDone = result.current.failures;
    });
    await act(async () => {
      dismissed({ success: true, dismissed: true });
    });
    await flush();
    await act(async () => {
      early(FAILED);
    });
    await flush();
    // The read after the dismissal answers last.
    await act(async () => {
      after(NONE);
    });
    await act(async () => {
      await dismissal;
    });
    expect(reason).toBeNull();
    expect(shownWhenDone).toEqual([]);
    unmount();
  });

  it('keeps a failure the backend did not dismiss and says why', async () => {
    listRuntimeInstallsMock.mockResolvedValue(FAILED);
    dismissMock
      .mockResolvedValueOnce({ success: true, dismissed: false, reason: 'llama.cpp keeps no failed install that started then' })
      .mockRejectedValueOnce(new Error('backend restarting'));
    const { result, unmount } = renderHook(() => useRuntimeInstalls());
    await flush();
    let reason: string | null = null;
    await act(async () => {
      reason = await dismissRuntimeInstallFailure('llama-cpp', 'older');
    });
    expect(reason).toBe('llama.cpp keeps no failed install that started then');
    await act(async () => {
      reason = await dismissRuntimeInstallFailure('llama-cpp', '2026-12-10T10:00:00Z');
    });
    expect(reason).toBe('backend restarting');
    expect(result.current.failures).toHaveLength(1);
    unmount();
  });
});
