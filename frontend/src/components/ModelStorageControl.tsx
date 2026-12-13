/**
 * Where a model's files are stored, and moving them to another library
 * volume and back (ADR 0013). The backend checks every precondition (space,
 * links, unfinished downloads, offline volumes) and refuses with a reason;
 * this control shows the reason and the backend's progress.
 */
import { useState } from 'react';
import { modelsAPI } from '../api/models';
import {
  isMoveRunning,
  lastModelMove,
  modelLocation,
  PRIMARY_VOLUME_ID,
  refreshLibraryVolumes,
  useLibraryVolumes,
} from '../hooks/useLibraryVolumes';
import { formatGb } from './calm/format';

const BUTTON_CLASS =
  'rounded border border-[hsl(var(--border-default))] px-2 py-1 text-[hsl(var(--text-primary))] disabled:opacity-50';

interface ModelStorageControlProps {
  modelId: string;
  modelName: string;
}

function describe(cause: unknown, fallback: string): string {
  return cause instanceof Error && cause.message ? cause.message : fallback;
}

export function ModelStorageControl({ modelId, modelName }: ModelStorageControlProps) {
  const { report, error } = useLibraryVolumes();
  const [requesting, setRequesting] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);

  if (!report) {
    return error ? (
      <p className="mb-3 text-xs text-[hsl(var(--text-muted))]">
        Where this model is stored could not be read: {error}
      </p>
    ) : null;
  }

  const location = modelLocation(report, modelId);
  const running = report.moves.find((status) => status.model_id === modelId && isMoveRunning(status)) ?? null;
  const finished = lastModelMove(report, modelId);
  const archives = report.volumes.filter((volume) => volume.kind === 'archive');
  const isArchived = location !== null && location.state !== 'moving' && location.state !== 'interrupted';

  const request = async (volumeId: string) => {
    setRequesting(true);
    setRefusal(null);
    try {
      const outcome = await modelsAPI.moveModelToVolume(modelId, volumeId);
      if (outcome.result.outcome === 'refused') {
        setRefusal(outcome.result.reason);
      }
    } catch (cause) {
      setRefusal(describe(cause, 'The move could not be started.'));
    } finally {
      setRequesting(false);
      await refreshLibraryVolumes();
    }
  };

  const cancel = async () => {
    setRefusal(null);
    try {
      const outcome = await modelsAPI.cancelModelMove(modelId);
      if (outcome.result.outcome === 'refused') setRefusal(outcome.result.reason);
    } catch (cause) {
      setRefusal(describe(cause, 'The move could not be cancelled.'));
    } finally {
      await refreshLibraryVolumes();
    }
  };

  const whereText = location === null
    ? 'In the library'
    : location.state === 'moving'
      ? location.move?.direction === 'to_primary'
        ? `Moving back from ${location.volumeLabel}`
        : `Moving to ${location.volumeLabel}`
      : location.state === 'offline'
        ? `On ${location.volumeLabel}, which is offline`
        : location.state === 'interrupted'
          ? `A move to or from ${location.volumeLabel} stopped part way`
          : `On ${location.volumeLabel}`;

  return (
    <section
      aria-label={`Storage of ${modelName}`}
      className="mb-3 flex flex-col gap-2 text-xs text-[hsl(var(--text-secondary))]"
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">Stored</span>
        <span>{whereText}</span>
        {location?.reason && (
          <span className="text-[hsl(var(--text-muted))]">({location.reason})</span>
        )}
      </div>

      {running && (
        <div className="flex flex-wrap items-center gap-2">
          <div
            className="h-1.5 w-48 overflow-hidden rounded bg-[hsl(var(--surface-control))]"
            role="progressbar"
            aria-label={`Moving ${modelName}`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={location?.move?.percent ?? 0}
            aria-valuetext={`${running.phase}, ${location?.move?.percent ?? 0}%`}
          >
            <div
              className="h-full bg-[hsl(var(--launcher-accent-primary))]"
              style={{ width: `${location?.move?.percent ?? 0}%` }}
            />
          </div>
          <span>
            {running.phase === 'copying'
              ? `Copying ${formatGb(running.bytes_done)} of ${formatGb(running.bytes_total)}`
              : running.phase === 'verifying'
                ? (running.reason ?? 'Verifying the copy')
                : running.phase === 'switching'
                  ? 'Switching to the new copy'
                  : 'Removing the old copy'}
          </span>
          {(running.phase === 'copying' || running.phase === 'verifying') && (
            <button type="button" className={BUTTON_CLASS} onClick={() => void cancel()}>
              Cancel move
            </button>
          )}
        </div>
      )}

      {!running && (
        <div className="flex flex-wrap items-center gap-2">
          {location === null &&
            archives.map((volume) => (
              <button
                key={volume.volume_id}
                type="button"
                className={BUTTON_CLASS}
                disabled={requesting || volume.state !== 'online'}
                title={volume.state !== 'online' ? volume.offline_reason ?? 'Offline' : undefined}
                onClick={() => void request(volume.volume_id)}
              >
                Move to {volume.label}
              </button>
            ))}
          {location === null && archives.length === 0 && (
            <span className="text-[hsl(var(--text-muted))]">
              Add a library volume under Library maintenance to move models to another drive.
            </span>
          )}
          {isArchived && (
            <button
              type="button"
              className={BUTTON_CLASS}
              disabled={requesting || location.state !== 'online'}
              onClick={() => void request(PRIMARY_VOLUME_ID)}
            >
              Move back to the library
            </button>
          )}
        </div>
      )}

      {refusal && (
        <p role="alert" className="text-[hsl(var(--accent-error))]">
          Not moved: {refusal}
        </p>
      )}
      {!running && finished?.phase === 'failed' && (
        <p role="alert" className="text-[hsl(var(--accent-error))]">
          The last move failed: {finished.reason ?? 'no reason was given'}. The model was not changed.
        </p>
      )}
      <span role="status" className="sr-only">
        {!running && finished?.phase === 'completed' ? `Moved ${modelName}.` : ''}
      </span>
    </section>
  );
}
