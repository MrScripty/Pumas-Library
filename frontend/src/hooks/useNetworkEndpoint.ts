import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { NetworkEndpointResponse, NetworkEndpointStatus } from '../types/api-access';
import { getLogger } from '../utils/logger';

const logger = getLogger('useNetworkEndpoint');
const NO_ANSWER = 'The request did not reach the backend.';

type Api = NonNullable<ReturnType<typeof getElectronAPI>>;

interface NetworkEndpointState {
  /** `null` until the first answer. */
  status: NetworkEndpointStatus | null;
  /** The backend's reason for the last refused change, or why there is no answer. */
  refusal: string | null;
  busy: boolean;
  /** Makes one change; whether it was made. Its answer is the new state. */
  change: (command: (api: Api) => Promise<NetworkEndpointResponse>) => Promise<boolean>;
}

/** Network access to the models (ADR 0020). Holds the backend's answers; it decides nothing. */
export function useNetworkEndpoint(): NetworkEndpointState {
  const [status, setStatus] = useState<NetworkEndpointStatus | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const shown = useRef(true);

  const change = useCallback<NetworkEndpointState['change']>(async (command) => {
    const api = getElectronAPI();
    if (!api?.get_network_endpoint) return false;
    setBusy(true);
    try {
      const answer = await command(api);
      if (!shown.current) return answer.success;
      setStatus(answer.status);
      setRefusal(answer.success ? null : (answer.reason ?? 'The backend refused without giving a reason.'));
      return answer.success;
    } catch (error) {
      logger.warn('a network access request failed', { error });
      if (shown.current) setRefusal(error instanceof Error && error.message ? error.message : NO_ANSWER);
      return false;
    } finally {
      if (shown.current) setBusy(false);
    }
  }, []);

  useEffect(() => {
    shown.current = true;
    void change((api) => api.get_network_endpoint());
    return () => {
      shown.current = false;
    };
  }, [change]);

  return { status, refusal, busy, change };
}
