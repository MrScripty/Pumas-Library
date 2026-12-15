/**
 * GitHub API token dialog
 *
 * A GitHub token raises GitHub's anonymous rate limit for release listings.
 * The backend keeps a saved token in the OS keychain only (ADR 0016) and
 * refuses to save one, with the reason, when no keychain is available. This
 * dialog projects that status; `PUMAS_GITHUB_TOKEN`, when set, wins.
 */

import { useCallback, useEffect, useId, useRef, useState, type KeyboardEvent } from 'react';
import { ExternalLink, KeyRound, Loader2, X } from 'lucide-react';
import { api, isAPIAvailable } from '../api/adapter';
import type { GitHubTokenStatusResponse } from '../types/api';
import { getLogger } from '../utils/logger';
import { ModalDialog } from './ui';
import { openExternalUrl } from './ui/openExternalUrl';

const logger = getLogger('GitHubTokenDialog');

export interface GitHubTokenDialogProps {
  isOpen: boolean;
  onClose: () => void;
}

function sourceSummary(status: GitHubTokenStatusResponse): string {
  if (status.token_source === 'env_var') {
    return status.saved_token
      ? 'Using PUMAS_GITHUB_TOKEN. The saved token is kept but not used while it is set.'
      : 'Using PUMAS_GITHUB_TOKEN.';
  }
  if (status.token_source === 'env_var_unusable') {
    return 'PUMAS_GITHUB_TOKEN is set but is not a single word, so requests are anonymous. Fix or unset it to use a token.';
  }
  if (status.token_source === 'pumas_keychain') return 'Using the token saved in the OS keychain.';
  if (status.saved_token) {
    return 'A token may be saved in the OS keychain but could not be read, so requests are anonymous for now.';
  }
  return 'No token. GitHub release listings use the anonymous rate limit.';
}

export function GitHubTokenDialog({ isOpen, onClose }: GitHubTokenDialogProps) {
  const titleId = useId();
  const tokenInputRef = useRef<HTMLInputElement>(null);
  const [status, setStatus] = useState<GitHubTokenStatusResponse | null>(null);
  const [tokenInput, setTokenInput] = useState('');
  const [isBusy, setIsBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const fetchStatus = useCallback(async (): Promise<void> => {
    if (!isAPIAvailable()) return;
    try {
      setStatus(await api.get_github_token_status());
    } catch (err) {
      logger.error('Failed to fetch GitHub token status', { error: err });
      // Keep a change's refusal; otherwise show the backend's reason.
      const message = err instanceof Error && err.message ? err.message : 'Failed to check the GitHub token.';
      setError((previous) => previous ?? message);
    }
  }, []);

  useEffect(() => {
    if (isOpen) {
      setTokenInput('');
      setError(null);
      void fetchStatus();
    }
  }, [isOpen, fetchStatus]);

  const run = async (change: () => Promise<{ success: boolean; error?: string | null }>): Promise<void> => {
    setIsBusy(true);
    setError(null);
    try {
      const result = await change();
      if (!result.success) setError(result.error || 'The GitHub token could not be changed.');
      await fetchStatus();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'The GitHub token could not be changed.');
    } finally {
      setIsBusy(false);
    }
  };

  const saveToken = async (): Promise<void> => {
    const token = tokenInput.trim();
    if (!isAPIAvailable() || !token) return;
    // Never keep the token in React state longer than the request.
    setTokenInput('');
    await run(() => api.set_github_token(token));
  };

  const storeUnavailableReason = status?.token_store.status === 'unavailable'
    ? status.token_store.reason
    : null;

  const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>): void => {
    if (e.key === 'Enter' && tokenInput.trim() && !isBusy && !storeUnavailableReason) {
      void saveToken();
    }
  };

  return (
    <ModalDialog
      ariaLabelledBy={titleId}
      contentClassName="w-full max-w-md mx-4 rounded-xl bg-[hsl(var(--launcher-bg-primary))] border border-[hsl(var(--launcher-border)/0.5)] shadow-2xl overflow-hidden"
      initialFocusRef={tokenInputRef}
      isOpen={isOpen}
      onClose={onClose}
      overlayClassName="fixed inset-0 z-50 flex items-center justify-center"
    >
      <div className="flex items-center justify-between px-5 py-4 border-b border-[hsl(var(--launcher-border)/0.3)]">
        <div className="flex items-center gap-2.5">
          <KeyRound className="w-4.5 h-4.5 text-[hsl(var(--accent-primary))]" />
          <h2 id={titleId} className="text-sm font-semibold text-[hsl(var(--launcher-text-primary))]">
            GitHub API token
          </h2>
        </div>
        <button
          onClick={onClose}
          className="p-1 rounded-md text-[hsl(var(--launcher-text-muted))] hover:text-[hsl(var(--launcher-text-primary))] hover:bg-[hsl(var(--launcher-bg-secondary))] transition-colors"
          aria-label="Close GitHub API token"
        >
          <X className="w-4 h-4" />
        </button>
      </div>

      <div className="px-5 py-4 space-y-4">
        {status === null && !error ? (
          <div className="flex items-center justify-center py-6">
            <Loader2 className="w-5 h-5 animate-spin text-[hsl(var(--launcher-text-muted))]" />
          </div>
        ) : (
          <>
            {status && (
              <p className="text-sm text-[hsl(var(--launcher-text-primary))]">{sourceSummary(status)}</p>
            )}
            <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
              A token raises GitHub&apos;s rate limit for version listings. It is kept in the OS keychain,
              never in a file, and is sent only to the GitHub API.
            </p>

            <div className="space-y-2">
              <label htmlFor="github-token" className="text-xs font-medium text-[hsl(var(--launcher-text-muted))]">
                {status?.saved_token ? 'Replace saved token' : 'Token'}
              </label>
              <input
                ref={tokenInputRef}
                id="github-token"
                type="password"
                autoComplete="off"
                value={tokenInput}
                onChange={(e) => setTokenInput(e.target.value)}
                onKeyDown={handleKeyDown}
                placeholder="github_pat_..."
                className="w-full text-sm px-3 py-2 rounded-lg bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))] placeholder:text-[hsl(var(--launcher-text-muted)/0.5)] focus:outline-none focus:border-[hsl(var(--accent-primary)/0.5)]"
              />
            </div>

            {storeUnavailableReason && (
              <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
                A token cannot be saved: {storeUnavailableReason}.
              </p>
            )}

            <button
              type="button"
              onClick={() => {
                void openExternalUrl('https://github.com/settings/personal-access-tokens');
              }}
              className="inline-flex items-center gap-1.5 text-xs text-[hsl(var(--accent-primary))] hover:underline"
            >
              <ExternalLink className="w-3 h-3" />
              Create a token on GitHub (no permissions needed)
            </button>

            <div className="flex gap-2">
              <button
                onClick={() => void saveToken()}
                disabled={isBusy || !tokenInput.trim() || Boolean(storeUnavailableReason)}
                className="flex-1 px-3 py-2 text-xs font-medium rounded-lg transition-colors bg-[hsl(var(--accent-primary))] text-white hover:bg-[hsl(var(--accent-primary)/0.8)] disabled:opacity-50 disabled:cursor-not-allowed"
              >
                {isBusy ? <Loader2 className="w-3.5 h-3.5 animate-spin mx-auto" /> : 'Save Token'}
              </button>
              {status?.saved_token && (
                <button
                  onClick={() => void run(() => api.clear_github_token())}
                  disabled={isBusy}
                  className="flex-1 px-3 py-2 text-xs font-medium rounded-lg transition-colors bg-[hsl(var(--launcher-bg-secondary))] text-[hsl(var(--launcher-text-primary))] hover:bg-[hsl(var(--launcher-bg-secondary)/0.8)] border border-[hsl(var(--launcher-border)/0.3)] disabled:opacity-50"
                >
                  Remove saved token
                </button>
              )}
            </div>
          </>
        )}

        {error && <p className="text-xs text-[hsl(var(--accent-error))]">{error}</p>}
      </div>
    </ModalDialog>
  );
}
