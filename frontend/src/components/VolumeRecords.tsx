/**
 * What the backend says about the records on a library volume (ADR 0019):
 * models an earlier release left there without them and that Pumas completes
 * by itself, why nothing about its models can be changed now, and the choice
 * a person makes when the volume and the library went different ways.
 */
import { useState } from 'react';
import { modelsAPI } from '../api/models';
import { refreshAfterAction, type LibraryVolume } from '../hooks/useLibraryVolumes';
import { ConfirmationDialog } from './ConfirmationDialog';

const MUTED = 'text-[hsl(var(--text-muted))]';
const WARNING = 'text-[hsl(var(--accent-warning))]';

type Completing = NonNullable<LibraryVolume['completing']>;

function counted(count: number): string {
  return count === 1 ? '1 model' : `${count} models`;
}

function completingText({ completed, remaining, current, held_back: heldBack }: Completing): string {
  if (current != null) {
    return `Moving the details of models onto this drive: ${completed} of ${completed + remaining} done, now ${current}. You can go on using them.`;
  }
  const done = completed > 0 ? `${counted(completed)} on this drive now ${completed === 1 ? 'has its' : 'have their'} details there too.` : '';
  const waiting = heldBack.length > 0 ? `${counted(heldBack.length)} still ${heldBack.length === 1 ? 'keeps its' : 'keep their'} details only in the library. Pumas tries again by itself.` : '';
  return [done, waiting].filter(Boolean).join(' ');
}

type Keep = 'volume' | 'library';

/** What each choice does, before it is made: it cannot be taken back. */
function consequence(keep: Keep, label: string): string {
  return keep === 'volume'
    ? `The details, notes and small files (like config.json) in this library are replaced by the ones on ${label}. Changes made since that copy of the drive are lost. Weight files are not changed.`
    : `The details, notes and small files (like config.json) on ${label} are replaced by the ones in this library. Weight files are not changed. Models you deleted or renamed since that copy of the drive are on it again, and are listed again under their old names.`;
}

function RecordsChoice({ volume }: { volume: LibraryVolume }) {
  const [busy, setBusy] = useState(false);
  const [asked, setAsked] = useState<Keep | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);

  const choose = async (keep: Keep) => {
    if (busy) return;
    setBusy(true);
    setRefusal(null);
    try {
      const { result } = await modelsAPI.chooseLibraryVolumeRecords(volume.volume_id, keep);
      if (result.outcome === 'refused') setRefusal(result.reason);
    } catch (cause) {
      setRefusal(cause instanceof Error && cause.message ? cause.message : 'The choice could not be made.');
    } finally {
      await refreshAfterAction();
      setBusy(false);
      setAsked(null);
    }
  };

  // `aria-disabled` and not `disabled`, which would drop keyboard focus.
  const button = (keep: Keep, text: string) => (
    <button
      type="button"
      className={`btn${busy ? ' opacity-50' : ''}`}
      aria-disabled={busy}
      onClick={() => {
        if (!busy) setAsked(keep);
      }}
    >
      {text}
    </button>
  );
  return (
    <div className="flex flex-col gap-1" role="group" aria-label={`Details of the models on ${volume.label}`}>
      <div className="flex flex-wrap gap-2">
        {button('volume', `Keep the details on ${volume.label}`)}
        {button('library', "Keep this library's details")}
      </div>
      <p className={MUTED}>The other ones are replaced. Weight files are not changed.</p>
      {refusal && (
        <p role="alert" className="text-[hsl(var(--accent-error))]">
          {refusal}
        </p>
      )}
      <ConfirmationDialog
        isOpen={asked !== null}
        title={asked === 'library' ? "Keep this library's details?" : `Keep the details on ${volume.label}?`}
        message={asked ? consequence(asked, volume.label) : ''}
        confirmLabel="Keep these"
        isConfirming={busy}
        onCancel={() => setAsked(null)}
        onConfirm={() => {
          if (asked) void choose(asked);
        }}
      />
    </div>
  );
}

export function VolumeRecords({ volume }: { volume: LibraryVolume }) {
  const { completing, changes_refused: refused } = volume;
  if (!completing && !refused) return null;
  return (
    <div className="flex basis-full flex-col gap-1 pl-3">
      {completing && (
        // Read out when it is done, and not for every model.
        <p role="status" aria-live={completing.current == null ? 'polite' : 'off'} className={MUTED}>
          {completingText(completing)}
        </p>
      )}
      {completing && completing.held_back.length > 0 && (
        <ul className="flex flex-col" aria-label={`Models on ${volume.label} that wait`}>
          {completing.held_back.map((held) => (
            <li key={held.model_id} className={WARNING}>
              <span className="break-all">{held.model_id}</span>: {held.reason}
            </li>
          ))}
        </ul>
      )}
      {refused && <p className={WARNING}>Details can&apos;t be changed now: {refused.reason}</p>}
      {refused?.code === 'records_diverged' && <RecordsChoice volume={volume} />}
    </div>
  );
}
