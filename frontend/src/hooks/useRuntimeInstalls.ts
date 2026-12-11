/**
 * The backend's runtime installations in progress (`list_runtime_installs`),
 * shared by every consumer in the renderer.
 *
 * Which installs are active is the backend's answer; this store only holds
 * the latest one. The backend offers no push stream for installation
 * progress, so the store reads it: often while an install runs and seldom
 * while none does. Reading starts with the first subscriber and stops with
 * the last, and an answer that arrives after reading stopped is dropped.
 *
 * When an install leaves the list, the store asks the backend how that
 * attempt ended. A failure is kept, with the backend's reason, until the
 * user dismisses it, so a failure seen from another page is not lost.
 */

import { useEffect, useSyncExternalStore } from 'react';
import { api, isAPIAvailable } from '../api/adapter';
import type { RuntimeInstallsResponse } from '../types/api-versions';
import type { InstallationProgress } from '../types/versions';
import { getLogger } from '../utils/logger';
import { isInstallationCancellation } from '../components/InstallDialogHelpers';
import { projectInstallationProgress } from './installationProgressTracking';

const logger = getLogger('useRuntimeInstalls');

/** How soon the list is read again while an install runs. */
export const ACTIVE_INSTALLS_POLL_MS = 1_000;
/** How soon the list is read again while nothing installs. */
export const IDLE_INSTALLS_POLL_MS = 5_000;

/** One runtime installation the backend reports in progress. */
export interface RuntimeInstallEntry {
  appId: string;
  tag: string;
  /** Null until the installer has recorded its first step. */
  progress: InstallationProgress | null;
}

/** A runtime installation that ended in failure, as the backend reported it. */
export interface RuntimeInstallFailure {
  appId: string;
  tag: string;
  /** The backend's reason. */
  error: string;
  /** When the attempt started; tells this attempt from a later one. */
  startedAt: string;
}

export interface RuntimeInstallsState {
  installs: readonly RuntimeInstallEntry[];
  /** Failed attempts not yet dismissed, newest last. */
  failures: readonly RuntimeInstallFailure[];
  /** True once the backend has answered. */
  loaded: boolean;
  /** Why the latest read failed; the last answer is kept meanwhile. */
  error: string | null;
}

const INITIAL_STATE: RuntimeInstallsState = { installs: [], failures: [], loaded: false, error: null };

let currentState: RuntimeInstallsState = INITIAL_STATE;
const listeners = new Set<() => void>();
let timer: ReturnType<typeof setTimeout> | null = null;
/** The read under way, with the generation it was started for. */
let flight: { promise: Promise<void>; generation: number } | null = null;
let rereadAfterFlight = false;
/** Bumped when reading stops, so an answer from before is not applied. */
let generation = 0;

export function projectRuntimeInstalls(response: RuntimeInstallsResponse): RuntimeInstallEntry[] {
  return response.installs.map((install) => ({
    appId: install.app_id,
    tag: install.tag,
    progress: install.progress ? projectInstallationProgress(install.progress) : null,
  }));
}

/**
 * How the attempt of `left` ended, from the backend's progress for its app:
 * a failure with its reason, or null for success, cancellation, a later
 * attempt or no answer.
 */
async function endedInFailure(left: RuntimeInstallEntry): Promise<RuntimeInstallFailure | null> {
  try {
    const response = await api.get_installation_progress(left.appId);
    const progress = response ? projectInstallationProgress(response) : null;
    if (!progress || progress.tag !== left.tag || !progress.completed_at || progress.success !== false) {
      return null;
    }
    const error = progress.error?.trim() || 'The installation failed.';
    if (isInstallationCancellation(new Error(error), false)) return null;
    return { appId: left.appId, tag: left.tag, error, startedAt: progress.started_at };
  } catch (caught) {
    logger.warn('Failed to read how a runtime install ended', {
      appId: left.appId,
      error: caught instanceof Error ? caught.message : String(caught),
    });
    return null;
  }
}

/** Keep failures of apps that are not installing again; add new ones. */
function mergeFailures(
  failures: readonly RuntimeInstallFailure[],
  installs: readonly RuntimeInstallEntry[],
  added: readonly RuntimeInstallFailure[]
): RuntimeInstallFailure[] {
  const replaced = new Set([...installs.map((install) => install.appId), ...added.map((failure) => failure.appId)]);
  return [...failures.filter((failure) => !replaced.has(failure.appId)), ...added];
}

function setState(next: RuntimeInstallsState) {
  currentState = next;
  for (const listener of listeners) {
    listener();
  }
}

function clearTimer() {
  if (timer) {
    clearTimeout(timer);
    timer = null;
  }
}

function schedule() {
  clearTimer();
  if (listeners.size === 0) return;
  const delay = currentState.installs.length > 0 ? ACTIVE_INSTALLS_POLL_MS : IDLE_INSTALLS_POLL_MS;
  timer = setTimeout(() => {
    timer = null;
    void refreshRuntimeInstalls();
  }, delay);
}

/**
 * Read the list now, for a change this renderer just caused (an install it
 * started or saw end). A read already under way is followed by one more.
 */
export function refreshRuntimeInstalls(): Promise<void> {
  if (listeners.size === 0) {
    return Promise.resolve();
  }
  if (flight && flight.generation === generation) {
    rereadAfterFlight = true;
    return flight.promise;
  }
  clearTimer();
  const readGeneration = generation;
  const read = async () => {
    try {
      if (!isAPIAvailable()) {
        setState({ ...currentState, error: 'The desktop backend is not available.' });
        return;
      }
      const response = await api.list_runtime_installs();
      if (readGeneration !== generation) return;
      const installs = projectRuntimeInstalls(response);
      const left = currentState.installs.filter(
        (previous) => !installs.some((install) => install.appId === previous.appId)
      );
      setState({
        installs,
        failures: mergeFailures(currentState.failures, installs, []),
        loaded: true,
        error: null,
      });
      if (left.length === 0) return;
      const ended = (await Promise.all(left.map(endedInFailure))).filter(
        (failure): failure is RuntimeInstallFailure => failure !== null
      );
      if (readGeneration !== generation || ended.length === 0) return;
      setState({
        ...currentState,
        failures: mergeFailures(currentState.failures, currentState.installs, ended),
      });
    } catch (caught) {
      if (readGeneration !== generation) return;
      const message = caught instanceof Error && caught.message.trim()
        ? caught.message
        : 'The runtime install list could not be read.';
      logger.warn('Failed to read runtime installs', { error: message });
      setState({ ...currentState, error: message });
    }
  };
  const current = {
    generation: readGeneration,
    promise: read().then(() => {
      if (flight === current) flight = null;
      if (readGeneration !== generation) return;
      if (rereadAfterFlight) {
        rereadAfterFlight = false;
        void refreshRuntimeInstalls();
        return;
      }
      schedule();
    }),
  };
  flight = current;
  return current.promise;
}

/** Forget a failed attempt the user has seen. */
export function dismissRuntimeInstallFailure(appId: string, startedAt: string) {
  const failures = currentState.failures.filter(
    (failure) => !(failure.appId === appId && failure.startedAt === startedAt)
  );
  if (failures.length !== currentState.failures.length) {
    setState({ ...currentState, failures });
  }
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      generation += 1;
      rereadAfterFlight = false;
      clearTimer();
    }
  };
}

function getSnapshot() {
  return currentState;
}

/** Test-only: forget the shared list so each test starts unread. */
export function resetRuntimeInstallsForTests() {
  generation += 1;
  clearTimer();
  flight = null;
  rereadAfterFlight = false;
  currentState = INITIAL_STATE;
  listeners.clear();
}

export function useRuntimeInstalls(): RuntimeInstallsState {
  const state = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  useEffect(() => {
    // The first subscriber starts reading; later ones share its schedule.
    if (!timer && !(flight && flight.generation === generation)) {
      void refreshRuntimeInstalls();
    }
  }, []);
  return state;
}

/** The install the backend reports for `appId`, if one runs. */
export function findRuntimeInstall(
  installs: readonly RuntimeInstallEntry[],
  appId: string | null | undefined
): RuntimeInstallEntry | null {
  if (!appId) return null;
  return installs.find((install) => install.appId === appId) ?? null;
}
