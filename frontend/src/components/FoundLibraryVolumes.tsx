/**
 * Library drives the backend found and this library does not use (ADR 0019):
 * what each one is, why it cannot be opened, and a read-only look at what is
 * inside. The backend finds, checks and words everything. Nothing here adds
 * a drive.
 */
import { useState } from 'react';
import { modelsAPI } from '../api/models';
import {
  refreshLibraryVolumes,
  type FoundVolume,
  type FoundVolumeContents,
  type LibraryVolumesReport,
} from '../hooks/useLibraryVolumes';
import { formatBytes } from '../utils/formatters';

const MUTED = 'text-[hsl(var(--text-muted))]';

type FoundFile = FoundVolumeContents['models'][number]['files'][number];

const FILE_STATES: Record<FoundFile['state'], string | null> = {
  present: null,
  missing: 'missing',
  different_size: 'not the recorded size',
  on_another_drive: 'on another drive',
  link_not_followed: 'a link, not followed',
};

function describe(cause: unknown, fallback: string): string {
  return cause instanceof Error && cause.message ? cause.message : fallback;
}

function counted(count: number, one: string): string {
  return count === 1 ? `1 ${one}` : `${count} ${one}s`;
}

function Contents({ contents }: { contents: FoundVolumeContents }) {
  const { volume, models, left_out: leftOut } = contents;
  return (
    <div className="flex flex-col gap-2 border-l border-[hsl(var(--border-default))] pl-3">
      <p className={MUTED}>
        Read only: nothing on this drive is changed.
        {volume.owner?.library_root && ` Its library was last at ${volume.owner.library_root}.`}
      </p>
      {models.length === 0 && <p className={MUTED}>No models.</p>}
      <ul className="flex max-h-80 flex-col gap-1 overflow-y-auto" aria-label={`Models on ${volume.label}`}>
        {models.map((model) => (
          <li key={model.model_id}>
            <details>
              <summary className="cursor-pointer text-[hsl(var(--text-primary))]">
                <span className="break-all">{model.model_id}</span>
                <span className={`ml-2 ${MUTED}`}>
                  {counted(model.files.length, 'file')}, {formatBytes(model.payload_bytes)}
                </span>
              </summary>
              <ul className="ml-4 flex flex-col" aria-label={`Files of ${model.model_id}`}>
                {model.files.map((file) => (
                  <li key={file.path} className={MUTED}>
                    <span className="break-all">{file.path}</span>
                    {file.size_bytes != null && <span className="ml-2">{formatBytes(file.size_bytes)}</span>}
                    {FILE_STATES[file.state] && (
                      <span className="ml-2 text-[hsl(var(--accent-warning))]">{FILE_STATES[file.state]}</span>
                    )}
                  </li>
                ))}
              </ul>
            </details>
          </li>
        ))}
      </ul>
      {leftOut.length > 0 && (
        <>
          <p>Left out:</p>
          <ul className="flex flex-col" aria-label={`Left out of ${volume.label}`}>
            {leftOut.map((entry, index) => (
              <li key={`${entry.name}-${index}`} className="text-[hsl(var(--accent-warning))]">
                <span className="break-all">{entry.name}</span>: {entry.reason}
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}

function FoundDrive({ volume }: { volume: FoundVolume }) {
  const [contents, setContents] = useState<FoundVolumeContents | null>(null);
  const [busy, setBusy] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);

  const run = async (action: () => Promise<string | null>, fallback: string) => {
    setBusy(true);
    setRefusal(null);
    try {
      setRefusal(await action());
    } catch (cause) {
      setRefusal(describe(cause, fallback));
    } finally {
      setBusy(false);
      await refreshLibraryVolumes();
    }
  };

  const look = () =>
    run(async () => {
      const { result } = await modelsAPI.openFoundLibraryVolume(volume.found_id);
      if (result.outcome === 'refused') return result.reason;
      setContents(result.contents);
      return null;
    }, 'The drive could not be opened.');

  const dismiss = () =>
    run(async () => {
      const { result } = await modelsAPI.dismissFoundLibraryVolume(volume.found_id, !volume.dismissed);
      return result.outcome === 'refused' ? result.reason : null;
    }, 'The choice could not be saved.');

  return (
    <li className="flex flex-col gap-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium text-[hsl(var(--text-primary))]">{volume.label}</span>
        <span className={`break-all ${MUTED}`}>{volume.root}</span>
        {volume.payload_bytes != null && <span>{formatBytes(volume.payload_bytes)}</span>}
        {volume.can_open && (
          <button
            type="button"
            className="btn"
            aria-label={contents ? `Close ${volume.label}` : `Look inside ${volume.label}`}
            aria-expanded={contents !== null}
            disabled={busy}
            onClick={() => (contents ? setContents(null) : void look())}
          >
            {contents ? 'Close' : 'Look inside'}
          </button>
        )}
        <button
          type="button"
          className="btn quiet"
          aria-label={volume.dismissed ? `Show ${volume.label} again` : `Dismiss ${volume.label}`}
          disabled={busy}
          onClick={() => void dismiss()}
        >
          {volume.dismissed ? 'Show again' : 'Dismiss'}
        </button>
      </div>
      <p className={volume.can_open ? MUTED : 'text-[hsl(var(--accent-warning))]'}>
        {volume.can_open ? volume.reason : `Can't be opened: ${volume.reason}`}
      </p>
      {refusal && (
        <p role="alert" className="text-[hsl(var(--accent-error))]">
          {refusal}
        </p>
      )}
      {contents && <Contents contents={contents} />}
    </li>
  );
}

export function FoundLibraryVolumes({ report }: { report: LibraryVolumesReport }) {
  const [asking, setAsking] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [showDismissed, setShowDismissed] = useState(false);
  const { found, found_search: search, main_drive_marker: marker } = report;
  if (search.state === 'off') return null;

  const offered = found.filter((volume) => !volume.dismissed);
  const dismissed = found.filter((volume) => volume.dismissed);
  const searching = asking || search.state === 'searching';

  const lookForDrives = async () => {
    setAsking(true);
    setFailure(null);
    try {
      await modelsAPI.findLibraryVolumes();
    } catch (cause) {
      setFailure(describe(cause, 'The search could not be started.'));
    } finally {
      await refreshLibraryVolumes();
      setAsking(false);
    }
  };

  return (
    <section aria-labelledby="found-drives-heading" className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <h4 id="found-drives-heading" className="font-medium text-[hsl(var(--text-primary))]">
          Found drives
        </h4>
        <button type="button" className="btn" disabled={searching} onClick={() => void lookForDrives()}>
          Look for drives
        </button>
        <span role="status" className={`text-xs ${MUTED}`}>
          {searching && 'Looking for drives…'}
          {!searching && offered.length === 0 && !search.reason && 'No other library drives found.'}
        </span>
      </div>
      {(failure || search.reason) && (
        <p role="alert" className="text-xs text-[hsl(var(--accent-error))]">
          {failure ?? search.reason}
        </p>
      )}
      {offered.length > 0 && (
        <ul className="flex flex-col gap-2" aria-label="Found drives">
          {offered.map((volume) => (
            <FoundDrive key={volume.found_id} volume={volume} />
          ))}
        </ul>
      )}
      {search.not_checked.length > 0 && (
        <ul className="flex flex-col gap-1" aria-label="Drives not checked">
          {search.not_checked.map((drive) => (
            <li key={drive.root} className="text-xs text-[hsl(var(--accent-warning))]">
              Not checked: {drive.reason}
            </li>
          ))}
        </ul>
      )}
      {dismissed.length > 0 && (
        <div className="flex flex-col items-start gap-2">
          <button
            type="button"
            className="btn"
            aria-expanded={showDismissed}
            onClick={() => setShowDismissed(!showDismissed)}
          >
            {showDismissed ? 'Hide dismissed' : `Show dismissed (${dismissed.length})`}
          </button>
          {showDismissed && (
            <ul className="flex flex-col gap-2" aria-label="Dismissed drives">
              {dismissed.map((volume) => (
                <FoundDrive key={volume.found_id} volume={volume} />
              ))}
            </ul>
          )}
        </div>
      )}
      {marker && marker.state !== 'marked' && (
        <p className={`text-xs ${MUTED}`}>
          Another computer won&apos;t find this library by itself on this drive: {marker.reason}
        </p>
      )}
    </section>
  );
}
