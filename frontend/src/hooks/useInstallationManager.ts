/**
 * Owns app-scoped version installation actions and progress synchronization.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { api, isAPIAvailable } from '../api/adapter';
import type {
  InstallationProgress,
  InstallNetworkStatus,
  VersionInfo,
  VersionRelease,
} from '../types/versions';
import {
  createNetworkStatusState,
  type NetworkStatusState,
} from '../utils/networkStatusMonitor';
import { getLogger } from '../utils/logger';
import { APIError } from '../errors';
import {
  normalizeInstallationProgress,
  projectInstallationProgress,
  resetInstallationProgressTracking,
} from './installationProgressTracking';
import { useInstallationAccess } from './useInstallationAccess';
import { refreshRuntimeInstalls, type RuntimeInstallEntry } from './useRuntimeInstalls';

const logger = getLogger('useInstallationManager');
const INSTALLATION_POLL_INTERVAL_MS = 800;
const MAX_MISSING_PROGRESS_POLLS = 10;
/** Consecutive transport failures before the lifecycle ends with an error. */
export const MAX_CONSECUTIVE_PROGRESS_FAILURES = 6;
/** Upper bound for the backed-off delay between failing progress polls. */
const MAX_INSTALLATION_POLL_BACKOFF_MS = 10_000;

/** Delay before the next poll: the base cadence, doubled per consecutive failure. */
export function getInstallationPollDelay(consecutiveFailures: number): number {
  if (consecutiveFailures <= 0) return INSTALLATION_POLL_INTERVAL_MS;
  return Math.min(
    INSTALLATION_POLL_INTERVAL_MS * 2 ** consecutiveFailures,
    MAX_INSTALLATION_POLL_BACKOFF_MS
  );
}

function describeProgressFailure(error: unknown): string {
  return error instanceof Error && error.message.trim() ? error.message : 'Unknown error';
}

function buildLostContactProgress(
  tag: string,
  lastProgress: InstallationProgress | null,
  reason: string,
  failures: number
): InstallationProgress {
  const base: InstallationProgress = lastProgress ?? {
    tag,
    started_at: new Date().toISOString(),
    stage: 'resolving',
    stage_progress: 0,
    overall_progress: 0,
    current_item: null,
    download_speed: null,
    eta_seconds: null,
    total_size: null,
    downloaded_bytes: 0,
    dependency_count: null,
    completed_dependencies: 0,
    completed_items: [],
    error: null,
  };
  return {
    ...base,
    tag,
    download_active: false,
    download_speed: null,
    eta_seconds: null,
    completed_at: new Date().toISOString(),
    success: false,
    error: `Installation progress could not be read after ${failures} attempts (${reason}). `
      + 'The installation may still be running; refresh versions to check its state.',
  };
}

interface UseInstallationManagerOptions {
  appId?: string;
  enabled?: boolean;
  availableVersions: VersionRelease[];
  /**
   * The backend's install of this app (`list_runtime_installs`), if one
   * runs. It is followed even when this renderer did not start it, so
   * leaving the view or reloading does not lose it.
   */
  activeInstall?: RuntimeInstallEntry | null;
  onRefreshVersions: () => Promise<void>;
}

interface UseInstallationManagerResult {
  installingTag: string | null;
  installationProgress: InstallationProgress | null;
  installNetworkStatus: InstallNetworkStatus;
  switchVersion: (tag: string) => Promise<boolean>;
  installVersion: (tag: string, previewId?: string) => Promise<boolean>;
  cancelInstallation: () => Promise<boolean>;
  removeVersion: (tag: string) => Promise<boolean>;
  getVersionInfo: (tag: string) => Promise<VersionInfo | null>;
  openPath: (path: string) => Promise<boolean>;
  openActiveInstall: () => Promise<boolean>;
}

interface InstallationLifecycle {
  appId: string;
  generation: number;
  tag: string;
}

interface ProgressRequest {
  lifecycle: InstallationLifecycle;
  promise: Promise<boolean>;
}

/** An install attempt that a lifecycle here followed to its end. */
interface SettledAttempt {
  appId: string;
  tag: string;
  /** Every start time the attempt was seen with (its progress, the list's answer). */
  startedAt: readonly string[];
}

/** Whether `listed` names the settled attempt, or has no start to tell it apart by yet. */
function isSettledAttempt(settled: SettledAttempt | null, listed: RuntimeInstallEntry): boolean {
  if (!settled || settled.appId !== listed.appId || settled.tag !== listed.tag) return false;
  const startedAt = listed.progress?.started_at ?? null;
  return startedAt === null || settled.startedAt.includes(startedAt);
}

export function useInstallationManager({
  appId,
  enabled = true,
  availableVersions,
  activeInstall = null,
  onRefreshVersions,
}: UseInstallationManagerOptions): UseInstallationManagerResult {
  const resolvedAppId = appId ?? '';
  const isEnabled = enabled && resolvedAppId !== '';
  const [installingTag, setInstallingTag] = useState<string | null>(null);
  const [installationProgress, setInstallationProgress] = useState<InstallationProgress | null>(null);
  const [installNetworkStatus, setInstallNetworkStatus] = useState<InstallNetworkStatus>('idle');

  const pollTimeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const activeProgressRequestRef = useRef<ProgressRequest | null>(null);
  const generationRef = useRef(0);
  const mountedRef = useRef(true);
  const renderIdentityRef = useRef({ appId: resolvedAppId, enabled: isEnabled });
  const lastDownloadTagRef = useRef<string | null>(null);
  const lastStageRef = useRef<InstallationProgress['stage'] | null>(null);
  const lastDownloadSourceUrlRef = useRef<string | null>(null);
  const pendingInstallTagRef = useRef<string | null>(null);
  /** The install the current lifecycle follows, if any. */
  const followedTagRef = useRef<string | null>(null);
  const missingProgressPollsRef = useRef(0);
  const consecutiveProgressFailuresRef = useRef(0);
  const lastProgressRef = useRef<InstallationProgress | null>(null);
  const networkStateRef = useRef<NetworkStatusState>(createNetworkStatusState());
  const runPollRef = useRef<(lifecycle: InstallationLifecycle) => void>(() => {});
  const activeInstallRef = useRef<RuntimeInstallEntry | null>(activeInstall);
  /**
   * The attempt the last lifecycle followed to its end. A list answer read
   * before that end can still arrive and name it; it is not followed again.
   * A later attempt of the same tag has another start time and is followed.
   */
  const settledInstallRef = useRef<SettledAttempt | null>(null);
  /**
   * The list answer naming an install this renderer lost contact with. The
   * shared list keeps an unchanged answer, so only a newer answer (the
   * backend reachable and the install moving) follows it again.
   */
  const lostContactInstallRef = useRef<RuntimeInstallEntry | null>(null);
  activeInstallRef.current = activeInstall;

  renderIdentityRef.current = { appId: resolvedAppId, enabled: isEnabled };

  const { getVersionInfo, openActiveInstall, openPath } = useInstallationAccess({
    isEnabled,
    resolvedAppId,
  });

  const resetTracking = useCallback(() => {
    resetInstallationProgressTracking({
      lastDownloadTag: lastDownloadTagRef.current,
      lastStage: lastStageRef.current,
      lastDownloadSourceUrl: lastDownloadSourceUrlRef.current,
      networkState: networkStateRef.current,
    });
    lastDownloadTagRef.current = null;
    lastStageRef.current = null;
    lastDownloadSourceUrlRef.current = null;
    pendingInstallTagRef.current = null;
    missingProgressPollsRef.current = 0;
    consecutiveProgressFailuresRef.current = 0;
    lastProgressRef.current = null;
  }, []);

  const resetInstallState = useCallback(() => {
    followedTagRef.current = null;
    setInstallingTag(null);
    setInstallationProgress(null);
    setInstallNetworkStatus('idle');
    resetTracking();
  }, [resetTracking]);

  const stopInstallPolling = useCallback(() => {
    if (pollTimeoutRef.current) {
      clearTimeout(pollTimeoutRef.current);
      pollTimeoutRef.current = null;
    }
  }, []);

  const isCurrentLifecycle = useCallback((lifecycle: InstallationLifecycle) => {
    const renderIdentity = renderIdentityRef.current;
    return mountedRef.current
      && renderIdentity.enabled
      && renderIdentity.appId === lifecycle.appId
      && generationRef.current === lifecycle.generation;
  }, []);

  /** True while the hook still shows, enabled and mounted, the app of this render. */
  const showsThisApp = useCallback(() => {
    const renderIdentity = renderIdentityRef.current;
    return mountedRef.current && renderIdentity.enabled && renderIdentity.appId === resolvedAppId;
  }, [resolvedAppId]);

  const beginInstallationLifecycle = useCallback((tag: string): InstallationLifecycle => {
    generationRef.current += 1;
    stopInstallPolling();
    resetTracking();
    pendingInstallTagRef.current = tag;
    followedTagRef.current = tag;
    setInstallingTag(tag);
    setInstallationProgress(null);
    setInstallNetworkStatus('idle');
    return {
      appId: resolvedAppId,
      generation: generationRef.current,
      tag,
    };
  }, [resetTracking, resolvedAppId, stopInstallPolling]);

  const finishInstallationLifecycle = useCallback((
    lifecycle: InstallationLifecycle,
    terminalProgress?: InstallationProgress,
    /** False when this renderer lost contact; true when the backend ended or refused the attempt. */
    endedInBackend = Boolean(terminalProgress)
  ) => {
    if (!isCurrentLifecycle(lifecycle)) {
      return;
    }

    stopInstallPolling();
    generationRef.current += 1;
    // Only an attempt the backend reported ended is settled. One this
    // renderer lost contact with may still run, and the list follows it again.
    const listed = activeInstallRef.current;
    if (!endedInBackend && listed?.appId === lifecycle.appId) {
      lostContactInstallRef.current = listed;
    }
    if (terminalProgress && endedInBackend) {
      settledInstallRef.current = {
        appId: lifecycle.appId,
        tag: terminalProgress.tag || lifecycle.tag,
        startedAt: [
          terminalProgress.started_at,
          lastProgressRef.current?.started_at,
          listed?.tag === lifecycle.tag ? listed.progress?.started_at : undefined,
        ].filter((startedAt): startedAt is string => Boolean(startedAt)),
      };
    }
    resetTracking();
    followedTagRef.current = null;
    setInstallingTag(null);
    // Other surfaces (Downloads, the title bar) list installs from the backend.
    void refreshRuntimeInstalls();

    if (terminalProgress) {
      setInstallationProgress(terminalProgress);
      setInstallNetworkStatus(terminalProgress.success ? 'idle' : 'failed');
      return;
    }

    setInstallationProgress(null);
    setInstallNetworkStatus('idle');
  }, [isCurrentLifecycle, resetTracking, stopInstallPolling]);

  const requestInstallationProgress = useCallback(async (
    lifecycle: InstallationLifecycle
  ): Promise<boolean> => {
    if (!isCurrentLifecycle(lifecycle) || !isAPIAvailable()) {
      return false;
    }

    const activeRequest = activeProgressRequestRef.current;
    if (activeRequest) {
      if (
        activeRequest.lifecycle.appId === lifecycle.appId
        && activeRequest.lifecycle.generation === lifecycle.generation
      ) {
        return activeRequest.promise;
      }

      await activeRequest.promise;
      if (!isCurrentLifecycle(lifecycle)) {
        return false;
      }

      const replacementRequest = activeProgressRequestRef.current;
      if (replacementRequest) {
        return replacementRequest.promise;
      }
    }

    const promise = (async () => {
      try {
        const response = await api.get_installation_progress(lifecycle.appId);
        if (!isCurrentLifecycle(lifecycle)) {
          return false;
        }
        consecutiveProgressFailuresRef.current = 0;
        const progress = response ? projectInstallationProgress(response) : null;

        if (progress && !progress.completed_at) {
          pendingInstallTagRef.current = progress.tag || lifecycle.tag;
          followedTagRef.current = progress.tag || lifecycle.tag;
          missingProgressPollsRef.current = 0;
          setInstallingTag(progress.tag || lifecycle.tag);

          const trackerState = {
            lastDownloadTag: lastDownloadTagRef.current,
            lastStage: lastStageRef.current,
            lastDownloadSourceUrl: lastDownloadSourceUrlRef.current,
            networkState: networkStateRef.current,
          };
          const { adjustedProgress, networkStatus } = normalizeInstallationProgress(
            progress,
            availableVersions,
            trackerState,
            Date.now()
          );
          lastDownloadTagRef.current = trackerState.lastDownloadTag;
          lastStageRef.current = trackerState.lastStage;
          lastDownloadSourceUrlRef.current = trackerState.lastDownloadSourceUrl;
          lastProgressRef.current = adjustedProgress;
          setInstallationProgress(adjustedProgress);
          setInstallNetworkStatus(networkStatus);
          return true;
        }

        if (progress?.completed_at) {
          const trackerState = {
            lastDownloadTag: lastDownloadTagRef.current,
            lastStage: lastStageRef.current,
            lastDownloadSourceUrl: lastDownloadSourceUrlRef.current,
            networkState: networkStateRef.current,
          };
          const { adjustedProgress } = normalizeInstallationProgress(
            progress,
            availableVersions,
            trackerState,
            Date.now()
          );
          lastDownloadTagRef.current = trackerState.lastDownloadTag;
          lastStageRef.current = trackerState.lastStage;
          lastDownloadSourceUrlRef.current = trackerState.lastDownloadSourceUrl;

          if (progress.success) {
            await onRefreshVersions();
            if (!isCurrentLifecycle(lifecycle)) {
              return false;
            }
          }

          finishInstallationLifecycle(lifecycle, adjustedProgress);
          return false;
        }

        if (
          !progress?.completed_at
          && pendingInstallTagRef.current
          && missingProgressPollsRef.current < MAX_MISSING_PROGRESS_POLLS
        ) {
          missingProgressPollsRef.current += 1;
          setInstallingTag(pendingInstallTagRef.current);
          return true;
        }

        if (pendingInstallTagRef.current) {
          await onRefreshVersions();
          if (!isCurrentLifecycle(lifecycle)) {
            return false;
          }
        }
        finishInstallationLifecycle(lifecycle);
        return false;
      } catch (error) {
        if (!isCurrentLifecycle(lifecycle)) {
          return false;
        }
        if (error instanceof APIError) {
          logger.error('API error fetching installation progress', {
            error: error.message,
            endpoint: error.endpoint,
          });
        } else if (error instanceof Error) {
          logger.error('Unexpected error fetching installation progress', { error: error.message });
        } else {
          logger.error('Unknown error fetching installation progress', { error });
        }
        consecutiveProgressFailuresRef.current += 1;
        const failures = consecutiveProgressFailuresRef.current;
        if (failures >= MAX_CONSECUTIVE_PROGRESS_FAILURES) {
          logger.error('Stopping installation progress polling after repeated failures', {
            failures,
            tag: lifecycle.tag,
          });
          finishInstallationLifecycle(lifecycle, buildLostContactProgress(
            pendingInstallTagRef.current ?? lifecycle.tag,
            lastProgressRef.current,
            describeProgressFailure(error),
            failures
          ), false);
          return false;
        }
        setInstallNetworkStatus('failed');
        return true;
      }
    })();

    const request: ProgressRequest = { lifecycle, promise };
    activeProgressRequestRef.current = request;
    try {
      return await promise;
    } finally {
      if (activeProgressRequestRef.current === request) {
        activeProgressRequestRef.current = null;
      }
    }
  }, [availableVersions, finishInstallationLifecycle, isCurrentLifecycle, onRefreshVersions]);

  const scheduleNextPoll = useCallback((lifecycle: InstallationLifecycle) => {
    if (!isCurrentLifecycle(lifecycle)) {
      return;
    }
    stopInstallPolling();
    pollTimeoutRef.current = setTimeout(() => {
      pollTimeoutRef.current = null;
      runPollRef.current(lifecycle);
    }, getInstallationPollDelay(consecutiveProgressFailuresRef.current));
  }, [isCurrentLifecycle, stopInstallPolling]);

  runPollRef.current = (lifecycle) => {
    void requestInstallationProgress(lifecycle).then((shouldContinue) => {
      if (shouldContinue && isCurrentLifecycle(lifecycle)) {
        scheduleNextPoll(lifecycle);
      }
    });
  };

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      generationRef.current += 1;
      stopInstallPolling();
    };
  }, [stopInstallPolling]);

  useEffect(() => {
    generationRef.current += 1;
    stopInstallPolling();
    resetInstallState();
  }, [isEnabled, resetInstallState, resolvedAppId, stopInstallPolling]);

  // Follow the backend's install of this app when nothing here follows one:
  // after a reload, on returning to the view, or after a refused start.
  useEffect(() => {
    if (
      !isEnabled
      || !activeInstall
      || activeInstall.appId !== resolvedAppId
      || installingTag !== null
      || pendingInstallTagRef.current === activeInstall.tag
      || isSettledAttempt(settledInstallRef.current, activeInstall)
      || lostContactInstallRef.current === activeInstall
    ) {
      return;
    }
    const lifecycle = beginInstallationLifecycle(activeInstall.tag);
    runPollRef.current(lifecycle);
  }, [activeInstall, beginInstallationLifecycle, installingTag, isEnabled, resolvedAppId]);

  const switchVersion = useCallback(async (tag: string) => {
    if (!isAPIAvailable() || !isEnabled) {
      throw new APIError('API not available', 'switch_version');
    }

    try {
      const result = await api.switch_version(tag, resolvedAppId);
      if (!result.success) {
        throw new APIError('Failed to switch version', 'switch_version');
      }
      await onRefreshVersions();
      return true;
    } catch (error) {
      if (error instanceof APIError) {
        logger.error('API error switching version', { error: error.message, endpoint: error.endpoint, tag });
      } else if (error instanceof Error) {
        logger.error('Unexpected error switching version', { error: error.message, tag });
      } else {
        logger.error('Unknown error switching version', { error, tag });
      }
      throw error;
    }
  }, [isEnabled, onRefreshVersions, resolvedAppId]);

  const installVersion = useCallback(async (tag: string, previewId?: string) => {
    if (!isAPIAvailable() || !isEnabled) {
      throw new APIError('API not available', 'install_version');
    }

    // While an install of this app is followed, ask first: the backend
    // decides, and a refusal (of this version or another) must leave the
    // running install's progress shown. With nothing followed, show the
    // start at once and take it back if the backend refuses.
    const lifecycle = followedTagRef.current === null ? beginInstallationLifecycle(tag) : null;

    try {
      const result = await api.install_version(tag, resolvedAppId, previewId);
      if (!result.success) {
        throw new APIError(result.error || 'Failed to install version', 'install_version');
      }
      if (lifecycle !== null) {
        runPollRef.current(lifecycle);
      } else if (showsThisApp()) {
        // Accepted, so the install followed before has ended in the backend.
        // This attempt's progress takes its place; refresh the versions that
        // end may have installed, which its own poll no longer will.
        void Promise.resolve().then(onRefreshVersions).catch((error: unknown) => {
          logger.error('Failed to refresh versions after an install ended', { error, tag });
        });
        runPollRef.current(beginInstallationLifecycle(tag));
      }
      // Another app shown now follows this install from the list on return.
      void refreshRuntimeInstalls();
      return true;
    } catch (error) {
      if (lifecycle !== null) {
        // The start is taken back; nothing was lost contact with or settled.
        finishInstallationLifecycle(lifecycle, undefined, true);
      }
      if (error instanceof APIError) {
        logger.error('API error installing version', { error: error.message, endpoint: error.endpoint, tag });
      } else if (error instanceof Error) {
        logger.error('Unexpected error installing version', { error: error.message, tag });
      } else {
        logger.error('Unknown error installing version', { error, tag });
      }
      throw error;
    }
  }, [
    beginInstallationLifecycle,
    finishInstallationLifecycle,
    isEnabled,
    onRefreshVersions,
    resolvedAppId,
    showsThisApp,
  ]);

  const cancelInstallation = useCallback(async () => {
    if (!isAPIAvailable() || !isEnabled) {
      throw new APIError('API not available', 'cancel_installation');
    }

    const result = await api.cancel_installation(resolvedAppId);
    if (!result.success) {
      throw new APIError('Failed to cancel installation', 'cancel_installation');
    }
    return true;
  }, [isEnabled, resolvedAppId]);

  const removeVersion = useCallback(async (tag: string) => {
    if (!isAPIAvailable() || !isEnabled) {
      throw new APIError('API not available', 'remove_version');
    }

    try {
      const result = await api.remove_version(tag, resolvedAppId);
      if (!result.success) {
        throw new APIError('Failed to remove version', 'remove_version');
      }
      await onRefreshVersions();
      return true;
    } catch (error) {
      if (error instanceof APIError) {
        logger.error('API error removing version', { error: error.message, endpoint: error.endpoint, tag });
      } else if (error instanceof Error) {
        logger.error('Unexpected error removing version', { error: error.message, tag });
      } else {
        logger.error('Unknown error removing version', { error, tag });
      }
      throw error;
    }
  }, [isEnabled, onRefreshVersions, resolvedAppId]);

  return {
    installingTag,
    installationProgress,
    installNetworkStatus,
    switchVersion,
    installVersion,
    cancelInstallation,
    removeVersion,
    getVersionInfo,
    openPath,
    openActiveInstall,
  };
}
