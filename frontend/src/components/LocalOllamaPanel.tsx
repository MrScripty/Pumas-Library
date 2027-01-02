/**
 * What an install that used local Ollama still has after v0.10.0 removed it:
 * the models to move to llama.cpp, the old profiles and the files on disk.
 * The backend decides what is proposed and refuses with its reason; nothing
 * changes until the person asks for it here.
 */

import { useCallback, useEffect, useState } from 'react';
import type { LocalOllamaRemoval } from '@pumas/desktop-contract';
import { api, isAPIAvailable } from '../api/adapter';
import { APIError } from '../errors';
import { findRuntimeProvider, useRuntimeProviders } from '../hooks/useRuntimeProviders';
import type { RuntimeProfileMutationResponse } from '../types/api-runtime-profiles';
import { formatBytes } from '../utils/formatters';
import { ConfirmationDialog } from './ConfirmationDialog';

type Proposal = LocalOllamaRemoval['proposals'][number];
type OldPreset = LocalOllamaRemoval['profiles'][number];

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function requireSaved(reply: RuntimeProfileMutationResponse, method: string): void {
  if (!reply.success) throw new APIError(reply.error ?? 'The change was not saved.', method);
}

/** A backend refusal reads as a clause; here it stands before another sentence. */
function sentence(text: string): string {
  const ended = /[.!?]$/.test(text) ? text : `${text}.`;
  // llama.cpp and other lower-case names keep their spelling.
  return /^[a-z]+ /.test(ended) ? ended.charAt(0).toUpperCase() + ended.slice(1) : ended;
}

function proposalDetail(proposal: Proposal): string {
  const preset = proposal.llama_cpp_profile;
  if (!preset) {
    const others = proposal.runnable_engines;
    const offer = others.length > 0 ? ` Engines that can run it: ${others.join(', ')}.` : '';
    return `${sentence(proposal.reason ?? 'llama.cpp cannot run this model.')}${offer}`;
  }
  const target = proposal.creates_profile ? `a new preset, ${preset.name}` : `the preset ${preset.name}`;
  const needs = proposal.reason ? ` ${proposal.reason}` : '';
  return `llama.cpp with ${target}. Clients call it ${proposal.model_alias}.${needs}`;
}

interface LocalOllamaPanelProps {
  /** The page around the panel is showing; it reads afresh each time. */
  isShown: boolean;
  /** Opens an engine's page at its versions. */
  onOpenRuntimeInstall?: (appId: string) => void;
}

/** What an action did, and whether llama.cpp must be installed for it. */
interface Outcome {
  text: string;
  needsInstall?: boolean;
}

export function LocalOllamaPanel({ isShown, onOpenRuntimeInstall }: LocalOllamaPanelProps) {
  const [removal, setRemoval] = useState<LocalOllamaRemoval | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const { providers } = useRuntimeProviders();
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState<'versions' | OldPreset | null>(null);

  const load = useCallback(async () => {
    try {
      setRemoval((await api.get_local_ollama_removal()).removal);
      setLoadError(null);
    } catch (cause) {
      setLoadError(errorText(cause));
    }
  }, []);

  useEffect(() => {
    if (isShown && isAPIAvailable()) void load();
  }, [isShown, load]);

  const run = async (action: () => Promise<Outcome>) => {
    setBusy(true);
    setError(null);
    setOutcome(null);
    try {
      setOutcome(await action());
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setConfirming(null);
      // A row this action used up must be gone before it can be clicked again.
      await load();
      setBusy(false);
    }
  };

  const move = (proposal: Proposal) =>
    run(async () => {
      requireSaved(await api.accept_local_ollama_proposal(proposal.model_id), 'accept_local_ollama_proposal');
      const done = `${proposal.model_name} is set up for llama.cpp as ${proposal.model_alias}.`;
      return proposal.state === 'needs_llama_cpp'
        ? { text: `${done} ${proposal.reason ?? ''}`.trim(), needsInstall: true }
        : { text: done };
    });

  const deleteProfile = (profile: OldPreset) =>
    run(async () => {
      requireSaved(await api.delete_runtime_profile(profile.profile_id), 'delete_runtime_profile');
      return { text: `Deleted the old preset ${profile.name}.` };
    });

  const removeVersions = () =>
    run(async () => {
      const { freed_bytes } = await api.remove_local_ollama_versions();
      return { text: `Removed the Ollama versions Pumas installed and freed ${formatBytes(freed_bytes)}.` };
    });

  const retry = loadError && (
    <div className="flex items-start justify-between gap-3">
      <p className="message error" role="alert">Could not read what local Ollama left: {loadError}</p>
      <button type="button" className="btn quiet" onClick={() => void load()}>Try again</button>
    </div>
  );
  if (!removal) {
    return retry ? (
      <section aria-label="Local Ollama" className="space-y-3 text-sm">
        <h3 className="text-sm font-medium">Local Ollama</h3>
        {retry}
      </section>
    ) : null;
  }
  // The last clean-up leaves nothing to list; its result still has to be read.
  if (!removal.was_used && !outcome && !error) return null;
  const llamaCpp = findRuntimeProvider(providers, 'llama_cpp');
  const needsInstall =
    outcome?.needsInstall || removal.proposals.some((proposal) => proposal.state === 'needs_llama_cpp');
  const versions = removal.installed_versions;
  const store = removal.model_store;
  const oldPreset = confirming === 'versions' ? null : confirming;
  const modelsOf = (profile: OldPreset) =>
    removal.proposals
      .filter((proposal) => proposal.llama_cpp_profile && proposal.ollama_profile_id === profile.profile_id)
      .map((proposal) => proposal.model_name);

  return (
    <section aria-label="Local Ollama" className="space-y-3 text-sm">
      <h3 className="text-sm font-medium">Local Ollama</h3>
      <p className="note">{removal.reason}</p>
      <p className="note">
        Models with a saved Ollama route are listed here. Run any other model you used on Ollama from the library.
      </p>
      {retry}
      {error && <p className="message error" role="alert">{error}</p>}
      {outcome && <p className="note" role="status">{outcome.text}</p>}
      {needsInstall && llamaCpp && onOpenRuntimeInstall && (
        <button type="button" className="btn" onClick={() => onOpenRuntimeInstall(llamaCpp.app_id)}>
          Install llama.cpp
        </button>
      )}

      {removal.proposals.length > 0 && (
        <ul aria-label="Models that ran on Ollama" className="space-y-2">
          {removal.proposals.map((proposal) => (
            <li key={proposal.model_id} className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <div>{proposal.model_name}</div>
                <div className="note">{proposalDetail(proposal)}</div>
              </div>
              {proposal.llama_cpp_profile && (
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  aria-label={`Use llama.cpp for ${proposal.model_name}`}
                  onClick={() => void move(proposal)}
                >
                  Use llama.cpp
                </button>
              )}
            </li>
          ))}
        </ul>
      )}

      {removal.profiles.length > 0 && (
        <ul aria-label="Old Ollama presets" className="space-y-2">
          {removal.profiles.map((profile) => (
            <li key={profile.profile_id} className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <div>{profile.name}</div>
                <div className="note">
                  Old Ollama preset{profile.endpoint_url ? ` for ${profile.endpoint_url}` : ''}. It cannot start.
                </div>
              </div>
              <button
                type="button"
                className="btn quiet"
                disabled={busy}
                aria-label={`Delete the old preset ${profile.name}`}
                onClick={() => {
                  // Its models' proposals go with it, so say so first.
                  if (modelsOf(profile).length > 0) setConfirming(profile);
                  else void deleteProfile(profile);
                }}
              >
                Delete
              </button>
            </li>
          ))}
        </ul>
      )}

      {versions && (
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div>Ollama versions Pumas installed: {formatBytes(versions.bytes)}</div>
            <div className="note" style={{ overflowWrap: 'anywhere' }}>
              {versions.versions.join(', ')} in {versions.path}
            </div>
          </div>
          <button type="button" className="btn quiet" disabled={busy} onClick={() => setConfirming('versions')}>
            Remove these versions
          </button>
        </div>
      )}
      {store && (
        <div>
          <div>Ollama&apos;s own models: {formatBytes(store.bytes)}</div>
          <div className="note" style={{ overflowWrap: 'anywhere' }}>
            In {store.path}. They belong to Ollama, so Pumas never changes or removes them.
          </div>
        </div>
      )}
      {removal.processes.map((process) => (
        <p key={process.pid ?? process.reason} className="note">
          {process.stopped
            ? `Pumas stopped the Ollama it had started (process ${process.pid}).`
            : `An Ollama that Pumas had started was left running (process ${process.pid}): ${process.reason}`}
        </p>
      ))}

      <ConfirmationDialog
        isOpen={confirming === 'versions'}
        title="Remove the Ollama versions Pumas installed?"
        message={
          versions
            ? `This deletes ${versions.path} and frees ${formatBytes(versions.bytes)}. Your models and an Ollama you installed yourself stay.`
            : ''
        }
        confirmLabel="Remove"
        isConfirming={busy}
        onCancel={() => setConfirming(null)}
        onConfirm={() => void removeVersions()}
      />
      <ConfirmationDialog
        isOpen={oldPreset !== null}
        title={`Delete the old preset ${oldPreset?.name ?? ''}?`}
        message={
          oldPreset
            ? `These models lose their llama.cpp proposal: ${modelsOf(oldPreset).join(', ')}. Their files stay in the library.`
            : ''
        }
        confirmLabel="Delete"
        isConfirming={busy}
        onCancel={() => setConfirming(null)}
        onConfirm={() => {
          if (oldPreset) void deleteProfile(oldPreset);
        }}
      />
    </section>
  );
}
