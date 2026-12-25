import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { AccessPolicyResponse } from '../types/api-access';
import { getLogger } from '../utils/logger';

const logger = getLogger('useAccessPolicy');
const NO_BACKEND = 'Access needs the desktop app’s backend.';

type Api = NonNullable<ReturnType<typeof getElectronAPI>>;

interface AccessPolicyState {
  /** `null` until the first answer. */
  policy: AccessPolicyResponse | null;
  loadError: string | null;
  /** The backend's reason for the last refused change, or what one that was made left undone. */
  refusal: string | null;
  busy: boolean;
  /** Makes one change, then reads the policy again. `null` when it was refused. */
  change: <Answer extends { success: boolean; reason?: string | null }>(
    command: (api: Api) => Promise<Answer>,
  ) => Promise<Answer | null>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/** Who may use which model (ADR 0018 section 6). Holds the backend's answers; it decides nothing. */
export function useAccessPolicy(): AccessPolicyState {
  const [policy, setPolicy] = useState<AccessPolicyResponse | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The newest read: an older one that answers late is dropped.
  const latest = useRef(0);

  const refresh = useCallback(async () => {
    const read = ++latest.current;
    const api = getElectronAPI();
    if (!api?.get_access_policy) {
      setLoadError(NO_BACKEND);
      return;
    }
    try {
      const answer = await api.get_access_policy();
      if (read !== latest.current) return;
      setPolicy(answer);
      setLoadError(null);
    } catch (error) {
      if (read !== latest.current) return;
      logger.warn('get_access_policy failed', { error });
      setLoadError(message(error, 'The access settings could not be loaded.'));
    }
  }, []);

  useEffect(() => {
    void refresh();
    return () => {
      latest.current = Number.POSITIVE_INFINITY;
    };
  }, [refresh]);

  const change = useCallback<AccessPolicyState['change']>(async (command) => {
    const api = getElectronAPI();
    if (!api) {
      setRefusal(NO_BACKEND);
      return null;
    }
    setBusy(true);
    try {
      const answer = await command(api);
      setRefusal(answer.reason ?? (answer.success ? null : 'The backend refused without giving a reason.'));
      return answer.success ? answer : null;
    } catch (error) {
      setRefusal(message(error, 'The request did not reach the backend.'));
      return null;
    } finally {
      await refresh();
      setBusy(false);
    }
  }, [refresh]);

  return { policy, loadError, refusal, busy, change };
}
