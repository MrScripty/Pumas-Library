/**
 * Generated artifacts (videos, meshes) in the backend's artifact store: what
 * is kept, the retention limits in force and the recent evictions, as
 * `list_generated_artifacts` reports them. The backend evicts by age and total
 * size; this panel only shows that state and saves or deletes on request.
 */

import { useCallback, useRef, useState } from 'react';
import { ChevronDown, ChevronUp, Download, FileBox, Loader2, RefreshCw, Trash2 } from 'lucide-react';
import { api, isAPIAvailable } from '../api/adapter';
import {
  artifactUrl,
  decodeArtifactDeletion,
  decodeArtifactListing,
  decodeSaveArtifactOutcome,
  type ArtifactListing,
  type ArtifactRecord,
  type RetentionView,
} from '../api/modelOperations';
import { formatBytes } from '../utils/formatters';

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function when(unixSeconds: number): string {
  return new Date(unixSeconds * 1000).toLocaleString();
}

function duration(seconds: number): string {
  const days = seconds / 86_400;
  if (days >= 1 && Number.isInteger(days)) return `${days} ${days === 1 ? 'day' : 'days'}`;
  const hours = seconds / 3_600;
  if (hours >= 1 && Number.isInteger(hours)) return `${hours} ${hours === 1 ? 'hour' : 'hours'}`;
  return `${seconds} seconds`;
}

function sourceWords(source: string | null): string {
  if (source === 'setting') return 'set in the environment';
  if (source === 'default') return 'default';
  return '';
}

function RetentionLine({ retention, total }: { retention: RetentionView; total: number }) {
  const size = retention.max_bytes !== null
    ? `${formatBytes(total)} of ${formatBytes(retention.max_bytes)} (${sourceWords(retention.max_bytes_source)})`
    : `Size limit not in force: ${retention.max_bytes_unavailable_reason ?? 'no reason reported'}`;
  const age = retention.max_age_seconds !== null
    ? `kept for ${duration(retention.max_age_seconds)} (${sourceWords(retention.max_age_source)})`
    : `Age limit not in force: ${retention.max_age_unavailable_reason ?? 'no reason reported'}`;
  return (
    <p className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
      {size}; {age}. Older and over-limit files are removed automatically.
    </p>
  );
}

/** What produced an artifact, from the facts the backend recorded with it. */
function producedBy(artifact: ArtifactRecord): string {
  const { capability, model } = artifact.facts as { capability?: unknown; model?: unknown };
  return [typeof capability === 'string' ? capability.replaceAll('_', ' ') : null, typeof model === 'string' ? model : null]
    .filter(Boolean)
    .join(' · ');
}

function ArtifactRow({ artifact, onDeleted }: { artifact: ArtifactRecord; onDeleted: () => void }) {
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [preview, setPreview] = useState(false);
  const video = artifact.media_type.startsWith('video/');

  const save = async () => {
    setMessage(null);
    try {
      const outcome = decodeSaveArtifactOutcome(await api.save_generated_artifact(artifact.id, artifact.file));
      if (outcome.status === 'saved') setMessage(`Saved to ${outcome.path}`);
      else if (outcome.status === 'failed') setMessage(`Not saved: ${outcome.reason}`);
    } catch (cause) {
      setMessage(`Not saved: ${errorText(cause)}`);
    }
  };

  const remove = async () => {
    setBusy(true);
    setMessage(null);
    try {
      const outcome = decodeArtifactDeletion(await api.delete_generated_artifact(artifact.id));
      if (outcome.ok === true) onDeleted();
      else setMessage(outcome.ok === 'refused' ? outcome.failure.message : `The reply could not be read: ${outcome.message}`);
    } catch (cause) {
      setMessage(errorText(cause));
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  };

  const produced = producedBy(artifact);
  return (
    <li className="rounded border border-[hsl(var(--launcher-border)/0.5)] p-2 space-y-1">
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <span>
          <span className="mono">{artifact.file}</span>{' '}
          <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
            {artifact.media_type}, {formatBytes(artifact.bytes)}, {when(artifact.created_unix)}
            {produced ? `, ${produced}` : ''}
          </span>
        </span>
        <span className="flex gap-1">
          {video && (
            <button type="button" className="btn quiet" aria-expanded={preview} onClick={() => setPreview((value) => !value)}>
              {preview ? 'Hide' : 'Play'}
            </button>
          )}
          <button type="button" className="btn quiet" onClick={() => void save()}>
            <Download className="i sm" aria-hidden="true" />
            Save
          </button>
          {confirming ? (
            <>
              <button type="button" className="btn" disabled={busy} onClick={() => void remove()}>
                Delete
              </button>
              <button type="button" className="btn quiet" disabled={busy} onClick={() => setConfirming(false)}>
                Keep
              </button>
            </>
          ) : (
            <button type="button" className="btn quiet" aria-label={`Delete ${artifact.file}`} onClick={() => setConfirming(true)}>
              <Trash2 className="i sm" aria-hidden="true" />
            </button>
          )}
        </span>
      </div>
      {preview && (
        <>
          {/* A generated clip has no speech or caption track. */}
          {/* eslint-disable-next-line jsx-a11y/media-has-caption */}
          <video controls src={artifactUrl(artifact.id)} aria-label={`Play ${artifact.file}`} style={{ width: '100%', maxWidth: 480, borderRadius: 8 }} />
        </>
      )}
      {message && <p className="note" role="status">{message}</p>}
    </li>
  );
}

export function GeneratedArtifactsPanel() {
  const [expanded, setExpanded] = useState(false);
  const [listing, setListing] = useState<ArtifactListing | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const generation = useRef(0);

  const refresh = useCallback(async () => {
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    try {
      const decoded = decodeArtifactListing(await api.list_generated_artifacts());
      if (current !== generation.current) return;
      if (decoded.ok === true) setListing(decoded.value);
      else setError(decoded.ok === 'refused' ? decoded.failure.message : `The artifact list could not be read: ${decoded.message}`);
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
    if (next) void refresh();
  };

  return (
    <div className="bg-[hsl(var(--launcher-bg-tertiary)/0.3)] rounded-lg border border-[hsl(var(--launcher-border)/0.5)]">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={expanded}
        aria-controls="generated-artifacts-body"
        className="w-full px-4 py-3 flex items-center justify-between hover:bg-[hsl(var(--launcher-bg-tertiary)/0.5)] transition-colors rounded-lg"
      >
        <span className="flex items-center gap-3">
          <FileBox aria-hidden="true" className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" />
          <span className="text-sm font-medium text-[hsl(var(--launcher-text-primary))]">Generated files</span>
          {listing && (
            <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
              {listing.artifacts.length} {listing.artifacts.length === 1 ? 'file' : 'files'}, {formatBytes(listing.total_bytes)}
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
        <div id="generated-artifacts-body" className="px-4 pb-4 space-y-3 text-sm">
          <div className="flex items-center gap-3 flex-wrap">
            <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">Videos and 3D meshes that models generated.</span>
            <button type="button" className="btn quiet" disabled={loading} onClick={() => void refresh()}>
              <RefreshCw aria-hidden="true" className="i sm" />
              Refresh
            </button>
          </div>
          {error && <p className="message error" role="alert">{error}</p>}
          {listing && <RetentionLine retention={listing.retention} total={listing.total_bytes} />}
          {listing && listing.artifacts.length === 0 && <p className="note">No generated files are kept.</p>}
          {listing && listing.artifacts.length > 0 && (
            <ul className="space-y-2" aria-label="Generated files">
              {listing.artifacts.map((artifact) => (
                <ArtifactRow key={artifact.id} artifact={artifact} onDeleted={() => void refresh()} />
              ))}
            </ul>
          )}
          {listing && listing.recent_evictions.length > 0 && (
            <div>
              <p className="text-xs font-medium">Recently removed</p>
              <ul className="text-xs text-[hsl(var(--launcher-text-tertiary))]" aria-label="Recently removed">
                {listing.recent_evictions.map((eviction) => (
                  <li key={`${eviction.id}-${eviction.evicted_unix}`}>
                    {eviction.media_type}, {formatBytes(eviction.bytes)}, removed {when(eviction.evicted_unix)} by the{' '}
                    {eviction.reason} limit
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
