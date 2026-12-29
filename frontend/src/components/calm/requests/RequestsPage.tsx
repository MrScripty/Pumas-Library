import { useMemo, useState } from 'react';
import { Box, Clock, LoaderCircle, Play, Square, X } from 'lucide-react';
import type { ModelInfo } from '../../../types/apps';
import type { RequestSchedulerSettings, RequestSchedulerState } from '../../../types/api-access';
import { useCallers } from '../../../hooks/useCallers';
import { useRequestScheduler } from '../../../hooks/useRequestScheduler';
import { formatDay } from '../access/accessText';
import { formatTokens } from '../format';
import { RowAct } from '../RowAct';
import { durationText } from '../usage/usageText';

type Change = ReturnType<typeof useRequestScheduler>['change'];
type Name = (modelId: string) => string;

const GIB = 1024 ** 3;
const waited = (ms: number) => durationText(ms / 1000);

/** A reason with the names the rows use. The backend knows the models by id. */
function withNames(reason: string, { loading, running, waiting }: RequestSchedulerState['queue'], name: Name) {
  const ids = new Set([loading, ...running, ...waiting].flatMap((entry) => (entry ? [entry.model_id] : [])));
  // The longest first: one id can be the start of another.
  return [...ids]
    .sort((a, b) => b.length - a.length)
    .reduce((text, id) => text.replaceAll(id, () => name(id)), reason);
}

/**
 * Loading models on demand (ADR 0021): the switch, the requests that wait, who
 * may cause a load, and the limits. A projection of the backend, which decides
 * everything and gives each reason shown here.
 */
export function RequestsPage({ libraryModels }: { libraryModels: readonly ModelInfo[] }) {
  const { scheduler, refusal, busy, change } = useRequestScheduler();
  const names = useMemo(() => new Map(libraryModels.map((model) => [model.id, model.name])), [libraryModels]);
  const name: Name = (id) => names.get(id) ?? id;
  return (
    <div className="view" data-testid="requests-view">
      <div className="view-head">
        <div>
          <h1>Requests</h1>
          <p className="sub note">What apps ask the models of this Pumas, and what waits</p>
        </div>
      </div>
      <div className="page-notes">
        {refusal && <p className="message error" role="alert" data-testid="requests-refusal">{refusal}</p>}
        {scheduler?.problem && scheduler.problem !== refusal && (
          <p className="message warn" role="status" data-testid="requests-problem">{scheduler.problem}</p>
        )}
      </div>
      {scheduler ? (
        <Scheduler scheduler={scheduler} name={name} busy={busy} change={change} />
      ) : (
        !refusal && <p className="note" role="status">Loading…</p>
      )}
    </div>
  );
}

function Scheduler({ scheduler, name, busy, change }: {
  scheduler: RequestSchedulerState;
  name: Name;
  busy: boolean;
  change: Change;
}) {
  const { enabled, queue } = scheduler;
  return (
    <>
      <section className="section" aria-label="Loading on demand">
        <div className="field">
          <span id="requests-on">
            Load models on demand
            <small>A request for a model that is not loaded waits while Pumas loads it, instead of being refused.</small>
          </span>
          <button
            type="button"
            className="switch"
            role="switch"
            aria-checked={enabled}
            aria-labelledby="requests-on"
            onClick={() => {
              // Disabling it while it saves would take the focus from it.
              if (!busy) void change((api) => api.set_request_scheduler({ enabled: !enabled }));
            }}
          />
        </div>
      </section>
      {(enabled || queue.loading || queue.running.length > 0) && (
        <Queue queue={queue} name={name} busy={busy} change={change} />
      )}
      {enabled && <Keys allowed={scheduler.keys_that_load} busy={busy} change={change} />}
      {enabled && <Limits settings={scheduler.settings} mostPlaces={scheduler.most_places} busy={busy} change={change} />}
      <Runs runs={scheduler.model_runs} name={name} busy={busy} change={change} />
    </>
  );
}

function Queue({ queue, name, busy, change }: {
  queue: RequestSchedulerState['queue'];
  name: Name;
  busy: boolean;
  change: Change;
}) {
  const callers = useCallers();
  const { loading, waiting, running } = queue;
  return (
    <section className="section" aria-labelledby="requests-now-h" data-testid="requests-queue">
      <div className="sec-h">
        <h2 id="requests-now-h">Now</h2>
      </div>
      {!loading && waiting.length + running.length === 0 ? (
        <p className="note">Nothing runs or waits.</p>
      ) : (
        <ul className="list">
          {loading && (
            <li className="li" aria-label={`Loading ${name(loading.model_id)}`}>
              <LoaderCircle className="i sm spin" aria-hidden="true" />
              <span className="name">
                <span className="n1">{name(loading.model_id)}</span>
                <span className="n2">
                  {['Loading', loading.usual_ms !== null && `took ${waited(loading.usual_ms)} the last time`]
                    .filter(Boolean)
                    .join(' · ')}
                </span>
              </span>
              <span className="meta">{waited(loading.elapsed_ms)}</span>
              {loading.can_be_stopped && (
                <RowAct
                  label={`Stop loading ${name(loading.model_id)}`}
                  disabled={busy}
                  onClick={() => void change(async (api) => {
                    const { model_id, profile_id } = loading;
                    const stopped = await api.unserve_model({ model_id, profile_id });
                    const now = await api.get_request_scheduler();
                    return stopped.unloaded ? now : { ...now, success: false, reason: stopped.error ?? 'The load was not stopped.' };
                  })}
                >
                  <Square className="i sm" aria-hidden="true" />
                </RowAct>
              )}
            </li>
          )}
          {running.map((entry) => (
            <li key={`${entry.model_id} ${entry.profile_id}`} className="li" aria-label={`Running on ${name(entry.model_id)}`}>
              <Play className="i sm" aria-hidden="true" />
              <span className="name">
                <span className="n1">{name(entry.model_id)}</span>
                <span className="n2">Running</span>
              </span>
              <span className="meta">{entry.requests === 1 ? '1 request' : `${entry.requests} requests`}</span>
            </li>
          ))}
          {waiting.map((request) => {
            const caller = callers.names.get(request.caller) ?? request.caller;
            return (
              <li key={request.id} className="li" aria-label={`${caller} waits for ${name(request.model_id)}`}>
                <Clock className="i sm" aria-hidden="true" />
                <span className="name">
                  <span className="n1">{name(request.model_id)}</span>
                  <span className="n2">{[caller, request.app, request.group, withNames(request.reason, queue, name)].filter(Boolean).join(' · ')}</span>
                </span>
                <span className="meta">{waited(request.waited_ms)}</span>
                <RowAct
                  label={`Cancel the request of ${caller}`}
                  disabled={busy}
                  onClick={() => void change((api) => api.cancel_waiting_request(request.id))}
                >
                  <X className="i sm" aria-hidden="true" />
                </RowAct>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}

function Keys({ allowed, busy, change }: { allowed: readonly string[]; busy: boolean; change: Change }) {
  const { keys } = useCallers();
  if (keys.length === 0) return null;
  return (
    <section className="section" aria-labelledby="requests-keys-h" data-testid="requests-keys">
      <div className="sec-h">
        <h2 id="requests-keys-h">Endpoint keys that may have models loaded</h2>
        <p>Others only use what is loaded</p>
      </div>
      {keys.map((key) => {
        const may = allowed.includes(key.id);
        return (
          <div key={key.id} className="field">
            <span id={`requests-key-${key.id}`}>
              {key.label}
              {key.user && <small>{key.user}</small>}
            </span>
            <button
              type="button"
              className="switch"
              role="switch"
              aria-checked={may}
              aria-labelledby={`requests-key-${key.id}`}
              onClick={() => {
                if (!busy) void change((api) => api.set_key_may_load(key.id, !may));
              }}
            />
          </div>
        );
      })}
    </section>
  );
}

/** What the form holds: the text as it is typed. */
const textOf = (settings: RequestSchedulerSettings) => ({
  minutes: String(settings.max_wait_seconds / 60),
  places: String(settings.places),
  gpu: String(settings.keep_free_gpu_bytes / GIB),
  system: String(settings.keep_free_system_bytes / GIB),
});

function Limits({ settings, mostPlaces, busy, change }: {
  settings: RequestSchedulerSettings;
  mostPlaces: number;
  busy: boolean;
  change: Change;
}) {
  /** Only while it differs from what is saved. */
  const [draft, setDraft] = useState<ReturnType<typeof textOf> | null>(null);
  const text = draft ?? textOf(settings);
  const field = (key: keyof typeof text, label: string, limits: { min: number; max?: number; step: number | 'any' }) => (
    <label>
      <span className="lbl">{label}</span>
      <input
        className="input"
        type="number"
        required
        {...limits}
        value={text[key]}
        onChange={(event) => setDraft({ ...text, [key]: event.target.value })}
      />
    </label>
  );
  return (
    <section className="section" aria-labelledby="requests-limits-h">
      <div className="sec-h">
        <h2 id="requests-limits-h">Limits</h2>
        <p>Memory that other programs use never counts as free</p>
      </div>
      <form
        className="access-form"
        aria-label="Limits"
        onSubmit={(event) => {
          event.preventDefault();
          void change((api) => api.set_request_scheduler({
            settings: {
              max_wait_seconds: Math.round(Number(text.minutes) * 60),
              places: Number(text.places),
              keep_free_gpu_bytes: Math.round(Number(text.gpu) * GIB),
              keep_free_system_bytes: Math.round(Number(text.system) * GIB),
            },
          })).then((saved) => {
            if (saved) setDraft(null);
          });
        }}
      >
        {field('minutes', 'Longest wait (minutes)', { min: 0, step: 'any' })}
        {field('places', 'Requests that may wait', { min: 1, max: mostPlaces, step: 1 })}
        {field('gpu', 'Keep free on the GPU (GB)', { min: 0, step: 'any' })}
        {field('system', 'Keep free in RAM (GB)', { min: 0, step: 'any' })}
        {draft && (
          <>
            <button type="submit" className="btn primary" disabled={busy}>Save</button>
            <button type="button" className="btn quiet" onClick={() => setDraft(null)}>Cancel</button>
          </>
        )}
      </form>
    </section>
  );
}

function Runs({ runs, name, busy, change }: {
  runs: RequestSchedulerState['model_runs'];
  name: Name;
  busy: boolean;
  change: Change;
}) {
  if (runs.length === 0) return null;
  return (
    <details className="adv">
      <summary>
        Settings that models last ran with <span className="note">{runs.length}</span>
      </summary>
      <p className="note">A model that is loaded on demand starts with these again. Pumas chooses settings for the others.</p>
      <ul className="list">
        {runs.map((run) => (
          <li key={`${run.model_id} ${run.profile_id}`} className="li" aria-label={name(run.model_id)}>
            <Box className="i sm" aria-hidden="true" />
            <span className="name">
              <span className="n1">{name(run.model_id)}</span>
              <span className="n2">
                {[
                  run.model_alias && `as ${run.model_alias}`,
                  run.profile_id,
                  run.context_size !== null && `${formatTokens(run.context_size)} context`,
                  `loaded in ${waited(run.load_ms)}`,
                ].filter(Boolean).join(' · ')}
              </span>
            </span>
            <span className="meta">{formatDay(run.started_at)}</span>
            <RowAct
              label={`Forget the settings of ${name(run.model_id)}`}
              disabled={busy}
              onClick={() => void change((api) => api.forget_model_run(run.model_id, run.profile_id))}
            >
              <X className="i sm" aria-hidden="true" />
            </RowAct>
          </li>
        ))}
      </ul>
    </details>
  );
}
