import type { LauncherUpdateState } from '../hooks/useLauncherUpdates';
import type { StatusResponse } from '../types/api-system';

export interface AppRunningState {
  torchRunning: boolean;
}

/** Process flags the backend status reports for the engines the shell starts itself. */
export function getAppRunningState(status: StatusResponse | null | undefined): AppRunningState {
  return {
    torchRunning: status?.torch_running ?? false,
  };
}

export function getLauncherLatestVersion(
  launcherUpdateState: LauncherUpdateState | null
): string | null {
  return launcherUpdateState?.latestVersion ?? null;
}
