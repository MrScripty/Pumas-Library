/**
 * The backend's runtime installations in progress (`list_runtime_installs`),
 * shared by every consumer in the renderer.
 *
 * Which installs are active is the backend's answer; this store only holds
 * the latest one. The backend offers no push stream for installation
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

export interface RuntimeInstallsState {
  installs: readonly RuntimeInstallEntry[];
  /** True once the backend has answered. */
  loaded: boolean;
  /** Why the latest read failed; the last answer is kept meanwhile. */
  error: string | null;
}

const INITIAL_STATE: RuntimeInstallsState = { installs: [], loaded: false, error: null };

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

function sameInstalls(a: readonly RuntimeInstallEntry[], b: readonly RuntimeInstallEntry[]): boolean {
  return a.length === b.length && JSON.stringify(a) === JSON.stringify(b);
}

/** Publish `next`, unless it says nothing new: an unchanged answer re-renders no one. */
function setState(next: RuntimeInstallsState) {
  if (
    next.loaded === currentState.loaded
    && next.error === currentState.error
    && sameInstalls(next.installs, currentState.installs)
  ) {
    return;
  }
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
      setState({ installs: projectRuntimeInstalls(response), loaded: true, error: null });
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

/** The install the backend reports for `appId`, if one runs. */
export function findRuntimeInstall(
  installs: readonly RuntimeInstallEntry[],
  appId: string | null | undefined
): RuntimeInstallEntry | null {
  if (!appId) return null;
  return installs.find((install) => install.appId === appId) ?? null;
}
