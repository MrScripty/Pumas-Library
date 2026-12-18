/**
 * Shows the prepared copies runtimes keep of a model's files (such as
 * Strata's) and removes one set at a time. The backend lists the sets, says
 * why one cannot be removed now, and refuses a removal with its reason; this
 * panel only renders those answers.
 */

import { useCallback, useEffect, useState } from 'react';
import { modelsAPI } from '../api/models';
import type { ModelPreparedFilesResponse, PreparedFileSet } from '../types/api';
import { formatBytes } from '../utils/formatters';
import { ConfirmationDialog } from './ConfirmationDialog';

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function setTitle(set: PreparedFileSet): string {
  const device = set.device == null ? '' : ` (GPU ${set.device})`;
  return `Prepared for ${set.runtime_name}${device}: ${formatBytes(set.size_bytes)}`;
}

function setDetail(set: PreparedFileSet): string | null {
  const parts: string[] = [];
  if (set.plan?.build) parts.push(set.plan.build);
  if (set.plan?.context_size != null) {
    parts.push(`${set.plan.context_size.toLocaleString()} token context`);
  }
  if (!set.finished) parts.push('preparation did not finish');
  return parts.length > 0 ? parts.join(', ') : null;
}

export function ModelPreparedFilesPanel({ modelId }: { modelId: string }) {
  const [prepared, setPrepared] = useState<ModelPreparedFilesResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [confirming, setConfirming] = useState<PreparedFileSet | null>(null);
  const [removing, setRemoving] = useState(false);

  const load = useCallback(async () => {
    try {
      setPrepared(await modelsAPI.getModelPreparedFiles(modelId));
      setError(null);
    } catch (e) {
      setError(errorText(e));
    }
  }, [modelId]);

  useEffect(() => {
    setPrepared(null);
    setNotice(null);
    void load();
  }, [load]);

  const remove = async (set: PreparedFileSet) => {
    setRemoving(true);
    try {
      const reply = await modelsAPI.removeModelPreparedFiles(modelId, set.provider, set.set_id);
      setNotice(
        reply.removed
          ? `Removed ${formatBytes(reply.freed_bytes)} of ${set.runtime_name} prepared files.`
          : `Not removed: ${reply.refusal?.message ?? 'the backend gave no reason'}`
      );
      setError(null);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setRemoving(false);
      setConfirming(null);
      await load();
    }
  };

  if (!error && !notice && (!prepared || prepared.sets.length === 0)) {
    return null;
  }

  return (
    <section
      aria-label="Prepared files"
      className="space-y-2 pt-2 border-t border-[hsl(var(--border-default))]"
    >
      <h3 className="text-sm font-medium text-[hsl(var(--text-primary))]">Prepared files</h3>
      {error && (
        <div role="alert" className="text-xs text-[hsl(var(--accent-error))]">
          {error}
        </div>
      )}
      {notice && (
        <div role="status" className="text-xs text-[hsl(var(--text-secondary))]">
          {notice}
        </div>
      )}
      <ul className="space-y-2">
        {prepared?.sets.map((set) => {
          const detail = setDetail(set);
          return (
            <li key={`${set.provider}/${set.set_id}`} className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <div className="text-sm text-[hsl(var(--text-primary))]">{setTitle(set)}</div>
                {detail && <div className="text-xs text-[hsl(var(--text-muted))]">{detail}</div>}
                {set.in_use_reason && (
                  <div className="text-xs text-[hsl(var(--text-muted))]">
                    Can’t remove now: {set.in_use_reason}
                  </div>
                )}
              </div>
              <button
                type="button"
                disabled={removing || set.in_use_reason != null}
                title={set.in_use_reason ?? undefined}
                onClick={() => setConfirming(set)}
                className="shrink-0 px-3 py-1.5 rounded text-sm bg-[hsl(var(--surface-high))] hover:bg-[hsl(var(--surface-mid))] disabled:opacity-50"
              >
                Remove prepared files
              </button>
            </li>
          );
        })}
      </ul>
      <ConfirmationDialog
        isOpen={confirming !== null}
        title="Remove prepared files?"
        message={
          confirming
            ? `This frees ${formatBytes(confirming.size_bytes)}. The model's own files stay. The next time it loads with ${confirming.runtime_name}, ${confirming.runtime_name} prepares these files again first.`
            : ''
        }
        confirmLabel="Remove"
        isConfirming={removing}
        onCancel={() => setConfirming(null)}
        onConfirm={() => {
          if (confirming) void remove(confirming);
        }}
      />
    </section>
  );
}
