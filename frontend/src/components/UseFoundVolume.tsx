/**
 * The two ways to use a found drive that is one volume of a library (ADR
 * 0019): open it by itself, which restarts Pumas, or add it to the library
 * that is open. The backend looks through the drive and refuses with reasons.
 */
import { useState } from 'react';
import { modelsAPI } from '../api/models';
import { restartWithVolume } from '../hooks/useLauncherRootRecovery';
import { refreshAfterAction, type FoundVolume } from '../hooks/useLibraryVolumes';

type Asking = 'open' | 'take-over';
type Busy = 'checking' | 'adding' | 'restarting';

const BUSY_TEXT: Record<Busy, string> = {
  checking: 'Looking through the drive…',
  adding: 'Adding the drive…',
  restarting: 'Restarting…',
};

function describe(cause: unknown, fallback: string): string {
  return cause instanceof Error && cause.message ? cause.message : fallback;
}

export function UseFoundVolume({ volume, onAdded }: { volume: FoundVolume; onAdded: () => void }) {
  const [busy, setBusy] = useState<Busy | null>(null);
  const [asking, setAsking] = useState<Asking | null>(null);
  const [text, setText] = useState<string | null>(null);

  const begin = (now: Busy) => {
    setBusy(now);
    setAsking(null);
    setText(null);
  };

  const add = async (takeOver: boolean) => {
    if (busy) return;
    begin('adding');
    try {
      const { result } = await modelsAPI.registerLibraryVolume(volume.root, null, takeOver);
      if (result.outcome === 'refused') {
        setText(result.reason);
        if (result.code === 'owner_unconfirmed') setAsking('take-over');
      } else {
        onAdded();
      }
    } catch (cause) {
      setText(describe(cause, 'The drive could not be added.'));
    }
    setBusy(null);
    await refreshAfterAction();
  };

  const check = async () => {
    if (busy) return;
    begin('checking');
    try {
      const { result } = await modelsAPI.checkLibraryVolume(volume.root);
      if (result.outcome === 'refused') setText(result.reason);
      else setAsking('open');
    } catch (cause) {
      setText(describe(cause, 'The drive could not be checked.'));
    }
    setBusy(null);
  };

  const open = async () => {
    if (busy) return;
    begin('restarting');
    const problem = await restartWithVolume(volume.root);
    if (!problem) return;
    setText(problem);
    setBusy(null);
  };

  const waiting = busy ? ' opacity-50' : '';
  return (
    <div className="flex flex-col gap-1">
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          className={`btn${waiting}`}
          aria-label={`Add ${volume.label} to this library`}
          aria-disabled={busy !== null}
          onClick={() => void add(false)}
        >
          Add to this library
        </button>
        <button
          type="button"
          className={`btn${waiting}`}
          aria-label={`Open ${volume.label} by itself`}
          aria-disabled={busy !== null}
          onClick={() => void check()}
        >
          Open by itself
        </button>
        <span role="status" className="text-[hsl(var(--text-muted))]">
          {busy && BUSY_TEXT[busy]}
        </span>
      </div>
      {text && (
        <p
          role="alert"
          className={asking ? 'text-[hsl(var(--accent-warning))]' : 'text-[hsl(var(--accent-error))]'}
        >
          {text}
        </p>
      )}
      {asking && (
        <div className="flex flex-wrap items-center gap-2">
          {asking === 'open' && (
            <p className="basis-full">
              Pumas restarts with only this drive open. Models that are running stop, and downloads wait until you
              open your own library again.
            </p>
          )}
          <button
            type="button"
            className="btn"
            onClick={() => void (asking === 'open' ? open() : add(true))}
          >
            {asking === 'open' ? 'Restart Pumas' : 'Add it here anyway'}
          </button>
          <button
            type="button"
            className="btn quiet"
            onClick={() => {
              setAsking(null);
              setText(null);
            }}
          >
            Cancel
          </button>
        </div>
      )}
    </div>
  );
}
