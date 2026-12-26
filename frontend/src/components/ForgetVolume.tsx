/**
 * Forget a drive that is not coming back (ADR 0019 §3). The backend says what
 * goes with it and what stays, and gives the confirmation for exactly that; it
 * asks again when that changed meanwhile.
 */
import { useEffect, useRef, useState } from 'react';
import type { ForgetLibraryVolumeOutcome } from '@pumas/desktop-contract';
import { modelsAPI } from '../api/models';
import { refreshAfterAction, type LibraryVolume } from '../hooks/useLibraryVolumes';
import { ConfirmationDialog } from './ConfirmationDialog';

type Question = Extract<ForgetLibraryVolumeOutcome['result'], { outcome: 'needs_confirmation' }>;
type Forgotten = Extract<ForgetLibraryVolumeOutcome['result'], { outcome: 'forgotten' }>;

function ModelList({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <p className="font-medium text-[hsl(var(--launcher-text-primary))]">{label}</p>
      <ul aria-label={label} className="flex flex-col gap-1">
        {children}
      </ul>
    </div>
  );
}

/** Where everything is after a drive was forgotten. */
function ForgottenText({ label, outcome }: { label: string; outcome: Forgotten }) {
  return (
    <>
      <p>
        {label} is forgotten.
        {outcome.saved_to && (
          <>
            {' '}The details of {outcome.removed.length === 1 ? '1 model' : `${outcome.removed.length} models`} that
            left the library are saved in <span className="break-all">{outcome.saved_to}</span>
          </>
        )}
      </p>
      {outcome.kept.map((model) => (
        <p key={model.model_id}>
          <span className="break-all">{model.model_id}</span> stays: {model.reason}
        </p>
      ))}
    </>
  );
}

/**
 * Says what happened to a forgotten drive. It is there before that, so that it
 * is announced, and takes the focus of the button that went with the drive.
 */
export function ForgottenVolume({ forgotten }: { forgotten: { label: string; outcome: Forgotten } | null }) {
  const region = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (forgotten) region.current?.focus();
  }, [forgotten]);
  return (
    <div
      ref={region}
      role="status"
      aria-label="Forgotten drive"
      tabIndex={-1}
      className="flex flex-col gap-1 text-xs text-[hsl(var(--text-primary))]"
    >
      {forgotten && <ForgottenText {...forgotten} />}
    </div>
  );
}

export function ForgetVolume({
  volume,
  onForgotten,
}: {
  volume: LibraryVolume;
  onForgotten: (outcome: Forgotten) => void;
}) {
  const [busy, setBusy] = useState(false);
  const [question, setQuestion] = useState<Question | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);

  const forget = async (confirmation?: string) => {
    if (busy) return;
    setBusy(true);
    setRefusal(null);
    try {
      const { result } = await modelsAPI.forgetLibraryVolume(volume.volume_id, confirmation);
      setQuestion(result.outcome === 'needs_confirmation' ? result : null);
      if (result.outcome === 'refused') setRefusal(result.reason);
      if (result.outcome === 'forgotten') onForgotten(result);
    } catch (cause) {
      setQuestion(null);
      setRefusal(cause instanceof Error && cause.message ? cause.message : 'The drive could not be forgotten.');
    } finally {
      if (confirmation) await refreshAfterAction();
      setBusy(false);
    }
  };

  return (
    <>
      {/* `aria-disabled` and not `disabled`, which would drop keyboard focus. */}
      <button
        type="button"
        className={`btn${busy ? ' opacity-50' : ''}`}
        aria-label={`Forget ${volume.label}`}
        aria-disabled={busy}
        onClick={() => void forget()}
      >
        Forget this drive
      </button>
      {refusal && (
        <p role="alert" className="basis-full text-[hsl(var(--accent-error))]">
          {refusal}
        </p>
      )}
      <ConfirmationDialog
        isOpen={question !== null}
        title={`Forget ${volume.label}?`}
        message={question?.warning ?? ''}
        confirmLabel="Forget this drive"
        cancelLabel="Keep it"
        isConfirming={busy}
        onCancel={() => setQuestion(null)}
        onConfirm={() => {
          if (question) void forget(question.confirmation);
        }}
      >
        {question && question.removed.length + question.kept.length > 0 && (
          <div
            className="flex max-h-60 flex-col gap-3 overflow-y-auto px-5 pt-4 text-xs text-[hsl(var(--launcher-text-secondary))]"
            role="region"
            aria-label="Models of this drive"
          >
            {question.removed.length > 0 && (
              <ModelList label="Leave the library">
                {question.removed.map((modelId) => (
                  <li key={modelId} className="break-all">{modelId}</li>
                ))}
              </ModelList>
            )}
            {question.kept.length > 0 && (
              <ModelList label="Stay">
                {question.kept.map((model) => (
                  <li key={model.model_id}>
                    <span className="break-all">{model.model_id}</span>: {model.reason}
                  </li>
                ))}
              </ModelList>
            )}
          </div>
        )}
      </ConfirmationDialog>
    </>
  );
}
