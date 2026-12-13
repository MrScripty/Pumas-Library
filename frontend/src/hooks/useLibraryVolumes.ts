/**
 * The backend's library-volumes report (ADR 0013), shared by every view that
 * shows where a model is stored. The backend decides everything; this store
 * only holds the last report and reads it again:
 *
 * - when a view first subscribes and when the window regains focus;
 * - after a volume or move action;
 * - every second while a move runs (the report is pull-based, like
 *   conversion progress).
 */
import { useEffect, useSyncExternalStore } from 'react';
import type { LibraryVolumesOutcome } from '@pumas/desktop-contract';
import { modelsAPI } from '../api/models';

export type LibraryVolumesReport = LibraryVolumesOutcome['report'];
export type LibraryVolume = LibraryVolumesReport['volumes'][number];
export type ModelPlacement = LibraryVolumesReport['placements'][number];
export type ModelMoveStatus = LibraryVolumesReport['moves'][number];
export type LibraryVolumeIssue = LibraryVolumesReport['issues'][number];

export const PRIMARY_VOLUME_ID = 'primary';
const MOVE_POLL_MS = 1000;

export interface LibraryVolumesSnapshot {
  report: LibraryVolumesReport | null;
  error: string | null;
}

let snapshot: LibraryVolumesSnapshot = { report: null, error: null };
const listeners = new Set<() => void>();
let pollTimer: ReturnType<typeof setTimeout> | null = null;
let inFlight: Promise<void> | null = null;

function emit() {
  for (const listener of listeners) listener();
}

/** A move still copying, verifying, switching or cleaning. */
export function isMoveRunning(status: ModelMoveStatus): boolean {
  return !['completed', 'failed', 'cancelled', 'interrupted'].includes(status.phase);
}

function schedulePoll() {
  if (pollTimer) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
  if (listeners.size > 0 && snapshot.report?.moves.some(isMoveRunning)) {
    pollTimer = setTimeout(() => {
      pollTimer = null;
      void refreshLibraryVolumes();
    }, MOVE_POLL_MS);
  }
}

/** Read the report again; concurrent callers share one read. */
export function refreshLibraryVolumes(): Promise<void> {
  if (inFlight) return inFlight;
  inFlight = (async () => {
    try {
      const outcome = await modelsAPI.listLibraryVolumes();
      snapshot = { report: outcome.report, error: null };
    } catch (cause) {
      snapshot = {
        report: snapshot.report,
        error: cause instanceof Error && cause.message ? cause.message : 'Library volumes could not be read.',
      };
    } finally {
      inFlight = null;
      emit();
      schedulePoll();
    }
  })();
  return inFlight;
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0 && pollTimer) {
      clearTimeout(pollTimer);
      pollTimer = null;
    }
  };
}

function getSnapshot() {
  return snapshot;
}

/** Test seam: forget the shared report between tests. */
export function resetLibraryVolumesStoreForTests() {
  if (pollTimer) clearTimeout(pollTimer);
  pollTimer = null;
  inFlight = null;
  snapshot = { report: null, error: null };
  listeners.clear();
}

export function useLibraryVolumes(): LibraryVolumesSnapshot {
  const current = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  useEffect(() => {
    void refreshLibraryVolumes();
    const onFocus = () => void refreshLibraryVolumes();
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, []);
  return current;
}

/** Where one model is, as rows and details show it. */
export interface ModelLocationView {
  volumeId: string;
  volumeLabel: string;
  state: ModelPlacement['state'];
  reason: string | null;
  /** The running move of this model, if any. */
  move: {
    direction: ModelMoveStatus['direction'];
    phase: ModelMoveStatus['phase'];
    percent: number;
  } | null;
}

function volumeLabel(report: LibraryVolumesReport, volumeId: string): string {
  return report.volumes.find((volume) => volume.volume_id === volumeId)?.label ?? 'another volume';
}

function percentOf(status: ModelMoveStatus): number {
  if (status.bytes_total <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((status.bytes_done / status.bytes_total) * 100)));
}

/**
 * The location of a model that is not plainly in the library: archived,
 * offline, moving or stopped part way. `null` for a model wholly in the
 * library with no move.
 */
export function modelLocation(report: LibraryVolumesReport | null, modelId: string): ModelLocationView | null {
  if (!report) return null;
  const placement = report.placements.find((entry) => entry.model_id === modelId);
  const running = report.moves.find((status) => status.model_id === modelId && isMoveRunning(status));
  if (running) {
    return {
      volumeId: running.volume_id,
      volumeLabel: volumeLabel(report, running.volume_id),
      state: 'moving',
      reason: null,
      move: { direction: running.direction, phase: running.phase, percent: percentOf(running) },
    };
  }
  const interrupted = report.moves.find((status) => status.model_id === modelId && status.phase === 'interrupted');
  if (interrupted && placement?.state !== 'online') {
    return {
      volumeId: interrupted.volume_id,
      volumeLabel: volumeLabel(report, interrupted.volume_id),
      state: 'interrupted',
      reason: interrupted.reason ?? null,
      move: null,
    };
  }
  if (!placement) return null;
  return {
    volumeId: placement.volume_id,
    volumeLabel: volumeLabel(report, placement.volume_id),
    state: placement.state,
    reason: placement.reason ?? null,
    move: null,
  };
}

/** The latest finished move of a model in this session, if any. */
export function lastModelMove(report: LibraryVolumesReport | null, modelId: string): ModelMoveStatus | null {
  const moves = report?.moves.filter((status) => status.model_id === modelId && !isMoveRunning(status)) ?? [];
  return moves.at(-1) ?? null;
}
