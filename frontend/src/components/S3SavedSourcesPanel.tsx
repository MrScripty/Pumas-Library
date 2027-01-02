/**
 * Saved S3 sources: list, create, edit, delete and import from one. The
 * backend validates and stores each source and keeps its keys in the OS
 * keychain; this panel shows what it reports (never a secret, only whether
 * the keychain holds one) and every refusal with its reason.
 */

import { useCallback, useEffect, useRef, useState, type SyntheticEvent } from 'react';
import { ChevronDown, ChevronUp, Database, KeyRound, Loader2 } from 'lucide-react';
import type { S3ImportOutcome } from '@pumas/desktop-contract';
import { api, isAPIAvailable } from '../api/adapter';
import type { S3KeychainStatus, S3SavedSource, S3SourcesOutcome } from '../types/api-s3-sources';
import { formatBytes } from '../utils/formatters';
import { S3LeftoverFilesPanel } from './S3LeftoverFilesPanel';
import {
  EMPTY_IMPORT,
  EMPTY_SECRET,
  configFromDraft,
  credentialModeLabel,
  displayBytes,
  draftFromSource,
  emptyDraft,
  importRequest,
  secretFromDraft,
  type ImportDraft,
  type SecretDraft,
  type SourceDraft,
} from './s3SavedSources';

/** How often a running import is observed. */
export const IMPORT_POLL_MS = 1500;

const UNAVAILABLE = 'S3 is unavailable in this build of Pumas.';

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** The reason a saved-source reply carries, or null when it succeeded. */
function refusal(outcome: S3SourcesOutcome): string | null {
  if (outcome.status === 'rejected') return outcome.error.message;
  if (outcome.status === 'unavailable') return UNAVAILABLE;
  return null;
}

interface SourceFormProps {
  initial: SourceDraft;
  editing: boolean;
  hadSecret: boolean;
  keychain: S3KeychainStatus | null;
  busy: boolean;
  onSubmit: (draft: SourceDraft, secret: SecretDraft) => Promise<void>;
  onCancel: () => void;
}

function SourceForm({ initial, editing, hadSecret, keychain, busy, onSubmit, onCancel }: SourceFormProps) {
  const [draft, setDraft] = useState<SourceDraft>(initial);
  const [secret, setSecret] = useState<SecretDraft>(EMPTY_SECRET);
  const update = (patch: Partial<SourceDraft>) => setDraft((current) => ({ ...current, ...patch }));
  const updateSecret = (patch: Partial<SecretDraft>) => setSecret((current) => ({ ...current, ...patch }));

  // Typed keys never outlive the form.
  useEffect(() => () => setSecret(EMPTY_SECRET), []);

  const submit = async (event: SyntheticEvent) => {
    event.preventDefault();
    const typed = secret;
    setSecret(EMPTY_SECRET);
    await onSubmit(draft, typed);
  };

  return (
    <form className="space-y-2" aria-label={editing ? `Edit ${initial.name}` : 'New S3 source'} onSubmit={(event) => void submit(event)}>
      <label className="field">
        <span>Name</span>
        <input className="input" required value={draft.name} onChange={(event) => update({ name: event.target.value })} />
      </label>
      <label className="field">
        <span>S3 URI<small>s3://bucket/prefix</small></span>
        <input className="input mono" required value={draft.uri} onChange={(event) => update({ uri: event.target.value })} />
      </label>
      <label className="field">
        <span>Endpoint<small>Optional; empty for AWS S3</small></span>
        <input className="input mono" value={draft.endpoint} onChange={(event) => update({ endpoint: event.target.value })} />
      </label>
      <label className="field">
        <span>Region<small>Optional</small></span>
        <input className="input mono" value={draft.region} onChange={(event) => update({ region: event.target.value })} />
      </label>
      <label className="field">
        <span>Addressing<small>With a custom endpoint</small></span>
        <select
          className="input"
          value={draft.addressing}
          onChange={(event) => update({ addressing: event.target.value as SourceDraft['addressing'] })}
        >
          <option value="">Not set</option>
          <option value="path">Path style</option>
          <option value="virtual_hosted">Virtual-hosted style</option>
        </select>
      </label>
      <label className="field">
        <span>Allow loopback HTTP<small>Only for a local test store</small></span>
        <input
          type="checkbox"
          checked={draft.allowLoopbackHttp}
          onChange={(event) => update({ allowLoopbackHttp: event.target.checked })}
        />
      </label>
      <label className="field">
        <span>Credentials</span>
        <select
          className="input"
          value={draft.mode}
          onChange={(event) => {
            setSecret(EMPTY_SECRET);
            update({ mode: event.target.value as SourceDraft['mode'] });
          }}
        >
          <option value="anonymous">Anonymous (public bucket)</option>
          <option value="default_chain">AWS credential chain</option>
          <option value="profile">AWS profile</option>
          <option value="keychain">Keys stored in the OS keychain</option>
        </select>
      </label>
      {draft.mode === 'profile' && (
        <label className="field">
          <span>Profile name</span>
          <input className="input" required value={draft.profile} onChange={(event) => update({ profile: event.target.value })} />
        </label>
      )}
      {draft.mode === 'keychain' && (
        <>
          {keychain?.status === 'unavailable' && (
            <p className="message warn" role="note">
              No keychain is available here ({keychain.reason}), so keys cannot be saved. Anonymous, credential-chain
              and profile sources still work.
            </p>
          )}
          {editing && (
            <p className="note">
              {hadSecret ? 'Keys are stored in the keychain.' : 'No keys are stored.'} Leave the key fields empty to keep
              what is stored.
            </p>
          )}
          <label className="field">
            <span>Access key ID</span>
            <input
              className="input mono"
              type="password"
              autoComplete="off"
              required={!editing}
              value={secret.accessKeyId}
              onChange={(event) => updateSecret({ accessKeyId: event.target.value })}
            />
          </label>
          <label className="field">
            <span>Secret access key</span>
            <input
              className="input mono"
              type="password"
              autoComplete="off"
              required={!editing}
              value={secret.secretAccessKey}
              onChange={(event) => updateSecret({ secretAccessKey: event.target.value })}
            />
          </label>
          <label className="field">
            <span>Session token<small>Optional</small></span>
            <input
              className="input mono"
              type="password"
              autoComplete="off"
              value={secret.sessionToken}
              onChange={(event) => updateSecret({ sessionToken: event.target.value })}
            />
          </label>
        </>
      )}
      <div className="flex gap-2">
        <button type="submit" className="btn primary" disabled={busy}>
          {editing ? 'Save source' : 'Add source'}
        </button>
        <button type="button" className="btn quiet" disabled={busy} onClick={onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}

interface ImportFormProps {
  source: S3SavedSource;
  busy: boolean;
  onSubmit: (draft: ImportDraft) => Promise<void>;
  onCancel: () => void;
}

function ImportForm({ source, busy, onSubmit, onCancel }: ImportFormProps) {
  const [draft, setDraft] = useState<ImportDraft>(EMPTY_IMPORT);
  const update = (patch: Partial<ImportDraft>) => setDraft((current) => ({ ...current, ...patch }));
  return (
    <form
      className="space-y-2"
      aria-label={`Import from ${source.name}`}
      onSubmit={(event) => {
        event.preventDefault();
        void onSubmit(draft);
      }}
    >
      <label className="field">
        <span>Family<small>The publisher or family the model is filed under</small></span>
        <input className="input" required value={draft.family} onChange={(event) => update({ family: event.target.value })} />
      </label>
      <label className="field">
        <span>Official name</span>
        <input className="input" required value={draft.officialName} onChange={(event) => update({ officialName: event.target.value })} />
      </label>
      <label className="field">
        <span>Primary file<small>Optional; a path within the prefix</small></span>
        <input className="input mono" value={draft.primary} onChange={(event) => update({ primary: event.target.value })} />
      </label>
      <label className="field">
        <span>Model type hint<small>Optional, such as embedding</small></span>
        <input className="input mono" value={draft.modelType} onChange={(event) => update({ modelType: event.target.value })} />
      </label>
      <label className="field">
        <span>Task hint<small>Optional Hugging Face pipeline_tag, such as feature-extraction</small></span>
        <input className="input mono" value={draft.pipelineTag} onChange={(event) => update({ pipelineTag: event.target.value })} />
      </label>
      <p className="note">
        Hints are used only where the files do not say. A task the package&apos;s own model card declares wins, and the
        record keeps what you asked for.
      </p>
      <div className="flex gap-2">
        <button type="submit" className="btn primary" disabled={busy}>
          Start import
        </button>
        <button type="button" className="btn quiet" disabled={busy} onClick={onCancel}>
          Close
        </button>
      </div>
    </form>
  );
}

interface ImportRun {
  sourceId: string;
  operationId: string;
  outcome: S3ImportOutcome | null;
  error: string | null;
}

/** An import that has not reached an answer yet: starting, or running. */
function importActive(run: ImportRun | null): boolean {
  if (!run) return false;
  if (run.outcome === null) return run.error === null;
  return run.outcome.status === 'running';
}

function ImportStatus({ run, onCancel }: { run: ImportRun; onCancel: () => void }) {
  // A failed observation of a running import is shown with its progress and
  // Cancel; observing continues.
  if (run.error && run.outcome?.status !== 'running') {
    return (
      <p role="alert" className="message error">
        {run.error}
      </p>
    );
  }
  const outcome = run.outcome;
  if (!outcome) {
    return (
      <p role="status" className="note flex items-center gap-2">
        <Loader2 className="i sm animate-spin" aria-hidden="true" /> Starting the import…
      </p>
    );
  }
  switch (outcome.status) {
    case 'unavailable':
      return <p role="alert" className="message error">{UNAVAILABLE}</p>;
    case 'rejected':
      return <p role="alert" className="message error">{outcome.error.message}</p>;
    case 'idle':
    case 'not_found':
      return <p role="status" className="note">The import is no longer observed. Check the library for its model.</p>;
    case 'running':
      return (
        <div role="status" className="note flex items-center gap-2">
          <Loader2 className="i sm animate-spin" aria-hidden="true" />
          <span>
            {outcome.progress.phase.replace(/_/g, ' ')}: {formatBytes(displayBytes(outcome.progress.downloaded_for_current_file))} of
            the current file
          </span>
          <button type="button" className="btn quiet" onClick={onCancel}>
            Cancel import
          </button>
          {run.error && (
            <span role="alert" className="message error">
              Progress could not be read: {run.error}. Retrying.
            </span>
          )}
        </div>
      );
    case 'finished':
      if (outcome.result.status === 'completed') {
        return (
          <p role="status" className="note">
            Imported as <span className="mono">{outcome.result.model_id}</span>.
          </p>
        );
      }
      if (outcome.result.status === 'cancelled') {
        return <p role="status" className="note">The import was cancelled.</p>;
      }
      return <p role="alert" className="message error">{outcome.result.error.message}</p>;
  }
}

type Editor = { kind: 'create' } | { kind: 'edit'; source: S3SavedSource } | null;

interface S3SavedSourcesPanelProps {
  onImported?: () => Promise<void> | void;
  /** The page is on screen; leftover files are listed again each time it is opened. */
  isShown?: boolean;
}

export function S3SavedSourcesPanel({ onImported, isShown = true }: S3SavedSourcesPanelProps) {
  const [expanded, setExpanded] = useState(false);
  const [loading, setLoading] = useState(false);
  const [sources, setSources] = useState<S3SavedSource[] | null>(null);
  const [keychain, setKeychain] = useState<S3KeychainStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [editor, setEditor] = useState<Editor>(null);
  const [confirmDelete, setConfirmDelete] = useState<string | null>(null);
  const [importFor, setImportFor] = useState<string | null>(null);
  const [run, setRun] = useState<ImportRun | null>(null);
  // Results of an earlier import, or of any request after unmount, are ignored.
  const generation = useRef(0);
  const onImportedRef = useRef(onImported);
  onImportedRef.current = onImported;

  useEffect(() => {
    const current = generation;
    return () => {
      current.current += 1;
    };
  }, []);

  const load = useCallback(async () => {
    const ticket = generation.current;
    setLoading(true);
    try {
      const outcome = await api.list_s3_sources();
      if (ticket !== generation.current) return;
      if (outcome.status === 'listed') {
        setSources(outcome.sources);
        setKeychain(outcome.keychain);
        setError(null);
      } else {
        setError(refusal(outcome) ?? 'Saved sources could not be listed.');
      }
    } catch (cause) {
      if (ticket === generation.current) setError(errorText(cause));
    } finally {
      if (ticket === generation.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (expanded && sources === null) void load();
  }, [expanded, load, sources]);

  // Observe a running import until it finishes; the timer is owned here.
  const runningId = run?.outcome?.status === 'running' ? run.operationId : null;
  // Each observation, successful or failed, schedules the next one.
  const [observation, setObservation] = useState(0);
  useEffect(() => {
    if (!runningId) return undefined;
    const ticket = generation.current;
    const timer = setTimeout(() => {
      void api
        .get_s3_model_import(runningId)
        .then((outcome) => {
          if (ticket !== generation.current) return;
          setRun((current) => (current?.operationId === runningId ? { ...current, outcome, error: null } : current));
          if (outcome.status === 'finished' && outcome.result.status === 'completed') void onImportedRef.current?.();
        })
        .catch((cause: unknown) => {
          if (ticket !== generation.current) return;
          setRun((current) => (current?.operationId === runningId ? { ...current, error: errorText(cause) } : current));
        })
        .finally(() => {
          if (ticket === generation.current) setObservation((count) => count + 1);
        });
    }, IMPORT_POLL_MS);
    return () => clearTimeout(timer);
  }, [runningId, observation]);
  const importing = importActive(run);

  if (!isAPIAvailable()) return null;

  const save = async (draft: SourceDraft, secret: SecretDraft) => {
    const target = editor;
    if (!target) return;
    const ticket = generation.current;
    setBusy(true);
    setError(null);
    try {
      const config = configFromDraft(draft);
      const credentials = secretFromDraft(draft.mode, secret);
      const outcome =
        target.kind === 'edit'
          ? await api.update_s3_source(target.source.id, config, credentials)
          : await api.create_s3_source(config, credentials);
      if (ticket !== generation.current) return;
      const reason = refusal(outcome);
      if (reason) {
        setError(reason);
      } else {
        setEditor(null);
        await load();
      }
    } catch (cause) {
      if (ticket === generation.current) setError(errorText(cause));
    } finally {
      if (ticket === generation.current) setBusy(false);
    }
  };

  const remove = async (source: S3SavedSource) => {
    const ticket = generation.current;
    setBusy(true);
    setError(null);
    try {
      const outcome = await api.delete_s3_source(source.id);
      if (ticket !== generation.current) return;
      const reason = refusal(outcome);
      if (reason) setError(reason);
      else if (outcome.status === 'deleted' && !outcome.deleted) setError(`${source.name} was already removed.`);
      setConfirmDelete(null);
      await load();
    } catch (cause) {
      if (ticket === generation.current) setError(errorText(cause));
    } finally {
      if (ticket === generation.current) setBusy(false);
    }
  };

  const startImport = async (source: S3SavedSource, draft: ImportDraft) => {
    // One import at a time: the backend refuses a second, and the first
    // must stay observed until it finishes.
    if (importActive(run)) return;
    generation.current += 1;
    const ticket = generation.current;
    const operationId = crypto.randomUUID();
    setRun({ sourceId: source.id, operationId, outcome: null, error: null });
    try {
      const outcome = await api.start_s3_source_import(importRequest(operationId, source.id, draft));
      if (ticket !== generation.current) return;
      setRun({ sourceId: source.id, operationId, outcome, error: null });
      if (outcome.status === 'running' || outcome.status === 'rejected' || outcome.status === 'unavailable') {
        if (outcome.status === 'running') setImportFor(null);
      }
      if (outcome.status === 'finished' && outcome.result.status === 'completed') void onImportedRef.current?.();
    } catch (cause) {
      if (ticket === generation.current) setRun({ sourceId: source.id, operationId, outcome: null, error: errorText(cause) });
    }
  };

  const cancelImport = async () => {
    const current = run;
    if (!current) return;
    try {
      const cancelled = await api.cancel_s3_model_import(current.operationId);
      setRun((latest) =>
        latest?.operationId === current.operationId ? { ...latest, outcome: cancelled.outcome } : latest
      );
    } catch (cause) {
      setRun((latest) => (latest?.operationId === current.operationId ? { ...latest, error: errorText(cause) } : latest));
    }
  };

  const count = sources?.length ?? 0;

  return (
    <div className="bg-[hsl(var(--launcher-bg-tertiary)/0.3)] rounded-lg border border-[hsl(var(--launcher-border)/0.5)]">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => setExpanded((previous) => !previous)}
        className="w-full px-4 py-3 flex items-center justify-between hover:bg-[hsl(var(--launcher-bg-tertiary)/0.5)] transition-colors rounded-lg"
      >
        <div className="flex items-center gap-3">
          <Database className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" aria-hidden="true" />
          <span className="text-sm font-medium text-[hsl(var(--launcher-text-primary))]">Saved S3 sources</span>
          {loading && <Loader2 className="w-4 h-4 animate-spin text-[hsl(var(--launcher-text-secondary))]" aria-hidden="true" />}
        </div>
        <div className="flex items-center gap-2">
          {sources !== null && (
            <span className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
              {count} {count === 1 ? 'source' : 'sources'}
            </span>
          )}
          {expanded ? (
            <ChevronUp className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" aria-hidden="true" />
          ) : (
            <ChevronDown className="w-4 h-4 text-[hsl(var(--launcher-text-secondary))]" aria-hidden="true" />
          )}
        </div>
      </button>
      {expanded && (
        <div className="px-4 pb-4 space-y-3 text-sm">
          <p className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
            Buckets you import from again. Keys are kept only in the OS keychain; Pumas never shows them and stores the
            rest of each source as ordinary configuration.
          </p>
          {keychain && (
            <p className="text-xs text-[hsl(var(--launcher-text-secondary))] flex items-center gap-2">
              <KeyRound className="w-3.5 h-3.5" aria-hidden="true" />
              {keychain.status === 'available' ? (
                'The OS keychain is available for source keys.'
              ) : (
                <span>
                  No OS keychain: {keychain.reason}. Sources with keychain keys cannot be saved here; anonymous,
                  credential-chain and profile sources still work.
                </span>
              )}
            </p>
          )}
          {error && (
            <p role="alert" className="message error">
              {error}
            </p>
          )}
          {sources && sources.length === 0 && !editor && <p className="note">No saved sources yet.</p>}
          {sources && sources.length > 0 && (
            <ul className="space-y-2" aria-label="Saved S3 sources">
              {sources.map((source) => (
                <li key={source.id} className="rounded border border-[hsl(var(--launcher-border)/0.5)] p-3 space-y-2">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="space-y-0.5">
                      <div className="font-medium">{source.name}</div>
                      <div className="mono text-xs">{source.uri}</div>
                      {(source.endpoint || source.region) && (
                        <div className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
                          {[source.endpoint, source.region].filter(Boolean).join(' · ')}
                        </div>
                      )}
                      <div className="text-xs text-[hsl(var(--launcher-text-secondary))]">
                        {credentialModeLabel(source.credentials)}
                        {source.credentials.mode === 'keychain' &&
                          ` · ${source.has_stored_secret ? 'Keys stored in the keychain' : 'No keys stored'}`}
                      </div>
                    </div>
                    <div className="flex flex-wrap gap-2">
                      <button
                        type="button"
                        className="btn"
                        disabled={busy || importing}
                        title={importing ? 'Another import is running' : undefined}
                        onClick={() => {
                          setImportFor(source.id);
                          setEditor(null);
                        }}
                        aria-label={`Import from ${source.name}`}
                      >
                        Import
                      </button>
                      <button
                        type="button"
                        className="btn quiet"
                        disabled={busy}
                        onClick={() => {
                          setEditor({ kind: 'edit', source });
                          setImportFor(null);
                        }}
                        aria-label={`Edit ${source.name}`}
                      >
                        Edit
                      </button>
                      {confirmDelete === source.id ? (
                        <>
                          <button
                            type="button"
                            className="btn"
                            disabled={busy}
                            onClick={() => void remove(source)}
                            aria-label={`Confirm removing ${source.name}`}
                          >
                            Remove
                          </button>
                          <button type="button" className="btn quiet" onClick={() => setConfirmDelete(null)}>
                            Keep
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className="btn quiet"
                          disabled={busy}
                          onClick={() => setConfirmDelete(source.id)}
                          aria-label={`Remove ${source.name}`}
                        >
                          Remove…
                        </button>
                      )}
                    </div>
                  </div>
                  {editor?.kind === 'edit' && editor.source.id === source.id && (
                    <SourceForm
                      initial={draftFromSource(source)}
                      editing
                      hadSecret={source.has_stored_secret}
                      keychain={keychain}
                      busy={busy}
                      onSubmit={save}
                      onCancel={() => setEditor(null)}
                    />
                  )}
                  {importFor === source.id && (
                    <ImportForm
                      source={source}
                      busy={importing}
                      onSubmit={(draft) => startImport(source, draft)}
                      onCancel={() => setImportFor(null)}
                    />
                  )}
                  {run?.sourceId === source.id && <ImportStatus run={run} onCancel={() => void cancelImport()} />}
                </li>
              ))}
            </ul>
          )}
          {editor?.kind === 'create' ? (
            <SourceForm
              initial={emptyDraft()}
              editing={false}
              hadSecret={false}
              keychain={keychain}
              busy={busy}
              onSubmit={save}
              onCancel={() => setEditor(null)}
            />
          ) : (
            sources !== null && (
              <button
                type="button"
                className="btn"
                disabled={busy}
                onClick={() => {
                  setEditor({ kind: 'create' });
                  setImportFor(null);
                }}
              >
                Add a source
              </button>
            )
          )}
        </div>
      )}
      {/* Outside the collapsible part: these files take up space whether or not a source is looked at. */}
      <div className="px-4">
        <S3LeftoverFilesPanel refreshKey={`${String(isShown)} ${run?.operationId ?? ''} ${run?.outcome?.status ?? ''}`} />
      </div>
    </div>
  );
}
