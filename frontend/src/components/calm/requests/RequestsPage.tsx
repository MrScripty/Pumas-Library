import { useMemo, useState } from 'react';
import { Box, Clock, Cloud, LoaderCircle, Pin, PinOff, Play, Square, TriangleAlert, X, type LucideIcon } from 'lucide-react';
import type { ModelInfo } from '../../../types/apps';
import type { FailedUnload, UnloadInProgress } from '../../../types/api-serving';
import type { RequestSchedulerSettings, RequestSchedulerState } from '../../../types/api-access';
import { useCallers } from '../../../hooks/useCallers';
import { useRemoteProviders, type RemoteProvidersState } from '../../../hooks/useRemoteProviders';
import { useRequestScheduler } from '../../../hooks/useRequestScheduler';
import { formatDay } from '../access/accessText';
import { formatTokens } from '../format';
import { ForceStop, UnloadProgress } from '../ForceStop';
import { RowAct } from '../RowAct';
import { durationText } from '../usage/usageText';

type Change = ReturnType<typeof useRequestScheduler>['change'];
type Name = (modelId: string) => string;

const GIB = 1024 ** 3;
const waited = (ms: number) => durationText(ms / 1000);

/** A reason with the names the rows use. The backend knows the models by id. */
function withNames(reason: string, { loading, loaded, waiting }: RequestSchedulerState['queue'], name: Name) {
  const ids = new Set([loading, ...loaded, ...waiting].flatMap((entry) => (entry ? [entry.model_id] : [])));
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
const NO_UNLOADS: readonly UnloadInProgress[] = [];
const NO_FAILED_UNLOADS: readonly FailedUnload[] = [];

export function RequestsPage({ libraryModels, unloads = NO_UNLOADS, failedUnloads = NO_FAILED_UNLOADS }: {
  libraryModels: readonly ModelInfo[];
  /** The models that the owner unloads now. */
  unloads?: readonly UnloadInProgress[] | undefined;
  /** The models that stayed when the owner unloaded them. */
  failedUnloads?: readonly FailedUnload[] | undefined;
}) {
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
        <Scheduler scheduler={scheduler} unloads={unloads} failedUnloads={failedUnloads} name={name} busy={busy} change={change} />
      ) : (
        !refusal && <p className="note" role="status">Loading…</p>
      )}
    </div>
  );
}

function Scheduler({ scheduler, unloads, failedUnloads, name, busy, change }: {
  scheduler: RequestSchedulerState;
  unloads: readonly UnloadInProgress[];
  failedUnloads: readonly FailedUnload[];
  name: Name;
  busy: boolean;
  change: Change;
}) {
  const { enabled, queue } = scheduler;
  const { providers } = useRemoteProviders();
  return (
    <>
      <section className="section" aria-label="Loading on demand">
        <div className="field">
          <span id="requests-on">
            Load models on demand
            <small>
              A request for a model that is not loaded waits while Pumas loads it, instead of being refused. When memory
              is short, Pumas unloads what it loaded this way and nobody uses. A request for a cloud model waits when its
              provider asks for a pause.
            </small>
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
      {(enabled || queue.loading || queue.unloading || unloads.length + failedUnloads.length > 0) && (
        <Queue queue={queue} unloads={unloads} failedUnloads={failedUnloads} cloud={providers} pinned={scheduler.pinned_models} name={name} busy={busy} change={change} />
      )}
      {enabled && <Unloading scheduler={scheduler} name={name} busy={busy} change={change} />}
      {enabled && (
        <>
          <Keys
            id="requests-keys"
            title="Endpoint keys that may have models loaded"
            hint="Others only use what is loaded"
            allowed={scheduler.keys_that_load}
            busy={busy}
            allow={(key, may) => void change((api) => api.set_key_may_load(key, may))}
          />
          <Keys
            id="requests-first"
            title="Endpoint keys that may go first"
            hint="When an app says that somebody is waiting for the answer"
            allowed={scheduler.interactive_keys}
            busy={busy}
            allow={(key, may) => void change((api) => api.set_key_may_be_interactive(key, may))}
          />
        </>
      )}
      {enabled && <Providers providers={providers} settings={scheduler.settings} busy={busy} change={change} />}
      {enabled && <Limits settings={scheduler.settings} mostPlaces={scheduler.most_places} busy={busy} change={change} />}
      <Runs runs={scheduler.model_runs} name={name} busy={busy} change={change} />
    </>
  );
}

type Loaded = RequestSchedulerState['queue']['loaded'][number];

/** Why a model stays when its memory is needed, or how long nobody used it. */
function stays(model: Loaded): string {
  if (model.kept === 'pinned') return 'Stays loaded';
  if (model.requests > 0) return 'In use';
  if (model.kept === 'started_by_owner') return 'You started it';
  if (model.kept === 'leased') return 'An app keeps it loaded';
  return `Not used for ${waited(model.idle_ms)}`;
}

function Queue({ queue, unloads, failedUnloads, cloud, pinned, name, busy, change }: {
  queue: RequestSchedulerState['queue'];
  unloads: readonly UnloadInProgress[];
  failedUnloads: readonly FailedUnload[];
  cloud: RemoteProvidersState['providers'];
  pinned: readonly string[];
  name: Name;
  busy: boolean;
  change: Change;
}) {
  const callers = useCallers();
  const { loading, unloading, waiting, loaded, leases, changes, providers } = queue;
  const leaves = (model: Loaded) => [...unloads, ...(unloading ? [unloading] : [])].some(
    (unload) => unload.model_id === model.model_id && unload.profile_id === model.profile_id
  );
  const providerName = (id: string) => cloud?.find((provider) => provider.id === id)?.display_name ?? id;
  return (
    <section className="section" aria-labelledby="requests-now-h" data-testid="requests-queue">
      <div className="sec-h">
        <h2 id="requests-now-h">Now</h2>
      </div>
      {!loading && !unloading && waiting.length + loaded.length + providers.length + unloads.length + failedUnloads.length === 0 ? (
        <p className="note">Nothing is loaded and nothing waits.</p>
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
          {unloading && (
            <li className="li" aria-label={`Unloading ${name(unloading.model_id)}`}>
              <LoaderCircle className="i sm spin" aria-hidden="true" />
              <span className="name">
                <span className="n1">{name(unloading.model_id)}</span>
                <span className="n2">Unloading · {withNames(unloading.reason, queue, name)}</span>
              </span>
              <span className="meta">{waited(unloading.elapsed_ms)}</span>
            </li>
          )}
          {unloads.map((unload) => (
            <li key={`${unload.model_id} ${unload.profile_id}`} className="li" aria-label={`Unloading ${name(unload.model_id)}`}>
              <LoaderCircle className="i sm spin" aria-hidden="true" />
              <span className="name">
                <span className="n1">{name(unload.model_id)}</span>
                <span className="n2">You stopped it</span>
              </span>
              <UnloadProgress unload={unload} modelName={name(unload.model_id)} nameOf={name} />
            </li>
          ))}
          {failedUnloads.map((failed) => (
            <li key={`${failed.model_id} ${failed.profile_id}`} className="li" aria-label={`Could not unload ${name(failed.model_id)}`}>
              <TriangleAlert className="i sm" aria-hidden="true" />
              <span className="name">
                <span className="n1">{name(failed.model_id)}</span>
                <span className="n2" role="status">Could not unload it: {failed.reason}</span>
              </span>
              {failed.force_also_stops && failed.force_also_stops.length > 0 && (
                <span className="meta unload">
                  <ForceStop
                    modelId={failed.model_id}
                    profileId={failed.profile_id}
                    modelName={name(failed.model_id)}
                    alsoStops={failed.force_also_stops.map(name)}
                    slim
                  />
                </span>
              )}
            </li>
          ))}
          {loaded.filter((model) => !leaves(model)).map((model) => {
            const isPinned = pinned.includes(model.model_id);
            return (
              <li key={`${model.model_id} ${model.profile_id}`} className="li" aria-label={`${name(model.model_id)} is loaded`}>
                <Play className="i sm" aria-hidden="true" />
                <span className="name">
                  <span className="n1">{name(model.model_id)}</span>
                  <span className="n2">{stays(model)}</span>
                </span>
                {model.requests > 0 && (
                  <span className="meta">{model.requests === 1 ? '1 request' : `${model.requests} requests`}</span>
                )}
                <RowAct
                  label={isPinned ? `Let ${name(model.model_id)} be unloaded` : `Keep ${name(model.model_id)} loaded`}
                  disabled={busy}
                  onClick={() => void change((api) => api.set_model_pinned(model.model_id, !isPinned))}
                >
                  {isPinned ? <PinOff className="i sm" aria-hidden="true" /> : <Pin className="i sm" aria-hidden="true" />}
                </RowAct>
              </li>
            );
          })}
          {leases.map((lease) => {
            const caller = lease.app ?? callers.names.get(lease.caller) ?? lease.caller;
            return (
              <li key={lease.id} className="li" aria-label={`${caller} keeps ${name(lease.model_id)} loaded`}>
                <Pin className="i sm" aria-hidden="true" />
                <span className="name">
                  <span className="n1">{caller}</span>
                  <span className="n2">Keeps {name(lease.model_id)} loaded</span>
                </span>
                <span className="meta">{waited(lease.left_ms)} left</span>
                <RowAct
                  label={`Stop ${caller} from keeping ${name(lease.model_id)} loaded`}
                  disabled={busy}
                  onClick={() => void change((api) => api.end_model_lease(lease.id))}
                >
                  <X className="i sm" aria-hidden="true" />
                </RowAct>
              </li>
            );
          })}
          {providers.map((provider) => (
            <li key={provider.provider_id} className="li" aria-label={`Requests at ${providerName(provider.provider_id)}`}>
              <Cloud className="i sm" aria-hidden="true" />
              <span className="name">
                <span className="n1">{providerName(provider.provider_id)}</span>
                <span className="n2">
                  {[
                    provider.closed_ms !== null ? `Asked for a pause, ${waited(provider.closed_ms)} left` : 'Cloud provider in use',
                    provider.limit !== null && `at most ${provider.limit} at once`,
                  ].filter(Boolean).join(' · ')}
                </span>
              </span>
              {provider.running > 0 && (
                <span className="meta">{provider.running === 1 ? '1 request' : `${provider.running} requests`}</span>
              )}
            </li>
          ))}
          {waiting.map((request) => {
            const caller = callers.names.get(request.caller) ?? request.caller;
            return (
              <li key={request.id} className="li" aria-label={`${caller} waits for ${name(request.model_id)}`}>
                <Clock className="i sm" aria-hidden="true" />
                <span className="name">
                  <span className="n1">{name(request.model_id)}</span>
                  <span className="n2">{[caller, request.app, request.group, PRIORITIES[request.priority], withNames(request.reason, queue, name)].filter(Boolean).join(' · ')}</span>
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
      {changes.length > 0 && (
        <details className="adv">
          <summary>
            What Pumas loaded and unloaded <span className="note">{changes.length}</span>
          </summary>
          <ul className="list">
            {changes.map((entry, place) => {
              const { words, Icon } = CHANGES[entry.change];
              return (
                <li key={`${entry.at} ${place}`} className="li">
                  <Icon className="i sm" aria-hidden="true" />
                  <span className="name">
                    <span className="n1">{words} {name(entry.model_id)}</span>
                    <span className="n2">{withNames(entry.reason, queue, name)}</span>
                  </span>
                  <span className="meta">{new Date(entry.at).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}</span>
                </li>
              );
            })}
          </ul>
        </details>
      )}
    </section>
  );
}

/** Those that do not wait like most. */
const PRIORITIES = {
  interactive: 'may go first',
  normal: null,
  background: 'lets others go first',
} satisfies Record<RequestSchedulerState['queue']['waiting'][number]['priority'], string | null>;

const CHANGES = {
  loaded: { words: 'Loaded', Icon: Play },
  load_failed: { words: 'Could not load', Icon: TriangleAlert },
  unloaded: { words: 'Unloaded', Icon: Square },
  unload_failed: { words: 'Could not unload', Icon: TriangleAlert },
} satisfies Record<RequestSchedulerState['queue']['changes'][number]['change'], { words: string; Icon: LucideIcon }>;

function Unloading({ scheduler, name, busy, change }: {
  scheduler: RequestSchedulerState;
  name: Name;
  busy: boolean;
  change: Change;
}) {
  const { settings, pinned_models: pinned, queue } = scheduler;
  // Those that are loaded are unpinned in the list above.
  const away = pinned.filter((id) => !queue.loaded.some((model) => model.model_id === id));
  return (
    <section className="section" aria-labelledby="requests-unload-h">
      <div className="sec-h">
        <h2 id="requests-unload-h">Unloading</h2>
        <p>Never a model that is in use</p>
      </div>
      <div className="field">
        <span id="requests-unload-all">
          Also unload models you started
          <small>When their memory is needed. Off: only what was loaded for a request.</small>
        </span>
        <button
          type="button"
          className="switch"
          role="switch"
          aria-checked={settings.unload_all}
          aria-labelledby="requests-unload-all"
          onClick={() => {
            if (!busy) {
              void change((api) => api.set_request_scheduler({ settings: { ...settings, unload_all: !settings.unload_all } }));
            }
          }}
        />
      </div>
      {away.length > 0 && (
        <ul className="list" aria-label="Not loaded now, and never unloaded">
          {away.map((id) => (
            <li key={id} className="li" aria-label={name(id)}>
              <Pin className="i sm" aria-hidden="true" />
              <span className="name">
                <span className="n1">{name(id)}</span>
                <span className="n2">Stays loaded once it is</span>
              </span>
              <RowAct
                label={`Let ${name(id)} be unloaded`}
                disabled={busy}
                onClick={() => void change((api) => api.set_model_pinned(id, false))}
              >
                <PinOff className="i sm" aria-hidden="true" />
              </RowAct>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function Keys({ id, title, hint, allowed, busy, allow }: {
  id: string;
  title: string;
  hint: string;
  allowed: readonly string[];
  busy: boolean;
  allow: (key: string, may: boolean) => void;
}) {
  const { keys } = useCallers();
  if (keys.length === 0) return null;
  return (
    <section className="section" aria-labelledby={`${id}-h`} data-testid={id}>
      <div className="sec-h">
        <h2 id={`${id}-h`}>{title}</h2>
        <p>{hint}</p>
      </div>
      {keys.map((key) => {
        const may = allowed.includes(key.id);
        return (
          <div key={key.id} className="field">
            <span id={`${id}-${key.id}`}>
              {key.label}
              {key.user && <small>{key.user}</small>}
            </span>
            <button
              type="button"
              className="switch"
              role="switch"
              aria-checked={may}
              aria-labelledby={`${id}-${key.id}`}
              onClick={() => {
                if (!busy) allow(key.id, !may);
              }}
            />
          </div>
        );
      })}
    </section>
  );
}

/** How many requests may run at once at each cloud provider that is on. */
function Providers({ providers, settings, busy, change }: {
  providers: RemoteProvidersState['providers'];
  settings: RequestSchedulerSettings;
  busy: boolean;
  change: Change;
}) {
  const [draft, setDraft] = useState<Record<string, string> | null>(null);
  const limits = settings.provider_limits;
  const shown = (providers ?? []).filter((provider) => provider.enabled || provider.id in limits);
  if (shown.length === 0) return null;
  const textFor = (id: string) => draft?.[id] ?? (limits[id] === undefined ? '' : String(limits[id]));
  return (
    <section className="section" aria-labelledby="requests-cloud-h">
      <div className="sec-h">
        <h2 id="requests-cloud-h">Cloud providers</h2>
        <p>How many requests run at once at each; more of them wait</p>
      </div>
      <form
        className="access-form"
        aria-label="Cloud providers"
        onSubmit={(event) => {
          event.preventDefault();
          const typed = shown.filter(({ id }) => textFor(id).trim() !== '').map(({ id }) => [id, Number(textFor(id))]);
          const others = Object.entries(limits).filter(([id]) => !shown.some((provider) => provider.id === id));
          const provider_limits = Object.fromEntries([...others, ...typed]) as Record<string, number>;
          void change((api) => api.set_request_scheduler({ settings: { ...settings, provider_limits } })).then((saved) => {
            if (saved) setDraft(null);
          });
        }}
      >
        {shown.map(({ id, display_name }) => (
          <label key={id}>
            <span className="lbl">{display_name}</span>
            <input
              className="input"
              type="number"
              min={1}
              step={1}
              placeholder="No limit"
              value={textFor(id)}
              onChange={(event) => setDraft({ ...draft, [id]: event.target.value })}
            />
          </label>
        ))}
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

const short = (value: number) => String(Math.round(value * 100) / 100);

/** What the form holds: the text as it is typed. */
const textOf = (settings: RequestSchedulerSettings) => ({
  minutes: short(settings.max_wait_seconds / 60),
  places: String(settings.places),
  gpu: short(settings.keep_free_gpu_bytes / GIB),
  system: short(settings.keep_free_system_bytes / GIB),
  idle: settings.unload_idle_seconds ? short(settings.unload_idle_seconds / 60) : '',
  lease: short(settings.longest_lease_seconds / 60),
  ahead: String(settings.may_go_ahead),
});

function Limits({ settings, mostPlaces, busy, change }: {
  settings: RequestSchedulerSettings;
  mostPlaces: number;
  busy: boolean;
  change: Change;
}) {
  /** Only while it differs from what is saved. */
  const [draft, setDraft] = useState<ReturnType<typeof textOf> | null>(null);
  const saved = textOf(settings);
  const text = draft ?? saved;
  /** A field shows a rounded value, so one that nobody changed keeps the exact one. */
  const typed = (key: keyof typeof text, exact: number, unit: number) =>
    text[key] === saved[key] ? exact : Math.round(Number(text[key]) * unit);
  const field = (key: keyof typeof text, label: string, limits: { min: number; max?: number; step: number | 'any'; required?: boolean; placeholder?: string }) => (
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
              max_wait_seconds: typed('minutes', settings.max_wait_seconds, 60),
              places: Number(text.places),
              keep_free_gpu_bytes: typed('gpu', settings.keep_free_gpu_bytes, GIB),
              keep_free_system_bytes: typed('system', settings.keep_free_system_bytes, GIB),
              unload_all: settings.unload_all,
              unload_idle_seconds: text.idle.trim() === '' ? null : typed('idle', settings.unload_idle_seconds ?? 0, 60),
              longest_lease_seconds: typed('lease', settings.longest_lease_seconds, 60),
              may_go_ahead: Number(text.ahead),
              provider_limits: settings.provider_limits,
            },
          })).then((done) => {
            if (done) setDraft(null);
          });
        }}
      >
        {field('minutes', 'Longest wait (minutes)', { min: 0, step: 'any' })}
        {field('places', 'Requests that may wait', { min: 1, max: mostPlaces, step: 1 })}
        {field('ahead', 'Requests that may overtake one that needs another model', { min: 0, step: 1 })}
        {field('gpu', 'Keep free on the GPU (GB)', { min: 0, step: 'any' })}
        {field('system', 'Keep free in RAM (GB)', { min: 0, step: 'any' })}
        {field('idle', 'Unload when not used for (minutes)', { min: 0, step: 'any', required: false, placeholder: 'Never' })}
        {field('lease', 'An app can keep a model for (minutes)', { min: 0, step: 'any' })}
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
