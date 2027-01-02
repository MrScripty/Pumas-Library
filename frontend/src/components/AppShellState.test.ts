import { describe, expect, it } from 'vitest';
import type { StatusResponse } from '../types/api-system';
import { getAppRunningState, getLauncherLatestVersion } from './AppShellState';

function createStatus(overrides: Partial<StatusResponse> = {}): StatusResponse {
  return {
    success: true,
    version: '1.0.0',
    message: 'Ready',
    ollama_running: false,
    torch_running: false,
    last_launch_error: null,
    last_launch_log: null,
    ...overrides,
  };
}

describe('AppShellState', () => {
  it('projects only supported process flags', () => {
    expect(getAppRunningState(createStatus({ torch_running: true }))).toEqual({
      torchRunning: true,
    });
    expect(getAppRunningState(null)).toEqual({ torchRunning: false });
  });

  it('reads the latest launcher version when an update check reported one', () => {
    expect(getLauncherLatestVersion(null)).toBeNull();
    expect(getLauncherLatestVersion({ latestVersion: 'v0.9.0' } as never)).toBe('v0.9.0');
  });
});
