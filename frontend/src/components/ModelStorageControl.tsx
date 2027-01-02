/**
 * Which library volume a model's files are stored on, and moving them to
 * another volume (ADR 0013). The backend checks every precondition (space,
 * links, unfinished downloads, offline volumes) and refuses with a reason;
 * this control shows the reason and the backend's progress.
 */
import { useState } from 'react';
import { modelsAPI } from '../api/models';
import {
  isMoveRunning,
  lastModelMove,
  modelLocation,
  offlineHeadline,
  PRIMARY_VOLUME_ID,
  primaryVolumeLabel,
  refreshLibraryVolumes,
  useLibraryVolumes,
} from '../hooks/useLibraryVolumes';
import { formatGb } from './calm/format';
import { UnfinishedChange } from './UnfinishedChange';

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
  const primaryLabel = primaryVolumeLabel(report);
  const hasAdditionalVolumes = report.volumes.some((volume) => volume.kind === 'additional');
  // A model that is moving or stopped part way offers no move; otherwise every
  // other online volume is offered and the backend accepts or refuses it.
  const canOfferMoves = location === null || location.state === 'online' || location.state === 'offline';
  const currentVolumeId = location?.volumeId ?? PRIMARY_VOLUME_ID;
  const moveTargets = report.volumes.filter(
    (volume) => volume.volume_id !== currentVolumeId && volume.state === 'online',
  );
  // While the model's own volume is offline its files cannot be read.
  const filesReadable = location === null || location.state === 'online';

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
    ? `Stored on ${primaryLabel}`
    : location.state === 'moving'
      ? `Moving to ${location.move?.targetLabel ?? location.volumeLabel}`
      : location.state === 'offline'
        ? offlineHeadline(location.volumeLabel, location.offlineCategory)
        : location.state === 'interrupted'
          ? `A move to or from ${location.volumeLabel} stopped part way`
          : `Stored on ${location.volumeLabel}`;

  return (
    <section
      aria-label={`Storage of ${modelName}`}
      className="mb-3 flex flex-col gap-2 text-xs text-[hsl(var(--text-secondary))]"
    >
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium">{whereText}</span>
        {location?.reason && (
          <span className="text-[hsl(var(--text-muted))]">({location.reason})</span>
        )}
      </div>

      {location?.changesRefused && (
        <p className="text-[hsl(var(--accent-warning))]">
          {location.deletionRefused
            ? "Its details can't be changed, and it can't be deleted, "
            : "Its details can't be changed "}
          {/* Why a drive is away is said above. */}
          {location.changesRefused.code === 'volume_offline' && location.state === 'offline'
            ? `until ${location.volumeLabel} is back.`
            : `now: ${location.changesRefused.reason}`}
          {location.changesRefused.code === 'records_diverged' && '. Choose under Library maintenance → Library volumes.'}
        </p>
      )}

      <UnfinishedChange modelId={modelId} modelName={modelName} report={report} />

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

      {!running && canOfferMoves && report.opened_alone == null && (
        <div className="flex flex-wrap items-center gap-2">
          {moveTargets.map((volume) => (
            <button
              key={volume.volume_id}
              type="button"
              className={BUTTON_CLASS}
              disabled={requesting || !filesReadable}
              onClick={() => void request(volume.volume_id)}
            >
              Move to {volume.label}
            </button>
          ))}
          {!hasAdditionalVolumes && (
            <span className="text-[hsl(var(--text-muted))]">
              Add a library volume under Library maintenance to move models to another drive.
            </span>
          )}
          {hasAdditionalVolumes && moveTargets.length === 0 && (
            <span className="text-[hsl(var(--text-muted))]">No other library volume is connected.</span>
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
