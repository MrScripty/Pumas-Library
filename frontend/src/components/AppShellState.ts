import type { LauncherUpdateState } from '../hooks/useLauncherUpdates';
import type { StatusResponse } from '../types/api-system';

export interface AppRunningState {
  ollamaRunning: boolean;
  torchRunning: boolean;
}

/** Process flags the backend status reports for the engines the shell starts itself. */
export function getAppRunningState(status: StatusResponse | null | undefined): AppRunningState {
  return {
    ollamaRunning: status?.ollama_running ?? false,
    torchRunning: status?.torch_running ?? false,
  };
}

export function getLauncherLatestVersion(
  launcherUpdateState: LauncherUpdateState | null
): string | null {
  return launcherUpdateState?.latestVersion ?? null;
}
