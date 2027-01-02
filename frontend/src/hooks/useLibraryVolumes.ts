/**
 * The backend's library-volumes report (ADR 0013), shared by every view that
 * shows where a model is stored. The backend decides everything; this store
 * only holds the last report and reads it again:
 *
 * - when a view first subscribes and when the window regains focus;
 * - after a volume or move action;
 * - every second while a move runs, or models of an earlier release are being
 *   completed (the report is pull-based, like conversion progress);
 * - while a person sees found drives: every second during a search, and every
 *   few seconds otherwise, because the backend notices connected drives by
 *   itself. Each read visits the drives in use, so it stops when nobody looks.
 */
import { useEffect, useSyncExternalStore } from 'react';
import type { LibraryVolumesOutcome, OpenFoundLibraryVolumeOutcome } from '@pumas/desktop-contract';
import { modelsAPI } from '../api/models';

export type LibraryVolumesReport = LibraryVolumesOutcome['report'];
export type LibraryVolume = LibraryVolumesReport['volumes'][number];
export type ModelPlacement = LibraryVolumesReport['placements'][number];
export type ModelMoveStatus = LibraryVolumesReport['moves'][number];
export type LibraryVolumeIssue = LibraryVolumesReport['issues'][number];

export type FoundVolume = LibraryVolumesReport['found'][number];
export type FoundVolumeContents = Extract<
  OpenFoundLibraryVolumeOutcome['result'],
  { outcome: 'opened' }
>['contents'];

export const PRIMARY_VOLUME_ID = 'primary';
const RUNNING_POLL_MS = 1000;
const DRIVES_POLL_MS = 5000;

export interface LibraryVolumesSnapshot {
  report: LibraryVolumesReport | null;
  error: string | null;
}

let snapshot: LibraryVolumesSnapshot = { report: null, error: null };
const listeners = new Set<() => void>();
let drivesViews = 0;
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
  const { report } = snapshot;
  const moving =
    (report?.moves.some(isMoveRunning) ?? false) ||
    (report?.volumes.some((volume) => volume.completing?.current != null) ?? false);
  const searching = drivesViews > 0 && report?.found_search.state === 'searching';
  if (listeners.size > 0 && (moving || drivesViews > 0)) {
    pollTimer = setTimeout(
      () => {
        pollTimer = null;
        // A minimised window shows no drives.
        if (!moving && document.hidden) schedulePoll();
        else void refreshLibraryVolumes();
      },
      moving || searching ? RUNNING_POLL_MS : DRIVES_POLL_MS
    );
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

/** Read the report after an action: one already being read may not show it. */
export async function refreshAfterAction(): Promise<void> {
  if (inFlight) await inFlight;
  await refreshLibraryVolumes();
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
  drivesViews = 0;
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

/**
 * [`useLibraryVolumes`] for a view that shows found drives as they come and
 * go, while `isShown`: a mounted view may be hidden.
 */
export function useLibraryVolumesAndDrives(isShown: boolean): LibraryVolumesSnapshot {
  useEffect(() => {
    if (!isShown) return undefined;
    drivesViews += 1;
    void refreshLibraryVolumes();
    return () => {
      drivesViews -= 1;
      schedulePoll();
    };
  }, [isShown]);
  return useLibraryVolumes();
}

/** Where one model is, as rows and details show it. */
export interface ModelLocationView {
  volumeId: string;
  volumeLabel: string;
  state: ModelPlacement['state'];
  reason: string | null;
  /** The backend's kind of offline (not connected, or unusable), when it is. */
  offlineCategory: LibraryVolume['offline_category'] | null;
  /** Why the model's details cannot be changed now. */
  changesRefused: ModelPlacement['changes_refused'] | null;
  /** Whether it cannot be deleted now either. */
  deletionRefused: boolean;
  /** The running move of this model, if any. */
  move: {
    direction: ModelMoveStatus['direction'];
    phase: ModelMoveStatus['phase'];
    percent: number;
    /** The volume the files are moving to. */
    targetLabel: string;
  } | null;
}

function volumeLabel(report: LibraryVolumesReport, volumeId: string): string {
  return report.volumes.find((volume) => volume.volume_id === volumeId)?.label ?? 'another volume';
}

/** The primary volume's label: the volume holding the library's records. */
export function primaryVolumeLabel(report: LibraryVolumesReport): string {
  return volumeLabel(report, PRIMARY_VOLUME_ID);
}

type OfflineCategory = LibraryVolume['offline_category'] | null | undefined;

/**
 * The backend decides which kind of offline a volume is (`offline_category`);
 * this only words it. A volume reported offline without a category (an older
 * backend) reads as not connected.
 */
function isUnusable(category: OfflineCategory): boolean {
  return category === 'unusable';
}

/**
 * The short line for a model whose volume is offline. The backend's reason,
 * which says more, is shown beside it.
 */
export function offlineHeadline(label: string, category: OfflineCategory): string {
  return isUnusable(category) ? `Offline: ${label} can't be used right now` : `Offline: ${label} isn't connected`;
}

/** The state of an offline volume where its name is already shown. */
export function offlineState(category: OfflineCategory): string {
  return isUnusable(category) ? "Offline: can't be used right now" : 'Offline: not connected';
}

function percentOf(status: ModelMoveStatus): number {
  if (status.bytes_total <= 0) return 0;
  return Math.min(100, Math.max(0, Math.round((status.bytes_done / status.bytes_total) * 100)));
}

/**
 * The location of a model whose files are not wholly on the primary volume,
 * or that is moving or stopped part way. `null` for a model wholly on the
 * primary volume with no move.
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
      offlineCategory: null,
      changesRefused: null,
      deletionRefused: false,
      move: {
        direction: running.direction,
        phase: running.phase,
        percent: percentOf(running),
        targetLabel:
          running.direction === 'to_primary'
            ? primaryVolumeLabel(report)
            : volumeLabel(report, running.volume_id),
      },
    };
  }
  const interrupted = report.moves.find((status) => status.model_id === modelId && status.phase === 'interrupted');
  if (interrupted && placement?.state !== 'online') {
    return {
      volumeId: interrupted.volume_id,
      volumeLabel: volumeLabel(report, interrupted.volume_id),
      state: 'interrupted',
      reason: interrupted.reason ?? null,
      offlineCategory: null,
      changesRefused: placement?.changes_refused ?? null,
      deletionRefused: placement?.deletion_refused != null,
      move: null,
    };
  }
  if (!placement) return null;
  const home = report.volumes.find((volume) => volume.volume_id === placement.volume_id);
  return {
    volumeId: placement.volume_id,
    volumeLabel: volumeLabel(report, placement.volume_id),
    state: placement.state,
    reason: placement.reason ?? null,
    offlineCategory: placement.state === 'offline' ? (home?.offline_category ?? null) : null,
    changesRefused: placement.changes_refused ?? null,
    deletionRefused: placement.deletion_refused != null,
    move: null,
  };
}

/** The latest finished move of a model in this session, if any. */
export function lastModelMove(report: LibraryVolumesReport | null, modelId: string): ModelMoveStatus | null {
  const moves = report?.moves.filter((status) => status.model_id === modelId && !isMoveRunning(status)) ?? [];
  return moves.at(-1) ?? null;
}
