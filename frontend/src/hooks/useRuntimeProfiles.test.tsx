import { act, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Rail } from '../components/calm/Rail';
import { projectEngines } from '../components/calm/engines';
import { TEST_RUNTIME_PROVIDERS } from '../test/runtimeProviders';
import type {
  RuntimeProfileConfig,
  RuntimeProfileStatus,
  RuntimeProfileUpdateFeed,
  RuntimeProfilesSnapshotResponse,
} from '../types/api-runtime-profiles';
import { RUNTIME_PROFILE_UPDATE_REFRESH_DEBOUNCE_MS, useRuntimeProfiles } from './useRuntimeProfiles';

const PROFILE: RuntimeProfileConfig = {
  profile_id: 'llama-default',
  provider: 'llama_cpp',
  provider_mode: 'llama_cpp_router',
  management_mode: 'managed',
  name: 'llama.cpp',
  enabled: true,
  endpoint_url: 'http://127.0.0.1:18080/',
  port: 18080,
  device: { mode: 'auto' },
  scheduler: { auto_load: true },
};

function snapshot(cursor: string, status: Partial<RuntimeProfileStatus>): RuntimeProfilesSnapshotResponse {
  return {
    success: true,
    snapshot: {
      schema_version: 1,
      cursor,
      profiles: [PROFILE],
      routes: [],
      statuses: [
        {
          profile_id: PROFILE.profile_id,
          state: 'running',
          endpoint_url: PROFILE.endpoint_url,
          pid: 4242,
          ...status,
        },
      ],
      default_profile_id: PROFILE.profile_id,
    },
  };
}

/** The calm rail fed by the runtime-profile hook, as `App` composes them. */
function RailHarness() {
  const runtimeProfiles = useRuntimeProfiles();
  const engines = projectEngines({
    providers: TEST_RUNTIME_PROVIDERS.filter((provider) => provider.provider === 'llama_cpp'),
    plugins: new Map([['llama-cpp', { displayName: 'llama.cpp', description: null }]]),
    profiles: runtimeProfiles.profiles,
    statuses: runtimeProfiles.statuses,
    servedModels: [],
    installedVersionsByAppId: { 'llama-cpp': ['b1'] },
    legacyIconStates: {},
  });
  return <Rail view={{ kind: 'library' }} engines={engines} ramTotalBytes={null} vramTotalBytes={null} showEngines onNavigate={() => {}} />;
}

describe('useRuntimeProfiles runtime exit push (SF-03)', () => {
  let push: ((feed: RuntimeProfileUpdateFeed) => void) | null;
  const getSnapshot = vi.fn<() => Promise<RuntimeProfilesSnapshotResponse>>();

  beforeEach(() => {
    vi.useFakeTimers();
    push = null;
    getSnapshot.mockReset();
    Object.defineProperty(window, 'electronAPI', {
      configurable: true,
      value: {
        get_runtime_profiles_snapshot: getSnapshot,
        onRuntimeProfileUpdate: (callback: (feed: RuntimeProfileUpdateFeed) => void) => {
          push = callback;
          return () => {
            push = null;
          };
        },
      },
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    Reflect.deleteProperty(window, 'electronAPI');
  });

  it('shows a runtime that exited by itself from the backend push, without polling', async () => {
    getSnapshot.mockResolvedValueOnce(snapshot('runtime-profiles:1', {}));
    render(<RailHarness />);
    await act(async () => {
      await vi.runOnlyPendingTimersAsync();
    });
    expect(screen.getByRole('button', { name: 'llama.cpp: Running, nothing loaded' })).toBeInTheDocument();

    // No timer reads status again while nothing is pushed.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(getSnapshot).toHaveBeenCalledTimes(1);

    // The backend pushes the terminal state of a child nobody stopped.
    getSnapshot.mockResolvedValueOnce(
      snapshot('runtime-profiles:2', {
        state: 'failed',
        pid: undefined,
        last_error: 'Managed runtime exited: signal: 9 (SIGKILL)',
      })
    );
    expect(push).not.toBeNull();
    await act(async () => {
      push?.({
        cursor: 'runtime-profiles:2',
        events: [
          {
            cursor: 'runtime-profiles:2',
            event_kind: 'status_changed',
            profile_id: PROFILE.profile_id,
            producer_revision: 'runtime-profile-status',
          },
        ],
        stale_cursor: false,
        snapshot_required: false,
      });
      await vi.advanceTimersByTimeAsync(RUNTIME_PROFILE_UPDATE_REFRESH_DEBOUNCE_MS);
    });

    expect(getSnapshot).toHaveBeenCalledTimes(2);
    expect(screen.getByRole('button', { name: 'llama.cpp: Stopped after an error' })).toBeInTheDocument();
  });
});
