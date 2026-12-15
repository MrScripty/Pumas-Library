/**
 * HuggingFace Authentication Dialog
 *
 * Modal dialog for managing HuggingFace authentication tokens.
 * Supports setting, clearing, and validating tokens against the HF API.
 * It projects the backend's auth status: where the token comes from, whether
 * the OS keychain can hold one, and any plain-text token file of an earlier
 * Pumas that could not be migrated (ADR 0016).
 */

import { useState, useEffect, useCallback, useId, useRef, type KeyboardEvent } from 'react';
import { Key, CheckCircle, XCircle, ExternalLink, Loader2, X, AlertTriangle } from 'lucide-react';
import { api, isAPIAvailable } from '../api/adapter';
import { getLogger } from '../utils/logger';
import { ModalDialog } from './ui';
import { openExternalUrl } from './ui/openExternalUrl';

const logger = getLogger('HuggingFaceAuthDialog');

export interface HuggingFaceAuthDialogProps {
  isOpen: boolean;
  onClose: () => void;
}

interface AuthState {
  authenticated: boolean;
  username?: string;
  tokenSource?: string;
  /** Why no token can be saved on this host, when it cannot. */
  storeUnavailableReason?: string;
  legacyTokenFile?: { path: string; reason: string };
  /** Whether Pumas keeps a token that signing out removes (backend-owned). */
  pumasTokenSaved: boolean;
}

const TOKEN_SOURCE_LABELS: Record<string, string> = {
  pumas_keychain: 'saved in the OS keychain',
  pumas_config: 'a plain-text file from an earlier Pumas',
  env_var: 'the HF_TOKEN environment variable',
  hf_cache: 'the Hugging Face CLI login',
};

export function HuggingFaceAuthDialog({ isOpen, onClose }: HuggingFaceAuthDialogProps) {
  const titleId = useId();
  const tokenInputRef = useRef<HTMLInputElement>(null);
  const [authState, setAuthState] = useState<AuthState | null>(null);
  const [tokenInput, setTokenInput] = useState('');
  const [isLoading, setIsLoading] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const fetchAuthStatus = useCallback(async (): Promise<void> => {
    if (!isAPIAvailable()) return;

    setIsLoading(true);
    setError(null);
    try {
      const result = await api.get_hf_auth_status();
      setAuthState({
        authenticated: result.authenticated,
        username: result.username ?? undefined,
        tokenSource: result.token_source ?? undefined,
        storeUnavailableReason: result.token_store?.status === 'unavailable'
          ? result.token_store.reason
          : undefined,
        legacyTokenFile: result.legacy_token_file ?? undefined,
        pumasTokenSaved: result.pumas_token_saved,
      });
    } catch (err) {
      logger.error('Failed to fetch HF auth status', { error: err });
      // Keep a change's refusal; otherwise show the backend's reason.
      const message = err instanceof Error && err.message ? err.message : 'Failed to check authentication status.';
      setError((previous) => previous ?? message);
    } finally {
      setIsLoading(false);
    }
  }, []);

  useEffect(() => {
    if (isOpen) {
      void fetchAuthStatus();
      setTokenInput('');
      setError(null);
    }
  }, [isOpen, fetchAuthStatus]);

  const handleSaveToken = async (): Promise<void> => {
    if (!isAPIAvailable() || !tokenInput.trim()) return;

    setIsSaving(true);
    setError(null);
    try {
      const result = await api.set_hf_token(tokenInput.trim());
      // Clear token from React state immediately (security)
      setTokenInput('');
      if (result.success) {
        // Re-fetch status from backend (no optimistic updates)
        await fetchAuthStatus();
      } else {
        setError(result.error || 'Failed to save token.');
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to save token.';
      setError(message);
    } finally {
      setIsSaving(false);
    }
  };

  const handleClearToken = async (): Promise<void> => {
    if (!isAPIAvailable()) return;

    setIsSaving(true);
    setError(null);
    try {
      const result = await api.clear_hf_token();
      // Re-fetch either way: a sign-out that failed part way can still have
      // changed the token in use. The error is shown after the refresh.
      await fetchAuthStatus();
      if (!result.success) {
        setError(result.error || 'Failed to clear token.');
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to clear token.';
      await fetchAuthStatus();
      setError(message);
    } finally {
      setIsSaving(false);
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLInputElement>): void => {
    if (e.key === 'Enter' && tokenInput.trim() && !isSaving && !authState?.storeUnavailableReason) {
      void handleSaveToken();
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
            {/* Header */}
            <div className="flex items-center justify-between px-5 py-4 border-b border-[hsl(var(--launcher-border)/0.3)]">
              <div className="flex items-center gap-2.5">
                <Key className="w-4.5 h-4.5 text-[hsl(var(--accent-primary))]" />
                <h2 id={titleId} className="text-sm font-semibold text-[hsl(var(--launcher-text-primary))]">
                  HuggingFace Authentication
                </h2>
              </div>
              <button
                onClick={onClose}
                className="p-1 rounded-md text-[hsl(var(--launcher-text-muted))] hover:text-[hsl(var(--launcher-text-primary))] hover:bg-[hsl(var(--launcher-bg-secondary))] transition-colors"
                aria-label="Close HuggingFace authentication"
              >
                <X className="w-4 h-4" />
              </button>
            </div>

            {/* Body */}
            <div className="px-5 py-4 space-y-4">
              {isLoading ? (
                <div className="flex items-center justify-center py-6">
                  <Loader2 className="w-5 h-5 animate-spin text-[hsl(var(--launcher-text-muted))]" />
                </div>
              ) : authState?.authenticated ? (
                /* Authenticated state */
                <div className="space-y-4">
                  <div className="flex items-center gap-3 px-3 py-3 rounded-lg bg-[hsl(var(--accent-success)/0.1)] border border-[hsl(var(--accent-success)/0.2)]">
                    <CheckCircle className="w-5 h-5 text-[hsl(var(--accent-success))] shrink-0" />
                    <div>
                      <p className="text-sm font-medium text-[hsl(var(--launcher-text-primary))]">
                        Authenticated{authState.username ? ` as ${authState.username}` : ''}
                      </p>
                      {authState.tokenSource && (
                        <p className="text-xs text-[hsl(var(--launcher-text-muted))] mt-0.5">
                          Token from {TOKEN_SOURCE_LABELS[authState.tokenSource] ?? authState.tokenSource}
                        </p>
                      )}
                    </div>
                  </div>

                  <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
                    You can access gated models that you have been granted access to on HuggingFace.
                  </p>

                  {authState.pumasTokenSaved ? (
                    <button
                      onClick={() => void handleClearToken()}
                      disabled={isSaving}
                      className="w-full px-3 py-2 text-xs font-medium rounded-lg transition-colors bg-[hsl(var(--launcher-bg-secondary))] text-[hsl(var(--launcher-text-primary))] hover:bg-[hsl(var(--launcher-bg-secondary)/0.8)] border border-[hsl(var(--launcher-border)/0.3)] disabled:opacity-50"
                    >
                      {isSaving ? (
                        <Loader2 className="w-3.5 h-3.5 animate-spin mx-auto" />
                      ) : (
                        'Sign Out'
                      )}
                    </button>
                  ) : authState.storeUnavailableReason ? (
                    <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
                      This token is not one Pumas keeps. Pumas could not check the OS keychain for a
                      saved token: {authState.storeUnavailableReason}.
                    </p>
                  ) : (
                    <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
                      Pumas does not keep this token. Change it where it is set.
                    </p>
                  )}
                </div>
              ) : (
                /* Unauthenticated state */
                <div className="space-y-4">
                  <div className="flex items-center gap-3 px-3 py-3 rounded-lg bg-[hsl(var(--launcher-bg-secondary)/0.5)] border border-[hsl(var(--launcher-border)/0.3)]">
                    <XCircle className="w-5 h-5 text-[hsl(var(--launcher-text-muted))] shrink-0" />
                    <p className="text-sm text-[hsl(var(--launcher-text-muted))]">
                      Not authenticated. Some gated models require a HuggingFace token.
                    </p>
                  </div>

                  {authState?.pumasTokenSaved && (
                    <div className="flex items-center justify-between gap-3">
                      <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
                        Pumas keeps a saved token that is not in use or was not accepted. Remove it to sign out.
                      </p>
                      <button
                        onClick={() => void handleClearToken()}
                        disabled={isSaving}
                        className="shrink-0 px-3 py-1.5 text-xs font-medium rounded-lg transition-colors bg-[hsl(var(--launcher-bg-secondary))] text-[hsl(var(--launcher-text-primary))] hover:bg-[hsl(var(--launcher-bg-secondary)/0.8)] border border-[hsl(var(--launcher-border)/0.3)] disabled:opacity-50"
                      >
                        Remove saved token
                      </button>
                    </div>
                  )}

                  <div className="space-y-2">
                    <label htmlFor="hf-token" className="text-xs font-medium text-[hsl(var(--launcher-text-muted))]">
                      Access Token
                    </label>
                    <input
                      ref={tokenInputRef}
                      id="hf-token"
                      type="password"
                      value={tokenInput}
                      onChange={(e) => setTokenInput(e.target.value)}
                      onKeyDown={handleKeyDown}
                      placeholder="hf_..."
                      className="w-full text-sm px-3 py-2 rounded-lg bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))] placeholder:text-[hsl(var(--launcher-text-muted)/0.5)] focus:outline-none focus:border-[hsl(var(--accent-primary)/0.5)]"
                    />
                  </div>

                  <button
                    type="button"
                    onClick={() => {
                      void openExternalUrl('https://huggingface.co/settings/tokens');
                    }}
                    className="inline-flex items-center gap-1.5 text-xs text-[hsl(var(--accent-primary))] hover:underline"
                  >
                    <ExternalLink className="w-3 h-3" />
                    Get a token from HuggingFace
                  </button>

                  {authState?.storeUnavailableReason && (
                    <p className="text-xs text-[hsl(var(--launcher-text-muted))]">
                      A token cannot be saved: {authState.storeUnavailableReason}.
                    </p>
                  )}

                  <button
                    onClick={() => void handleSaveToken()}
                    disabled={isSaving || !tokenInput.trim() || Boolean(authState?.storeUnavailableReason)}
                    className="w-full px-3 py-2 text-xs font-medium rounded-lg transition-colors bg-[hsl(var(--accent-primary))] text-white hover:bg-[hsl(var(--accent-primary)/0.8)] disabled:opacity-50 disabled:cursor-not-allowed"
                  >
                    {isSaving ? (
                      <Loader2 className="w-3.5 h-3.5 animate-spin mx-auto" />
                    ) : (
                      'Save Token'
                    )}
                  </button>
                </div>
              )}

              {authState?.legacyTokenFile && (
                <div
                  role="status"
                  className="flex gap-2.5 px-3 py-2.5 rounded-lg bg-[hsl(var(--accent-warning)/0.1)] border border-[hsl(var(--accent-warning)/0.25)]"
                >
                  <AlertTriangle className="w-4 h-4 mt-0.5 shrink-0 text-[hsl(var(--accent-warning))]" />
                  <p className="text-xs text-[hsl(var(--launcher-text-primary))]">
                    A plain-text token from an earlier Pumas is still at{' '}
                    <code className="break-all">{authState.legacyTokenFile.path}</code>:{' '}
                    {authState.legacyTokenFile.reason}.
                  </p>
                </div>
              )}

              {/* Error */}
              {error && (
                <p className="text-xs text-[hsl(var(--accent-error))]">{error}</p>
              )}
            </div>
    </ModalDialog>
  );
}
