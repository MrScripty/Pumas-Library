import { useCallback, useEffect, useRef, useState } from 'react';
import { AlertCircle, Loader2, Wrench } from 'lucide-react';
import { isAPIAvailable } from '../../api/adapter';
import { versionsAPI } from '../../api/versions';
import type { VersionRepairResponse } from '../../types/api-versions';

type RepairPlan = NonNullable<VersionRepairResponse['repair']>;

type RepairState =
  | { kind: 'offered'; plan: RepairPlan }
  | { kind: 'repairing'; plan: RepairPlan; downloadedBytes: number }
  | { kind: 'failed'; plan: RepairPlan; error: string };

/** How often a running repair's progress is read. */
const PROGRESS_POLL_MS = 2000;

function formatMiB(bytes: number): string {
  return `${Math.max(1, Math.round(bytes / (1024 * 1024))).toLocaleString()} MiB`;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

interface VersionRepairNoticesProps {
  appId: string | null | undefined;
  installedVersions: readonly string[];
  /** Called after a repair finishes, so the version lists are read again. */
  onRepaired?: () => void;
}

/**
 * Installed versions the backend says need a repair, each with what the
 * repair downloads and a button that runs it. The backend decides which
 * versions need one; versions that need none show nothing.
 */
export function VersionRepairNotices({ appId, installedVersions, onRepaired }: VersionRepairNoticesProps) {
  const [repairs, setRepairs] = useState<Record<string, RepairState>>({});
  const [lookupError, setLookupError] = useState<string | null>(null);
  const mounted = useRef(true);
  const versionsKey = installedVersions.join('\n');

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const lookUp = useCallback(async () => {
    // Without the desktop backend (a browser preview) there is nothing to ask.
    if (!appId || !isAPIAvailable()) return;
    const found: Record<string, RepairState> = {};
    const errors: string[] = [];
    for (const tag of versionsKey ? versionsKey.split('\n') : []) {
      try {
        const outcome = await versionsAPI.getVersionRepair(tag, appId);
        if (outcome.repair) {
          found[tag] = { kind: 'offered', plan: outcome.repair };
        }
      } catch (error) {
        errors.push(`${tag}: ${errorText(error)}`);
      }
    }
    if (!mounted.current) return;
    setRepairs(found);
    setLookupError(errors.length > 0 ? errors.join('; ') : null);
  }, [appId, versionsKey]);

  useEffect(() => {
    void lookUp();
  }, [lookUp]);

  const watch = useCallback(
    async (tag: string, plan: RepairPlan) => {
      if (!appId) return;
      for (;;) {
        await new Promise((resolve) => setTimeout(resolve, PROGRESS_POLL_MS));
        if (!mounted.current) return;
        let progress;
        try {
          progress = await versionsAPI.getInstallationProgress(appId);
        } catch (error) {
          setRepairs((current) => ({ ...current, [tag]: { kind: 'failed', plan, error: errorText(error) } }));
          return;
        }
        if (!progress || progress.tag !== tag) continue;
        if (progress.success === false) {
          setRepairs((current) => ({
            ...current,
            [tag]: { kind: 'failed', plan, error: progress.error ?? 'The repair failed' },
          }));
          return;
        }
        if (progress.success === true) {
          await lookUp();
          onRepaired?.();
          return;
        }
        setRepairs((current) => ({
          ...current,
          [tag]: { kind: 'repairing', plan, downloadedBytes: progress.downloadedBytes },
        }));
      }
    },
    [appId, lookUp, onRepaired]
  );

  const repair = useCallback(
    async (tag: string, plan: RepairPlan) => {
      if (!appId) return;
      setRepairs((current) => ({ ...current, [tag]: { kind: 'repairing', plan, downloadedBytes: 0 } }));
      try {
        const outcome = await versionsAPI.repairVersion(tag, appId);
        if (!outcome.success) {
          const error = 'error' in outcome ? outcome.error : 'The repair could not start';
          setRepairs((current) => ({ ...current, [tag]: { kind: 'failed', plan, error } }));
          return;
        }
      } catch (error) {
        setRepairs((current) => ({ ...current, [tag]: { kind: 'failed', plan, error: errorText(error) } }));
        return;
      }
      await watch(tag, plan);
    },
    [appId, watch]
  );

  const entries = Object.entries(repairs);
  if (entries.length === 0 && !lookupError) return null;
  return (
    <div className="mb-3 flex flex-col gap-2" aria-label="Versions that need a repair">
      {entries.map(([tag, state]) => (
        <div
          key={tag}
          role="status"
          className="flex items-start justify-between gap-3 rounded border border-[hsl(var(--accent-warning))]/30 bg-[hsl(var(--accent-warning))]/10 px-3 py-2 text-sm text-[hsl(var(--text-primary))]"
        >
          <div className="flex min-w-0 flex-col gap-1">
            <span className="flex items-center gap-2 font-medium">
              <AlertCircle aria-hidden="true" size={14} className="shrink-0 text-[hsl(var(--accent-warning))]" />
              {tag} needs a repair
            </span>
            <span className="text-xs text-[hsl(var(--text-secondary))]">{state.plan.reason}</span>
            {state.kind === 'repairing' && (
              <span className="flex items-center gap-2 text-xs text-[hsl(var(--text-secondary))]">
                <Loader2 aria-hidden="true" size={12} className="animate-spin" />
                Repairing · {formatMiB(state.downloadedBytes)} of {formatMiB(state.plan.download_bytes)}
              </span>
            )}
            {state.kind === 'failed' && (
              <span className="text-xs text-[hsl(var(--accent-error))]">{state.error}</span>
            )}
          </div>
          <button
            type="button"
            disabled={state.kind === 'repairing'}
            onClick={() => void repair(tag, state.plan)}
            className="flex shrink-0 items-center gap-1 rounded border border-[hsl(var(--border-control))] px-3 py-1 text-xs transition-colors hover:bg-[hsl(var(--surface-interactive-hover))] disabled:opacity-50"
          >
            <Wrench aria-hidden="true" size={12} />
            {state.kind === 'failed' ? 'Retry repair' : 'Repair'} ({formatMiB(state.plan.download_bytes)})
          </button>
        </div>
      ))}
      {lookupError && (
        <p className="text-xs text-[hsl(var(--accent-error))]">Could not check versions for repairs: {lookupError}</p>
      )}
    </div>
  );
}
