/**
 * Library volumes (ADR 0013 and 0019), a storage setting: the primary volume,
 * which lists every model, and folders on other drives registered to hold
 * whole models. The backend finds each by its filesystem, reports it
 * offline with a reason when it is away, and refuses registrations and
 * removals with reasons. Drives it found and does not use follow below.
 */
import { useState, type ComponentProps } from 'react';
import { HardDrive } from 'lucide-react';
import { modelsAPI } from '../api/models';
import {
  offlineState,
  refreshAfterAction,
  useLibraryVolumesAndDrives,
  type LibraryVolume,
  type LibraryVolumeIssue,
} from '../hooks/useLibraryVolumes';
import { FoundLibraryVolumes } from './FoundLibraryVolumes';
import { ForgetVolume, ForgottenVolume } from './ForgetVolume';
import { VolumeRecords } from './VolumeRecords';
import { formatGb } from './calm/format';

const FIELD_CLASS = 'flex w-full items-center gap-1 sm:w-auto';
const INPUT_CLASS =
  'min-w-0 flex-1 rounded border border-[hsl(var(--border-default))] bg-[hsl(var(--surface-control))] px-2 py-1 text-xs text-[hsl(var(--text-primary))]';

function describe(cause: unknown, fallback: string): string {
  return cause instanceof Error && cause.message ? cause.message : fallback;
}

function issueText(issue: LibraryVolumeIssue): string {
  const size = issue.bytes != null && issue.bytes > 0 ? ` (${formatGb(issue.bytes)})` : '';
  return `${issue.reason}${size}`;
}

function spaceText(volume: LibraryVolume): string {
  if (volume.available_bytes == null || volume.total_bytes == null) return '';
  return `${formatGb(volume.available_bytes)} free of ${formatGb(volume.total_bytes)}`;
}

/** `isShown` is false while the panel is mounted but hidden. */
export function LibraryVolumesPanel({ isShown }: { isShown: boolean }) {
  const { report, error } = useLibraryVolumesAndDrives(isShown);
  const alone = report?.opened_alone != null;
  const [path, setPath] = useState('');
  const [label, setLabel] = useState('');
  const [busy, setBusy] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);
  // The backend could not check the library that owns the folder; the person
  // may take the volume over once they know that library is gone.
  const [canTakeOver, setCanTakeOver] = useState(false);
  const [forgotten, setForgotten] = useState<ComponentProps<typeof ForgottenVolume>['forgotten']>(null);

  const register = async (takeOver = false) => {
    setBusy(true);
    setRefusal(null);
    setCanTakeOver(false);
    try {
      const outcome = await modelsAPI.registerLibraryVolume(
        path.trim(),
        label.trim() || null,
        takeOver
      );
      if (outcome.result.outcome === 'refused') {
        setRefusal(outcome.result.reason);
        setCanTakeOver(outcome.result.code === 'owner_unconfirmed');
      } else {
        setPath('');
        setLabel('');
      }
    } catch (cause) {
      setRefusal(describe(cause, 'The volume could not be added.'));
    } finally {
      setBusy(false);
      await refreshAfterAction();
    }
  };

  const remove = async (volume: LibraryVolume) => {
    setBusy(true);
    setRefusal(null);
    setCanTakeOver(false);
    try {
      const outcome = await modelsAPI.unregisterLibraryVolume(volume.volume_id);
      if (outcome.result.outcome === 'refused') setRefusal(outcome.result.reason);
    } catch (cause) {
      setRefusal(describe(cause, 'The volume could not be removed.'));
    } finally {
      setBusy(false);
      await refreshAfterAction();
    }
  };

  return (
    <section aria-labelledby="library-volumes-heading" className="flex flex-col gap-2 text-sm">
      <h3 id="library-volumes-heading" className="flex items-center gap-2 font-medium text-[hsl(var(--text-primary))]">
        <HardDrive className="i sm" aria-hidden="true" />
        Library volumes
      </h3>
      <p className="text-xs text-[hsl(var(--text-muted))]">
        {alone
          ? 'One drive is open by itself. Its own library shows what you change here when the drive is connected there.'
          : "Where the library keeps its models. Add a folder on another drive to give the library more room. A model moved there takes everything with it, and stays listed when the drive is away. Open a model's details to move it to another volume."}
      </p>
      {error && (
        <p className="text-xs text-[hsl(var(--text-muted))]">
          {report ? 'Volumes could not be read again, so this may be out of date' : 'Volumes could not be read'}: {error}
        </p>
      )}
      {report && (
        <ul className="flex flex-col divide-y divide-[hsl(var(--border-default))] [&>li]:py-2" aria-label="Library volumes">
          {report.volumes.map((volume) => (
            <li key={volume.volume_id} className="flex flex-wrap items-center gap-2 text-xs">
              <span className="font-medium text-[hsl(var(--text-primary))]">{volume.label}</span>
              <span className="min-w-0 text-[hsl(var(--text-muted))] wrap-anywhere">{volume.root}</span>
              {volume.kind === 'primary' && !alone && (
                <span className="text-[hsl(var(--text-muted))]">lists every model of the library</span>
              )}
              {volume.state === 'online' ? (
                <span>{spaceText(volume)}</span>
              ) : (
                <span className="text-[hsl(var(--accent-warning))]">
                  {offlineState(volume.offline_category)}
                  {volume.offline_reason && (
                    <span className="ml-1 text-[hsl(var(--text-muted))]">({volume.offline_reason})</span>
                  )}
                </span>
              )}
              {volume.kind === 'additional' && (
                <>
                  <span>
                    {volume.model_count === 1 ? '1 model' : `${volume.model_count} models`}
                  </span>
                  {volume.offline_category === 'not_connected' ? (
                    <ForgetVolume
                      volume={volume}
                      onForgotten={(outcome) => setForgotten({ label: volume.label, outcome })}
                    />
                  ) : (
                    <button
                      type="button"
                      className="btn"
                      aria-label={`Remove ${volume.label}`}
                      disabled={busy}
                      onClick={() => void remove(volume)}
                    >
                      Remove
                    </button>
                  )}
                  <VolumeRecords volume={volume} />
                </>
              )}
            </li>
          ))}
        </ul>
      )}
      <ForgottenVolume forgotten={forgotten} />
      {report && report.issues.length > 0 && (
        <ul className="flex flex-col gap-1" aria-label="Library volume notes">
          {report.issues.map((issue, index) => (
            <li
              key={`${issue.code}-${issue.path ?? issue.model_id ?? index}`}
              className="text-xs text-[hsl(var(--accent-warning))]"
            >
              {issueText(issue)}
              {issue.path && <span className="ml-1 text-[hsl(var(--text-muted))]">{issue.path}</span>}
            </li>
          ))}
        </ul>
      )}
      {!alone && <form
        className="flex flex-wrap items-center gap-2 text-xs"
        onSubmit={(event) => {
          event.preventDefault();
          void register();
        }}
      >
        <label className={FIELD_CLASS}>
          <span>Folder on another drive</span>
          <input
            className={INPUT_CLASS}
            value={path}
            placeholder="/media/you/SecondDrive"
            onChange={(event) => setPath(event.target.value)}
          />
        </label>
        <label className={FIELD_CLASS}>
          <span>Name</span>
          <input
            className={INPUT_CLASS}
            value={label}
            placeholder="Second drive"
            onChange={(event) => setLabel(event.target.value)}
          />
        </label>
        <button type="submit" className="btn" disabled={busy || path.trim() === ''}>
          Add volume
        </button>
      </form>}
      {refusal && (
        <p role="alert" className="text-xs text-[hsl(var(--accent-error))]">
          {refusal}
        </p>
      )}
      {canTakeOver && (
        <button
          type="button"
          className="btn"
          disabled={busy}
          onClick={() => {
            void register(true);
          }}
        >
          That library is gone: take the volume over
        </button>
      )}
      {report && <FoundLibraryVolumes report={report} />}
    </section>
  );
}
