/**
 * Library drives the backend found and this library does not use (ADR 0019):
 * what each one is, why it cannot be opened, a read-only look at what is
 * inside, and the ways to use it. The backend finds, checks and words
 * everything.
 */
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { modelsAPI } from '../api/models';
import {
  refreshAfterAction,
  type FoundVolume,
  type FoundVolumeContents,
  type LibraryVolumesReport,
} from '../hooks/useLibraryVolumes';
import { formatBytes } from '../utils/formatters';
import { UseFoundVolume } from './UseFoundVolume';

const MUTED = 'text-[hsl(var(--text-muted))]';

type FoundModel = FoundVolumeContents['models'][number];
type FoundFile = FoundModel['files'][number];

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

/** Rows made at a time: a drive may hold many thousands of models or files. */
const ROWS = 200;

/**
 * The first rows of a long list, and a button for more. Focus goes on to the
 * first new row, because the button moves below the new rows or is gone.
 */
function useRows<T>(items: readonly T[], one: string) {
  const [shown, setShown] = useState(ROWS);
  const listRef = useRef<HTMLUListElement>(null);
  const left = items.length - shown;
  useLayoutEffect(() => {
    if (shown === ROWS) return;
    const row = listRef.current?.children[shown - ROWS];
    (row?.querySelector('summary') ?? (row as HTMLElement | undefined))?.focus();
  }, [shown]);
  const more = left > 0 && (
    <li>
      <button type="button" className="btn quiet" onClick={() => setShown(shown + ROWS)}>
        Show {counted(Math.min(left, ROWS), `more ${one}`)} ({left} left)
      </button>
    </li>
  );
  return { listRef, rows: items.slice(0, shown), more };
}

function Files({ model }: { model: FoundModel }) {
  const { listRef, rows, more } = useRows(model.files, 'file');
  return (
    <ul ref={listRef} className="ml-4 flex flex-col" aria-label={`Files of ${model.model_id}`}>
      {rows.map((file) => (
        <li key={file.path} tabIndex={-1} className={MUTED}>
          <span className="break-all">{file.path}</span>
          {file.size_bytes != null && <span className="ml-2">{formatBytes(file.size_bytes)}</span>}
          {FILE_STATES[file.state] && (
            <span className="ml-2 text-[hsl(var(--accent-warning))]">{FILE_STATES[file.state]}</span>
          )}
        </li>
      ))}
      {more}
    </ul>
  );
}

function Model({ model }: { model: FoundModel }) {
  const [open, setOpen] = useState(false);
  return (
    <li>
      <details onToggle={(event) => setOpen(event.currentTarget.open)}>
        <summary className="cursor-pointer text-[hsl(var(--text-primary))]">
          <span className="break-all">{model.model_id}</span>
          <span className={`ml-2 ${MUTED}`}>
            {counted(model.files.length, 'file')}, {formatBytes(model.payload_bytes)}
          </span>
        </summary>
        {open && <Files model={model} />}
      </details>
    </li>
  );
}

function Contents({ contents }: { contents: FoundVolumeContents }) {
  const { volume, models, left_out: leftOut } = contents;
  const { listRef, rows, more } = useRows(models, 'model');
  return (
    <div className="flex flex-col gap-2 border-l border-[hsl(var(--border-default))] pl-3">
      <p className={MUTED}>
        Read only: nothing on this drive is changed.
        {volume.owner?.library_root && ` Its library was last at ${volume.owner.library_root}.`}
      </p>
      {models.length === 0 && <p className={MUTED}>No models.</p>}
      <ul ref={listRef} className="flex max-h-80 flex-col gap-1 overflow-y-auto" aria-label={`Models on ${volume.label}`}>
        {rows.map((model) => (
          <Model key={model.model_id} model={model} />
        ))}
        {more}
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

interface Refusal {
  reason: string;
  /** The drive has left, so its row goes and the reason stays. */
  gone: boolean;
}

type Refusals = Record<string, Refusal & { label: string; left?: boolean }>;

/** Forget what was said before a drive left, or before it came back. */
function stillTrue(refusals: Refusals, found: readonly FoundVolume[]): Refusals {
  return Object.fromEntries(
    Object.entries(refusals).flatMap(([id, refusal]) => {
      const here = found.some((volume) => volume.found_id === id);
      if (here ? refusal.left : !refusal.gone) return [];
      return [[id, here ? refusal : { ...refusal, left: true }]];
    })
  );
}

function refused({ code, reason }: { code: FoundVolume['code']; reason: string }): Refusal {
  return { reason, gone: code === 'not_found' };
}

interface FoundDriveProps {
  volume: FoundVolume;
  refusal: string | null;
  /** Kept outside the row: a refused drive may have left the list. */
  onRefusal: (refusal: Refusal | null) => void;
  /** The row moved to the other list, so its buttons are gone. */
  onMoved: () => void;
}

function FoundDrive({ volume, refusal, onRefusal, onMoved }: FoundDriveProps) {
  const [contents, setContents] = useState<FoundVolumeContents | null>(null);
  const [busy, setBusy] = useState<'looking' | 'saving' | null>(null);

  const run = async (
    kind: 'looking' | 'saving',
    action: () => Promise<Refusal | null>,
    fallback: string
  ): Promise<boolean> => {
    if (busy) return false;
    setBusy(kind);
    onRefusal(null);
    let outcome: Refusal | null;
    try {
      outcome = await action();
    } catch (cause) {
      outcome = { reason: describe(cause, fallback), gone: false };
    }
    onRefusal(outcome);
    setBusy(null);
    await refreshAfterAction();
    return outcome === null;
  };

  const look = () =>
    run('looking', async () => {
      const { result } = await modelsAPI.openFoundLibraryVolume(volume.found_id);
      if (result.outcome === 'refused') return refused(result);
      setContents(result.contents);
      return null;
    }, 'The drive could not be opened.');

  const dismiss = async () => {
    const saved = await run('saving', async () => {
      const { result } = await modelsAPI.dismissFoundLibraryVolume(volume.found_id, !volume.dismissed);
      return result.outcome === 'refused' ? refused(result) : null;
    }, 'The choice could not be saved.');
    if (saved) onMoved();
  };

  // `aria-disabled` and not `disabled`, which would drop keyboard focus.
  const waiting = busy ? ' opacity-50' : '';
  return (
    <li className="flex flex-col gap-1 text-xs">
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium text-[hsl(var(--text-primary))]">{volume.label}</span>
        <span className={`break-all ${MUTED}`}>{volume.root}</span>
        {volume.payload_bytes != null && <span>{formatBytes(volume.payload_bytes)}</span>}
        {(volume.can_open || contents) && (
          <button
            type="button"
            className={`btn${waiting}`}
            aria-label={contents ? `Close ${volume.label}` : `Look inside ${volume.label}`}
            aria-expanded={contents !== null}
            aria-disabled={busy !== null}
            onClick={() => (contents ? setContents(null) : void look())}
          >
            {contents ? 'Close' : 'Look inside'}
          </button>
        )}
        <button
          type="button"
          className={`btn quiet${waiting}`}
          aria-label={volume.dismissed ? `Show again: ${volume.label}` : `Dismiss ${volume.label}`}
          aria-disabled={busy !== null}
          onClick={() => void dismiss()}
        >
          {volume.dismissed ? 'Show again' : 'Dismiss'}
        </button>
        <span role="status" className={MUTED}>
          {busy === 'looking' && 'Looking inside…'}
          {!busy && contents && `${counted(contents.models.length, 'model')} listed`}
        </span>
      </div>
      <p className={volume.can_open ? MUTED : 'text-[hsl(var(--accent-warning))]'}>
        {volume.can_open ? volume.reason : `Can't be opened: ${volume.reason}`}
      </p>
      {refusal && (
        <p role="alert" className="text-[hsl(var(--accent-error))]">
          {refusal}
        </p>
      )}
      {volume.is_volume && <UseFoundVolume volume={volume} onAdded={onMoved} />}
      {contents && <Contents contents={contents} />}
    </li>
  );
}

function statusText(searching: boolean, offered: number, dismissed: number): string {
  if (searching) return 'Looking for drives…';
  if (offered > 0) return `${counted(offered, 'drive')} found.`;
  return dismissed > 0 ? 'No library drives found except dismissed ones.' : 'No other library drives found.';
}

export function FoundLibraryVolumes({ report }: { report: LibraryVolumesReport }) {
  const [asking, setAsking] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [showDismissed, setShowDismissed] = useState(false);
  const [refusals, setRefusals] = useState<Refusals>({});
  const headingRef = useRef<HTMLHeadingElement>(null);
  const { found, found_search: search, main_drive_marker: marker } = report;
  useEffect(() => setRefusals((before) => stillTrue(before, found)), [found]);
  if (search.state === 'off') return null;

  const offered = found.filter((volume) => !volume.dismissed);
  const dismissed = found.filter((volume) => volume.dismissed);
  const searching = asking || search.state === 'searching';

  const lookForDrives = async () => {
    if (searching) return;
    setAsking(true);
    setFailure(null);
    setRefusals({});
    try {
      await modelsAPI.findLibraryVolumes();
    } catch (cause) {
      setFailure(describe(cause, 'The search could not be started.'));
    } finally {
      await refreshAfterAction();
      setAsking(false);
    }
  };

  const drive = (volume: FoundVolume) => (
    <FoundDrive
      key={volume.found_id}
      volume={volume}
      refusal={refusals[volume.found_id]?.reason ?? null}
      onRefusal={(refusal) =>
        setRefusals((before) => {
          const others = Object.fromEntries(Object.entries(before).filter(([id]) => id !== volume.found_id));
          return refusal ? { ...others, [volume.found_id]: { label: volume.label, ...refusal } } : others;
        })
      }
      onMoved={() => {
        // Only focus that went with the row, not where the person is now.
        if (document.activeElement === document.body) headingRef.current?.focus({ preventScroll: true });
      }}
    />
  );
  // Why a drive was refused stays readable when the drive is gone.
  const gone = Object.entries(refusals).filter(
    ([id, refusal]) => refusal.gone && !found.some((volume) => volume.found_id === id)
  );

  return (
    <section aria-labelledby="found-drives-heading" className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2">
        <h4 id="found-drives-heading" ref={headingRef} tabIndex={-1} className="font-medium text-[hsl(var(--text-primary))]">
          Found drives
        </h4>
        <button
          type="button"
          className={`btn${searching ? ' opacity-50' : ''}`}
          aria-disabled={searching}
          onClick={() => void lookForDrives()}
        >
          Look for drives
        </button>
        <span role="status" className={`text-xs ${MUTED}`}>
          {(searching || !search.reason) && statusText(searching, offered.length, dismissed.length)}
        </span>
      </div>
      {(failure || search.reason) && (
        <p role="alert" className="text-xs text-[hsl(var(--accent-error))]">
          {failure ?? search.reason}
        </p>
      )}
      {gone.map(([id, refusal]) => (
        <p key={id} role="alert" className="text-xs text-[hsl(var(--accent-error))]">
          {refusal.label}: {refusal.reason}
        </p>
      ))}
      {offered.length > 0 && (
        <ul className="flex flex-col divide-y divide-[hsl(var(--border-default))] [&>li]:py-2" aria-label="Found drives">
          {offered.map(drive)}
        </ul>
      )}
      {search.not_checked.length > 0 && (
        <ul className="flex flex-col gap-1" aria-label="Drives not checked">
          {search.not_checked.map((unchecked) => (
            <li key={unchecked.root} className="text-xs text-[hsl(var(--accent-warning))]">
              <span className="break-all">{unchecked.root}</span> was not checked: {unchecked.reason}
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
            <ul className="flex flex-col divide-y divide-[hsl(var(--border-default))] [&>li]:py-2" aria-label="Dismissed drives">
              {dismissed.map(drive)}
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
