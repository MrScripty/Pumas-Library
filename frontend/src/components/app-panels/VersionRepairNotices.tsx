import { useCallback, useEffect, useRef, useState } from 'react';
import { AlertCircle, Loader2, Wrench } from 'lucide-react';
import { api, isAPIAvailable } from '../../api/adapter';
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
 * versions need one, and its installation progress says whether a repair is
 * running, so a repair started before this view opened is followed too.
 */
export function VersionRepairNotices({ appId, installedVersions, onRepaired }: VersionRepairNoticesProps) {
  const [repairs, setRepairs] = useState<Record<string, RepairState>>({});
  const [lookupError, setLookupError] = useState<string | null>(null);
  const mounted = useRef(true);
  const watching = useRef(new Set<string>());
  const versionsKey = installedVersions.join('\n');

  useEffect(() => {
    mounted.current = true;
    const watched = watching.current;
    return () => {
      mounted.current = false;
      watched.clear();
    };
  }, []);

  const setRepair = useCallback((tag: string, state: RepairState) => {
    setRepairs((current) => ({ ...current, [tag]: state }));
  }, []);

  const lookUpRef = useRef<() => Promise<void>>(async () => {});

  /** Follow the running repair of `tag` until it ends. */
  const watch = useCallback(
    async (tag: string, plan: RepairPlan) => {
      if (!appId || watching.current.has(tag)) return;
      watching.current.add(tag);
      try {
        for (;;) {
          await new Promise((resolve) => setTimeout(resolve, PROGRESS_POLL_MS));
          let progress;
          try {
            progress = await api.get_installation_progress(appId);
          } catch (error) {
            setRepair(tag, { kind: 'failed', plan, error: errorText(error) });
            return;
          }
          if (!mounted.current) return;
          if (!progress || progress.tag !== tag) continue;
          if (progress.success === false) {
            setRepair(tag, { kind: 'failed', plan, error: progress.error ?? 'The repair failed' });
            return;
          }
          if (progress.success === true) {
            await lookUpRef.current();
            onRepaired?.();
            return;
          }
          setRepair(tag, { kind: 'repairing', plan, downloadedBytes: progress.downloadedBytes });
        }
      } finally {
        watching.current.delete(tag);
      }
    },
    [appId, onRepaired, setRepair]
  );

  const lookUp = useCallback(async () => {
    // Without the desktop backend (a browser preview) there is nothing to ask.
    if (!appId || !isAPIAvailable()) return;
    const found: Record<string, RepairState> = {};
    const errors: string[] = [];
    for (const tag of versionsKey ? versionsKey.split('\n') : []) {
      try {
        const outcome = await api.get_version_repair(tag, appId);
        if (outcome.repair) {
          found[tag] = { kind: 'offered', plan: outcome.repair };
        }
      } catch (error) {
        errors.push(`${tag}: ${errorText(error)}`);
      }
    }
    // A repair already running (started before this view opened) is shown
    // as running and followed, not offered again.
    let running: { tag: string; downloadedBytes: number } | null = null;
    if (Object.keys(found).length > 0) {
      try {
        const progress = await api.get_installation_progress(appId);
        if (progress && progress.success === null && progress.tag in found) {
          running = { tag: progress.tag, downloadedBytes: progress.downloadedBytes };
        }
      } catch (error) {
        errors.push(errorText(error));
      }
    }
    if (!mounted.current) return;
    if (running) {
      const offered = found[running.tag];
      if (offered) {
        found[running.tag] = { kind: 'repairing', plan: offered.plan, downloadedBytes: running.downloadedBytes };
      }
    }
    setRepairs(found);
    setLookupError(errors.length > 0 ? errors.join('; ') : null);
    if (running) {
      const state = found[running.tag];
      if (state) void watch(running.tag, state.plan);
    }
  }, [appId, versionsKey, watch]);

  useEffect(() => {
    lookUpRef.current = lookUp;
  }, [lookUp]);

  useEffect(() => {
    void lookUp();
  }, [lookUp]);

  const repair = useCallback(
    async (tag: string, plan: RepairPlan) => {
      if (!appId) return;
      setRepair(tag, { kind: 'repairing', plan, downloadedBytes: 0 });
      try {
        const outcome = await api.repair_version(tag, appId);
        if (!outcome.success) {
          const error = 'error' in outcome ? outcome.error : 'The repair could not start';
          setRepair(tag, { kind: 'failed', plan, error });
          return;
        }
      } catch (error) {
        setRepair(tag, { kind: 'failed', plan, error: errorText(error) });
        return;
      }
      await watch(tag, plan);
    },
    [appId, setRepair, watch]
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
