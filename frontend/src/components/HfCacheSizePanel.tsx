/**
 * Hugging Face cache size: a projection of the backend's one size bound over
 * the search cache, repository trees and model details (#376). The backend
 * owns the bound, measures the stores and evicts; this panel only shows the
 * figures and sends a new size.
 */

import { useCallback, useRef, useState } from 'react';
import { ChevronDown, ChevronUp, Database, Loader2, RefreshCw } from 'lucide-react';
import { api, isAPIAvailable } from '../api/adapter';
import type { HfCacheSettingsOutcome } from '@pumas/desktop-contract';

type HfCacheSettings = NonNullable<HfCacheSettingsOutcome['settings']>;

const BYTES_PER_GB = 1_000_000_000;

/** Decimal units, matching the size field, which is in GB of 10^9 bytes. */
function formatBytes(bytes: number): string {
  if (bytes < 1_000) return `${bytes} B`;
  if (bytes < 1_000_000) return `${(bytes / 1_000).toFixed(1)} kB`;
  if (bytes < BYTES_PER_GB) return `${(bytes / 1_000_000).toFixed(1)} MB`;
  return `${(bytes / BYTES_PER_GB).toFixed(2)} GB`;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : 'The Hugging Face cache size could not be read.';
}

/** The settings from an outcome, or the backend's reason it has none. */
function settingsOf(outcome: HfCacheSettingsOutcome): { settings: HfCacheSettings } | { error: string } {
  if (outcome.success && outcome.settings) return { settings: outcome.settings };
  return { error: outcome.error ?? 'The Hugging Face cache size could not be read.' };
}

export function HfCacheSizePanel() {
  const [expanded, setExpanded] = useState(false);
  const [settings, setSettings] = useState<HfCacheSettings | null>(null);
  const [draftGb, setDraftGb] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const generation = useRef(0);

  const apply = useCallback((next: HfCacheSettings) => {
    setSettings(next);
    // Exact, so saving an untouched field keeps the bound to the byte.
    setDraftGb(String(next.max_bytes / BYTES_PER_GB));
  }, []);

  const refresh = useCallback(async () => {
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    try {
      const result = settingsOf(await api.get_hf_cache_settings());
      if (current !== generation.current) return;
      if ('settings' in result) apply(result.settings);
      else setError(result.error);
    } catch (cause) {
      if (current === generation.current) setError(errorText(cause));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  }, [apply]);

  const save = useCallback(async (maxBytes: number) => {
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    setNotice(null);
    try {
      const result = settingsOf(await api.set_hf_cache_settings(maxBytes));
      if (current !== generation.current) return;
      if ('settings' in result) {
        apply(result.settings);
        const evicted = result.settings.evicted_records;
        setNotice(evicted > 0
          ? `Saved. ${evicted} oldest ${evicted === 1 ? 'record was' : 'records were'} removed to fit.`
          : 'Saved.');
        if (result.settings.eviction_error) setError(result.settings.eviction_error);
      } else {
        setError(result.error);
      }
    } catch (cause) {
      if (current === generation.current) setError(errorText(cause));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  }, [apply]);

  if (!isAPIAvailable()) return null;

  const toggle = () => {
    const next = !expanded;
    setExpanded(next);
    if (next) void refresh();
  };

  const draftBytes = Math.round(Number(draftGb) * BYTES_PER_GB);
  const draftValid = draftGb.trim() !== '' && Number.isFinite(draftBytes) && draftBytes > 0;

  return (
    <div className="bg-[hsl(var(--launcher-bg-tertiary)/0.3)] rounded-lg border border-[hsl(var(--launcher-border)/0.5)]">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={expanded}
        aria-controls="hf-cache-size-body"
        className="w-full px-4 py-3 flex items-center justify-between hover:bg-[hsl(var(--launcher-bg-tertiary)/0.5)] transition-colors rounded-lg"
      >
        <span className="flex items-center gap-3">
          <Database aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
          <span className="text-sm font-medium text-[hsl(var(--launcher-text-primary))]">Hugging Face cache</span>
          {settings && (
            <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
              {formatBytes(settings.used_bytes)} of {formatBytes(settings.max_bytes)}
            </span>
          )}
          {loading && <Loader2 aria-label="Loading" className="w-4 h-4 animate-spin text-[hsl(var(--launcher-text-secondary))]" />}
        </span>
        {expanded ? (
          <ChevronUp aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
        ) : (
          <ChevronDown aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
        )}
      </button>
      {expanded && (
        <div id="hf-cache-size-body" className="px-4 pb-4 space-y-3 text-sm">
          <div className="flex items-center gap-3 flex-wrap">
            <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
              Saved searches, repository file lists and model details share one size. Nothing expires with age;
              when the cache is full, the oldest saved results are removed first.
            </span>
            <button type="button" className="btn quiet" disabled={loading} onClick={() => void refresh()}>
              <RefreshCw aria-hidden="true" className="i sm" />
              Refresh
            </button>
          </div>
          {error && <p className="message error" role="alert">{error}</p>}
          {notice && <p className="note" role="status">{notice}</p>}
          {settings && (
            <>
              <ul className="text-xs text-[hsl(var(--launcher-text-tertiary))]" aria-label="Hugging Face cache use">
                <li>Saved searches: {formatBytes(settings.search_cache_bytes)}</li>
                <li>Repository file lists: {formatBytes(settings.repo_tree_bytes)}</li>
                <li>Model details: {formatBytes(settings.model_detail_bytes)}</li>
              </ul>
              <form
                className="flex items-center gap-3 flex-wrap"
                onSubmit={(event) => {
                  event.preventDefault();
                  if (draftValid) void save(draftBytes);
                }}
              >
                <label className="flex items-center gap-2">
                  <span>Cache size (GB)</span>
                  <input
                    type="number"
                    min="0.01"
                    step="any"
                    value={draftGb}
                    disabled={!settings.max_bytes_settable || loading}
                    onChange={(event) => setDraftGb(event.target.value)}
                  />
                </label>
                <button type="submit" className="btn" disabled={!settings.max_bytes_settable || loading || !draftValid}>
                  Save
                </button>
                <button
                  type="button"
                  className="btn quiet"
                  disabled={!settings.max_bytes_settable || loading || settings.max_bytes === settings.default_max_bytes}
                  onClick={() => void save(settings.default_max_bytes)}
                >
                  Use default ({formatBytes(settings.default_max_bytes)})
                </button>
              </form>
              {!settings.max_bytes_settable && settings.max_bytes_unsettable_reason && (
                <p className="note">{settings.max_bytes_unsettable_reason}</p>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
