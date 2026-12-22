/**
 * The backend's runtime installations in progress and its last failed
 * attempt per app (`list_runtime_installs`), shared by every consumer in the
 * renderer.
 *
 * Which installs are active, and which failed, is the backend's answer; this
 * store only holds the latest one. A failure stays listed until the backend
 * drops it (a new attempt, or `dismissRuntimeInstallFailure`). The backend offers no push stream for installation
 * progress, so the store reads it: often while an install runs and seldom
 * while none does. Reading starts with the first subscriber and stops with
 * the last, and an answer that arrives after reading stopped is dropped.
 */

import { useEffect, useSyncExternalStore } from 'react';
import { api, isAPIAvailable } from '../api/adapter';
import type { RuntimeInstallsResponse } from '../types/api-versions';
import type { InstallationProgress } from '../types/versions';
import { getLogger } from '../utils/logger';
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

/** A runtime installation attempt the backend reports failed. */
export interface RuntimeInstallFailureEntry {
  appId: string;
  tag: string;
  /** When the attempt started; with `appId` it names the attempt to dismiss. */
  startedAt: string;
  /** Why it failed, in the backend's words. */
  error: string;
}

export interface RuntimeInstallsState {
  installs: readonly RuntimeInstallEntry[];
  failures: readonly RuntimeInstallFailureEntry[];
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

export function projectRuntimeInstallFailures(response: RuntimeInstallsResponse): RuntimeInstallFailureEntry[] {
  return response.failures.map((failure) => ({
    appId: failure.app_id,
    tag: failure.tag,
    startedAt: failure.started_at,
    error: failure.error,
  }));
}

function sameEntries<T>(a: readonly T[], b: readonly T[]): boolean {
  return a.length === b.length && JSON.stringify(a) === JSON.stringify(b);
}

/** Publish `next`, unless it says nothing new: an unchanged answer re-renders no one. */
function setState(next: RuntimeInstallsState) {
  if (
    next.loaded === currentState.loaded
    && next.error === currentState.error
    && sameEntries(next.installs, currentState.installs)
    && sameEntries(next.failures, currentState.failures)
  ) {
    return;
  }
  // An unchanged list keeps its reference, so its consumers' memos hold.
  currentState = {
    ...next,
    installs: sameEntries(next.installs, currentState.installs) ? currentState.installs : next.installs,
    failures: sameEntries(next.failures, currentState.failures) ? currentState.failures : next.failures,
  };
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
      setState({
        installs: projectRuntimeInstalls(response),
        failures: projectRuntimeInstallFailures(response),
        loaded: true,
        error: null,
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

/**
 * Ask the backend to forget a failed attempt, then read the list again so it
 * no longer shows. Resolves to null once the backend dismissed it, or to the
 * reason it did not (it keeps no such failure, or the request failed).
 */
export async function dismissRuntimeInstallFailure(appId: string, startedAt: string): Promise<string | null> {
  let reason: string | null;
  try {
    if (!isAPIAvailable()) {
      return 'The desktop backend is not available.';
    }
    const outcome = await api.dismiss_runtime_install_failure(appId, startedAt);
    reason = outcome.dismissed ? null : (outcome.reason ?? 'The backend kept the failure.');
  } catch (caught) {
    reason = caught instanceof Error && caught.message.trim()
      ? caught.message
      : 'The failure could not be dismissed.';
    logger.warn('Failed to dismiss a runtime install failure', { appId, error: reason });
  }
  await refreshRuntimeInstallsFromNow();
  return reason;
}

/**
 * Read the list with a read that starts now: a read already under way began
 * before the change this renderer just made, so its answer may not show it.
 */
async function refreshRuntimeInstallsFromNow(): Promise<void> {
  if (flight && flight.generation === generation) {
    await flight.promise;
  }
  await refreshRuntimeInstalls();
}

/** The install the backend reports for `appId`, if one runs. */
export function findRuntimeInstall(
  installs: readonly RuntimeInstallEntry[],
  appId: string | null | undefined
): RuntimeInstallEntry | null {
  if (!appId) return null;
  return installs.find((install) => install.appId === appId) ?? null;
}
