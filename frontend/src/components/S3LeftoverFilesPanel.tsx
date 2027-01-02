/**
 * Files that unfinished S3 imports left on the disk, and discarding them. The
 * backend finds the files, decides what may be removed and removes it; this
 * shows its list and asks once before it asks the backend.
 */

import { useState } from 'react';
import { importAPI } from '../api/import';
import { leftoverBytes, useS3Leftovers, type S3Leftover } from '../hooks/useS3Leftovers';
import { formatBytes } from '../utils/formatters';
import { ConfirmationDialog } from './ConfirmationDialog';

interface S3LeftoverFilesPanelProps {
  /** The list is read again when this changes. */
  refreshKey?: unknown;
  /** Files of an import are gone, so what is known about it changed. */
  onDiscarded?: () => void;
}

type Result = { kind: 'done' | 'failed'; text: string };

function title(leftover: S3Leftover): string {
  if (leftover.refusal?.reason === 'unreadable') return 'Files that cannot be read';
  if (!leftover.largest_file) return 'No files';
  const others = leftover.file_count - 1;
  if (others === 0) return leftover.largest_file;
  return `${leftover.largest_file} and ${others} more ${others === 1 ? 'file' : 'files'}`;
}

function explanation(leftover: S3Leftover): string {
  switch (leftover.state) {
    case 'incomplete':
      return 'The transfer did not finish.';
    case 'not_published':
      return 'The files arrived, but the model was not added to the library.';
    case 'published':
      return leftover.model_id
        ? `The library has its own copy of this model: ${leftover.model_id}.`
        : 'The library has its own copy of this model.';
    case 'unknown':
      return leftover.model_id
        ? `This import was added to the library as ${leftover.model_id}, but that model has changed since. Check it before you discard these files.`
        : 'Pumas cannot tell whether this model was added to the library.';
  }
}

function confirmation(leftover: S3Leftover): string {
  const bytes = Number(leftover.bytes);
  if (bytes === 0) {
    return 'Pumas finds no files of this import, only its own entry for it. Models in your library are not changed.';
  }
  const lost = {
    published: '',
    unknown: ' If the library has no complete copy of this model, you have to import it again from the start.',
    incomplete: ' To get this model, you have to import it again from the start.',
    not_published: ' To get this model, you have to import it again from the start.',
  }[leftover.state];
  return `This frees ${formatBytes(bytes)}. The files cannot be brought back.${lost} Models in your library are not changed.`;
}

export function S3LeftoverFilesPanel({ refreshKey, onDiscarded }: S3LeftoverFilesPanelProps) {
  const { leftovers, omitted, error, reload } = useS3Leftovers(refreshKey);
  const [asked, setAsked] = useState<S3Leftover | null>(null);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<Result | null>(null);

  const discard = async (operationId: string) => {
    setBusy(true);
    setResult(null);
    try {
      const outcome = await importAPI.discardS3Import(operationId);
      switch (outcome.status) {
        case 'discarded':
          setResult({ kind: 'done', text: `Files discarded. ${formatBytes(Number(outcome.freed_bytes))} freed.` });
          onDiscarded?.();
          break;
        case 'not_found':
          setResult({ kind: 'done', text: 'These files were already gone.' });
          onDiscarded?.();
          break;
        case 'refused':
          setResult({ kind: 'failed', text: outcome.refusal.message });
          break;
        case 'failed':
          setResult({ kind: 'failed', text: `The files could not all be removed: ${outcome.error.message}` });
          break;
        case 'unavailable':
          setResult({ kind: 'failed', text: 'S3 is unavailable in this build of Pumas.' });
          break;
      }
    } catch (cause) {
      const reason = cause instanceof Error ? cause.message : String(cause);
      setResult({ kind: 'failed', text: `Pumas did not answer whether the files were removed: ${reason}` });
    } finally {
      setAsked(null);
      setBusy(false);
      await reload();
    }
  };

  if (leftovers.length === 0 && !error && !result) return null;
  return (
    <section aria-label="Files left by unfinished S3 imports" className="my-4 space-y-2">
      <h3 className="font-semibold">Files left by unfinished imports</h3>
      {leftovers.length > 0 && (
        <p className="text-sm">
          {formatBytes(leftoverBytes(leftovers))} on this computer. Pumas keeps these files until you discard them.
        </p>
      )}
      {error && (
        <p role="alert" className="text-sm text-[hsl(var(--accent-error))]">
          The files could not be listed: {error}
        </p>
      )}
      {result && (
        <p
          role={result.kind === 'failed' ? 'alert' : 'status'}
          className={`text-sm ${result.kind === 'failed' ? 'text-[hsl(var(--accent-error))]' : ''}`}
        >
          {result.text}
        </p>
      )}
      {leftovers.length > 0 && (
        <ul className="space-y-2">
          {leftovers.map((leftover) => {
            const operationId = leftover.operation_id;
            return (
              <li key={leftover.path} className="rounded border border-[hsl(var(--launcher-border))] p-3 text-sm">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0 flex-1 space-y-1">
                    <p className="break-all font-medium">
                      {title(leftover)}{' '}
                      {leftover.refusal?.reason !== 'unreadable' && (
                        <span className="font-normal">({formatBytes(Number(leftover.bytes))})</span>
                      )}
                    </p>
                    <p>{leftover.refusal?.message ?? explanation(leftover)}</p>
                    <p className="break-all text-xs text-[hsl(var(--launcher-text-secondary))]">{leftover.path}</p>
                  </div>
                  {operationId && !leftover.refusal && (
                    <button
                      type="button"
                      className="rounded border border-[hsl(var(--launcher-border))] px-3 py-2 disabled:opacity-50"
                      aria-label={`Discard ${title(leftover)}`}
                      disabled={busy}
                      onClick={() => setAsked(leftover)}
                    >
                      Discard…
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {omitted > 0 && <p className="text-sm">{omitted} smaller {omitted === 1 ? 'one is' : 'ones are'} not shown.</p>}
      <ConfirmationDialog
        isOpen={asked !== null}
        title="Discard the files of this import?"
        message={asked ? confirmation(asked) : ''}
        confirmLabel={busy ? 'Discarding…' : 'Discard files'}
        cancelLabel="Keep files"
        isConfirming={busy}
        onCancel={() => setAsked(null)}
        onConfirm={() => {
          if (asked?.operation_id) void discard(asked.operation_id);
        }}
      />
    </section>
  );
}
