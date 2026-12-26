import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { BudgetInput, BudgetsResponse, BudgetStatus } from '../types/api-usage';
import { getLogger } from '../utils/logger';

const logger = getLogger('useBudgets');
const NO_BACKEND = 'Budgets need the desktop app’s backend.';
const NO_REASON = 'The backend refused without giving a reason.';

type Api = NonNullable<ReturnType<typeof getElectronAPI>>;

interface BudgetsState {
  /** `null` until the first answer. */
  budgets: readonly BudgetStatus[] | null;
  /** Why they could not be read. */
  error: string | null;
  busy: boolean;
  /** Both resolve to the backend's reason for refusing, or `null`. */
  save: (budget: BudgetInput) => Promise<string | null>;
  remove: (id: string) => Promise<string | null>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * The owner's budgets for cloud models (ADR 0018 section 7). The backend sums
 * and decides; this holds its answers. `version` reads them again when it
 * changes, so it must be a value that is the same while nothing changed.
 */
export function useBudgets(version: unknown = null): BudgetsState {
  const [budgets, setBudgets] = useState<readonly BudgetStatus[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The newest call that may say what the budgets are: a read that began before
  // or during a change can hold what was there before it.
  const latest = useRef(0);

  const ask = useCallback(async (command: (api: Api) => Promise<BudgetsResponse>): Promise<string | BudgetsResponse> => {
    const api = getElectronAPI();
    if (!api?.get_budgets) return NO_BACKEND;
    try {
      const answer = await command(api);
      return answer.success ? answer : answer.reason ?? NO_REASON;
    } catch (cause) {
      logger.warn('A budget call failed', { error: cause });
      return message(cause, 'The request did not reach the backend.');
    }
  }, []);

  const show = useCallback((answer: BudgetsResponse) => {
    setBudgets(answer.budgets ?? []);
    setError(null);
  }, []);

  const read = useCallback(async () => {
    const call = ++latest.current;
    const answer = await ask((api) => api.get_budgets());
    if (call !== latest.current) return;
    if (typeof answer === 'string') setError(answer);
    else show(answer);
  }, [ask, show]);

  useEffect(() => {
    void read();
    return () => {
      latest.current += 1;
    };
  }, [read, version]);

  const change = useCallback(async (command: (api: Api) => Promise<BudgetsResponse>) => {
    setBusy(true);
    const answer = await ask(command);
    latest.current += 1;
    setBusy(false);
    if (typeof answer !== 'string') {
      show(answer);
      return null;
    }
    // A read that this one overtook may have been the only one.
    void read();
    return answer;
  }, [ask, read, show]);

  return {
    budgets,
    error,
    busy,
    save: useCallback((budget) => change((api) => api.set_budget(budget)), [change]),
    remove: useCallback((id) => change((api) => api.remove_budget(id)), [change]),
  };
}
