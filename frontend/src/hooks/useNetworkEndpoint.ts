import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { NetworkEndpointResponse, NetworkEndpointStatus } from '../types/api-access';
import { getLogger } from '../utils/logger';

const logger = getLogger('useNetworkEndpoint');
const NO_ANSWER = 'The request did not reach the backend.';
/** As often as the backend looks at the computer's networks itself. */
const REFRESH_MS = 10_000;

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
  const [running, setRunning] = useState(0);
  const shown = useRef(true);
  /** The last request made and the last one whose answer is shown: "off" does not wait for others. */
  const asked = useRef(0);
  const answered = useRef(0);
  const inFlight = useRef(0);

  const change = useCallback<NetworkEndpointState['change']>(async (command) => {
    const api = getElectronAPI();
    if (!api?.get_network_endpoint) return false;
    const request = ++asked.current;
    const isNews = () => {
      if (!shown.current || request < answered.current) return false;
      answered.current = request;
      return true;
    };
    setRunning(++inFlight.current);
    try {
      const answer = await command(api);
      if (!isNews()) return answer.success;
      setStatus(answer.status);
      setRefusal(answer.success ? null : (answer.reason ?? 'The backend refused without giving a reason.'));
      return answer.success;
    } catch (error) {
      logger.warn('a network access request failed', { error });
      if (isNews()) setRefusal(error instanceof Error && error.message ? error.message : NO_ANSWER);
      return false;
    } finally {
      inFlight.current -= 1;
      if (shown.current) setRunning(inFlight.current);
    }
  }, []);

  useEffect(() => {
    shown.current = true;
    void change((api) => api.get_network_endpoint());
    // The computer's addresses and what is wrong change on their own.
    const refresh = async () => {
      const before = asked.current;
      if (inFlight.current > 0) return;
      try {
        const answer = await getElectronAPI()?.get_network_endpoint();
        if (answer?.success && shown.current && asked.current === before) setStatus(answer.status);
      } catch (error) {
        logger.warn('network access could not be looked at again', { error });
      }
    };
    const timer = window.setInterval(() => void refresh(), REFRESH_MS);
    return () => {
      window.clearInterval(timer);
      shown.current = false;
    };
  }, [change]);

  return { status, refusal, busy: running > 0, change };
}
