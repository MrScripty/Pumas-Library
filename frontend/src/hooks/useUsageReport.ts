import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { UsageReportQuery, UsageReportResponse } from '../types/api-usage';
import { getLogger } from '../utils/logger';

const logger = getLogger('useUsageReport');
const NO_BACKEND = 'Usage needs the desktop app’s backend.';

type Api = NonNullable<ReturnType<typeof getElectronAPI>>;

interface UsageReportState {
  /** The last report; it stays while the next one loads. `null` until the first. */
  answer: UsageReportResponse | null;
  /** What `answer` was asked with, which can differ from the query that loads. */
  answered: UsageReportQuery | null;
  /** Why there is no report, or why the last change was refused. */
  error: string | null;
  loading: boolean;
  refresh: () => Promise<void>;
  /** Makes one change, then reads the report again. */
  change: (command: (api: Api) => Promise<{ success: boolean; reason?: string | null }>) => Promise<boolean>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * The usage ledger's report (ADR 0018 section 7). The backend counts; this
 * holds its answer. `ask` makes the query at each read, so a period that ends
 * now does.
 */
export function useUsageReport(ask: () => UsageReportQuery): UsageReportState {
  const [last, setLast] = useState<{ answer: UsageReportResponse; query: UsageReportQuery } | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  // The newest read: an older one that answers late is dropped.
  const latest = useRef(0);
  // What the page asks now, also for a change that began before.
  const current = useRef(ask);

  const refresh = useCallback(async () => {
    const query = current.current();
    const read = ++latest.current;
    const api = getElectronAPI();
    if (!api?.get_usage_report) {
      setLoadError(NO_BACKEND);
      return;
    }
    setLoading(true);
    try {
      const next = await api.get_usage_report(query);
      if (read !== latest.current) return;
      setLast({ answer: next, query });
      setLoadError(next.success ? null : next.reason ?? 'The backend refused without giving a reason.');
    } catch (error) {
      if (read !== latest.current) return;
      logger.warn('get_usage_report failed', { error });
      // Figures of another period would read as those of this one.
      setLast(null);
      setLoadError(message(error, 'Usage could not be loaded.'));
    }
    setLoading(false);
  }, []);

  useEffect(() => {
    current.current = ask;
    void refresh();
    return () => {
      // Drops the answer of the query this effect was for.
      latest.current += 1;
    };
  }, [ask, refresh]);

  const change = useCallback<UsageReportState['change']>(async (command) => {
    const api = getElectronAPI();
    if (!api) {
      setRefusal(NO_BACKEND);
      return false;
    }
    let refused: string | null = null;
    try {
      const outcome = await command(api);
      if (!outcome.success) refused = outcome.reason ?? 'The backend refused without giving a reason.';
    } catch (error) {
      refused = message(error, 'The request did not reach the backend.');
    }
    setRefusal(refused);
    await refresh();
    return refused === null;
  }, [refresh]);

  return { answer: last?.answer ?? null, answered: last?.query ?? null, error: refusal ?? loadError, loading, refresh, change };
}
