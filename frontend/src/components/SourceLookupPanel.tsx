/**
 * Where each imported model came from, as the backend's source lookup found
 * it. The backend looks up, confirms by bytes and records every answer; this
 * panel shows those answers and lets the user retry a lookup or choose among
 * the candidate repositories, which the backend applies only when the bytes
 * match.
 */

import { useCallback, useRef, useState } from 'react';
import { ChevronDown, ChevronUp, Fingerprint, Loader2, RefreshCw } from 'lucide-react';
import { api, isAPIAvailable } from '../api/adapter';
import {
  BACKGROUND_STATES,
  decodeReidentifyReport,
  decodeSourceLookupStatus,
  localTime,
  stateWords,
  type ReidentifiedItem,
  type SourceLookupView,
} from './sourceLookup';

interface SourceLookupPanelProps {
  /** Called after a lookup answer was written, so the library can refresh. */
  onChanged?: () => Promise<void> | void;
}

interface ActionResult {
  modelId: string;
  item: ReidentifiedItem | null;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function ActionOutcome({ result }: { result: ActionResult }) {
  const { item } = result;
  if (!item) {
    return <p className="note" role="status">No lookup ran for <span className="mono">{result.modelId}</span>.</p>;
  }
  return (
    <div className="note" role="status">
      <p style={{ margin: 0 }}>
        <span className="mono">{item.model_id}</span>:{' '}
        {item.lookup ? `${stateWords(item.lookup.state)}. ${item.lookup.reason}` : 'the lookup could not run, so nothing was recorded.'}
        {item.applied ? ' The source was applied.' : ''}
      </p>
      {item.reasons.length > 0 && (
        <ul style={{ margin: '4px 0 0', paddingLeft: 18 }}>
          {item.reasons.map((reason) => <li key={reason}>{reason}</li>)}
        </ul>
      )}
    </div>
  );
}

export function SourceLookupPanel({ onChanged }: SourceLookupPanelProps) {
  const [expanded, setExpanded] = useState(false);
  const [view, setView] = useState<SourceLookupView | null>(null);
  const [loading, setLoading] = useState(false);
  // A failed status read and a failed action are reported separately, so a
  // refresh after an action does not hide the action's reason.
  const [error, setError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busyModel, setBusyModel] = useState<string | null>(null);
  const [choices, setChoices] = useState<Record<string, string>>({});
  const [lastResult, setLastResult] = useState<ActionResult | null>(null);
  // Only the newest status request may replace what is shown.
  const generation = useRef(0);

  const refresh = useCallback(async () => {
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    try {
      const decoded = decodeSourceLookupStatus(await api.get_source_lookup_status());
      if (current !== generation.current) return;
      if (decoded.ok) setView(decoded.value);
      else setError(`The source lookup status could not be read: ${decoded.message}.`);
    } catch (cause) {
      if (current === generation.current) setError(errorText(cause));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  }, []);

  if (!isAPIAvailable()) return null;

  const toggle = () => {
    const next = !expanded;
    setExpanded(next);
    if (next && !view && !loading) void refresh();
  };

  const reidentify = async (modelId: string, claim?: string) => {
    setBusyModel(modelId);
    setActionError(null);
    setLastResult(null);
    try {
      const reply = await api.reidentify_imported_models([modelId], false, claim ? { [modelId]: claim } : undefined);
      const decoded = decodeReidentifyReport(reply);
      if (!decoded.ok) {
        setActionError(`The lookup result could not be read: ${decoded.message}.`);
      } else {
        setLastResult({ modelId, item: decoded.value.find((item) => item.model_id === modelId) ?? null });
      }
      await onChanged?.();
    } catch (cause) {
      setActionError(errorText(cause));
    } finally {
      setBusyModel(null);
      void refresh();
    }
  };

  const records = view?.records ?? [];
  const confirmations = records.filter((record) => record.lookup.state === 'needs_confirmation');
  const notFound = records.filter((record) => record.lookup.state === 'lookup_not_found');
  const applied = records.filter((record) => record.lookup.state === 'applied').length;
  const waiting = (view?.status.models ?? []).filter((model) => model.state === 'deferred' || model.state === 'failed');
  const active = view ? view.status.counts.queued + view.status.counts.running > 0 : false;
  const sessionCounts = view
    ? BACKGROUND_STATES.filter((state) => view.status.counts[state] > 0)
      .map((state) => `${view.status.counts[state]} ${stateWords(state)}`)
    : [];

  return (
    <div className="bg-[hsl(var(--launcher-bg-tertiary)/0.3)] rounded-lg border border-[hsl(var(--launcher-border)/0.5)]">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={expanded}
        aria-controls="source-lookup-body"
        className="w-full px-4 py-3 flex items-center justify-between hover:bg-[hsl(var(--launcher-bg-tertiary)/0.5)] transition-colors rounded-lg"
      >
        <span className="flex items-center gap-3">
          <Fingerprint aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
          <span className="text-sm font-medium text-[hsl(var(--launcher-text-primary))]">Source lookup</span>
          {confirmations.length > 0 && (
            <span className="text-xs text-[hsl(var(--launcher-accent-warning))]">{confirmations.length} to confirm</span>
          )}
          {notFound.length > 0 && (
            <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">{notFound.length} not found</span>
          )}
          {(active || loading) && (
            <Loader2 aria-label="Looking up" className="w-4 h-4 animate-spin text-[hsl(var(--launcher-text-secondary))]" />
          )}
        </span>
        {expanded ? (
          <ChevronUp aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
        ) : (
          <ChevronDown aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
        )}
      </button>
      {expanded && (
        <div id="source-lookup-body" className="px-4 pb-4 space-y-3 text-sm">
          <p className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
            Pumas looks up where each imported model came from by comparing its bytes with published
            repositories. Only a match on the bytes is applied; name matches wait for you to choose.
          </p>
          <div className="flex items-center gap-3 flex-wrap">
            <span className="note" role="status">
              {view
                ? `Background lookup ${view.status.enabled ? 'is on' : 'is off'}`
                  + (view.status.last_pass_at ? `, last pass ${localTime(view.status.last_pass_at)}` : '')
                  + (sessionCounts.length > 0 ? `. This session: ${sessionCounts.join(', ')}.` : '. Nothing looked up this session.')
                : loading
                  ? 'Loading source lookups…'
                  : 'Source lookups not loaded.'}
            </span>
            <button type="button" className="btn quiet" disabled={loading} onClick={() => void refresh()}>
              <RefreshCw aria-hidden="true" className="i sm" />
              Refresh
            </button>
          </div>
          {error && <p className="message error" role="alert">{error}</p>}
          {actionError && <p className="message error" role="alert">{actionError}</p>}
          {lastResult && <ActionOutcome result={lastResult} />}

          {view && confirmations.length === 0 && notFound.length === 0 && waiting.length === 0 && (
            <p className="note">No model needs attention.{applied > 0 ? ` ${applied} sources were confirmed by their bytes.` : ''}</p>
          )}
          {view && applied > 0 && (confirmations.length > 0 || notFound.length > 0 || waiting.length > 0) && (
            <p className="note">{applied} sources were confirmed by their bytes.</p>
          )}

          {confirmations.length > 0 && (
            <section aria-labelledby="source-lookup-confirm" className="space-y-2">
              <h3 id="source-lookup-confirm" className="text-sm font-medium">Choose a source</h3>
              {confirmations.map(({ model_id: modelId, lookup }) => {
                const candidates = lookup.candidates ?? [];
                const chosen = choices[modelId] ?? '';
                return (
                  <fieldset key={modelId} className="rounded border p-3 space-y-2" disabled={busyModel !== null}>
                    <legend className="mono text-xs">{modelId}</legend>
                    <p className="note" style={{ margin: 0 }}>{lookup.reason}</p>
                    {candidates.map((candidate) => (
                      <label key={candidate} className="flex items-center gap-2">
                        <input
                          type="radio"
                          name={`source-${modelId}`}
                          value={candidate}
                          checked={chosen === candidate}
                          onChange={() => setChoices((previous) => ({ ...previous, [modelId]: candidate }))}
                        />
                        <span className="mono">{candidate}</span>
                      </label>
                    ))}
                    <div className="flex items-center gap-2">
                      <button
                        type="button"
                        className="btn"
                        disabled={!chosen || busyModel !== null}
                        onClick={() => void reidentify(modelId, chosen)}
                      >
                        {busyModel === modelId && <Loader2 aria-hidden="true" className="i sm animate-spin" />}
                        Confirm
                      </button>
                      <span className="note">Applied only if this repository publishes the same bytes.</span>
                    </div>
                  </fieldset>
                );
              })}
            </section>
          )}

          {notFound.length > 0 && (
            <section aria-labelledby="source-lookup-missing" className="space-y-2">
              <h3 id="source-lookup-missing" className="text-sm font-medium">No source found</h3>
              <ul className="space-y-2" style={{ listStyle: 'none', padding: 0, margin: 0 }}>
                {notFound.map(({ model_id: modelId, lookup }) => (
                  <li key={modelId} className="flex items-start justify-between gap-3 rounded border p-3">
                    <span>
                      <span className="mono block">{modelId}</span>
                      <span className="note block">{localTime(lookup.at)}: {lookup.reason}</span>
                    </span>
                    <button
                      type="button"
                      className="btn"
                      aria-label={`Retry the source lookup for ${modelId}`}
                      disabled={busyModel !== null}
                      onClick={() => void reidentify(modelId)}
                    >
                      {busyModel === modelId && <Loader2 aria-hidden="true" className="i sm animate-spin" />}
                      Retry
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          )}

          {waiting.length > 0 && (
            <section aria-labelledby="source-lookup-waiting" className="space-y-2">
              <h3 id="source-lookup-waiting" className="text-sm font-medium">Waiting to retry</h3>
              <ul className="space-y-1" style={{ listStyle: 'none', padding: 0, margin: 0 }}>
                {waiting.map((model) => (
                  <li key={model.model_id} className="note">
                    <span className="mono">{model.model_id}</span>: {stateWords(model.state)}
                    {model.reason ? `. ${model.reason}` : ''}
                    {model.retry_at ? `. Next try ${localTime(model.retry_at)}.` : ''}
                  </li>
                ))}
              </ul>
            </section>
          )}
        </div>
      )}
    </div>
  );
}
