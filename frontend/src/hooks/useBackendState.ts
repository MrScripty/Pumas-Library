import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import { getLogger } from '../utils/logger';

const logger = getLogger('useBackendState');
const NO_ANSWER = 'The request did not reach the backend.';
export type Api = NonNullable<ReturnType<typeof getElectronAPI>>;

/** Every method about the state answers with all of it. */
interface Answer {
  success: boolean;
  reason?: string | null;
}

export interface BackendState<T extends Answer> {
  /** The latest answer; `null` until the first. */
  answer: T | null;
  /** The backend's reason for the last refused change, or why there is no answer. */
  refusal: string | null;
  busy: boolean;
  /** Makes one change; whether it was made. Its answer is the new state. */
  change: (command: (api: Api) => Promise<T>) => Promise<boolean>;
}

/**
 * State the backend owns, that is changed here and also changes on its own.
 * Holds the backend's answers; it decides nothing. `read` must not change
 * between renders.
 */
export function useBackendState<T extends Answer>(read: (api: Api) => Promise<T>, refreshMs: number): BackendState<T> {
  const [answer, setAnswer] = useState<T | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [running, setRunning] = useState(0);
  const shown = useRef(true);
  /** The last request made and the last one whose answer is shown: "off" does not wait for others. */
  const asked = useRef(0);
  const answered = useRef(0);
  const inFlight = useRef(0);

  const change = useCallback<BackendState<T>['change']>(async (command) => {
    const api = getElectronAPI();
    if (!api) return false;
    const request = ++asked.current;
    const isNews = () => {
      if (!shown.current || request < answered.current) return false;
      answered.current = request;
      return true;
    };
    setRunning(++inFlight.current);
    try {
      const given = await command(api);
      if (!isNews()) return given.success;
      setAnswer(given);
      setRefusal(given.success ? null : (given.reason ?? 'The backend refused without giving a reason.'));
      return given.success;
    } catch (error) {
      logger.warn('a request failed', { error });
      if (isNews()) setRefusal(error instanceof Error && error.message ? error.message : NO_ANSWER);
      return false;
    } finally {
      inFlight.current -= 1;
      if (shown.current) setRunning(inFlight.current);
    }
  }, []);

  useEffect(() => {
    shown.current = true;
    void change(read);
    const refresh = async () => {
      const before = asked.current;
      if (inFlight.current > 0) return;
      try {
        const api = getElectronAPI();
        const given = api && (await read(api));
        if (given?.success && shown.current && asked.current === before) setAnswer(given);
      } catch (error) {
        logger.warn('the state could not be read again', { error });
      }
    };
    const timer = window.setInterval(() => void refresh(), refreshMs);
    return () => {
      window.clearInterval(timer);
      shown.current = false;
    };
  }, [change, read, refreshMs]);

  return { answer, refusal, busy: running > 0, change };
}
