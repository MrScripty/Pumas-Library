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
 * changes.
 */
export function useBudgets(version: unknown = null): BudgetsState {
  const [budgets, setBudgets] = useState<readonly BudgetStatus[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // The newest call: an older one that answers late is dropped.
  const latest = useRef(0);

  const ask = useCallback(async (command: (api: Api) => Promise<BudgetsResponse>): Promise<string | null> => {
    const call = ++latest.current;
    const api = getElectronAPI();
    if (!api?.get_budgets) return NO_BACKEND;
    try {
      const answer = await command(api);
      if (!answer.success) return answer.reason ?? NO_REASON;
      if (call === latest.current) {
        setBudgets(answer.budgets ?? []);
        setError(null);
      }
      return null;
    } catch (cause) {
      logger.warn('A budget call failed', { error: cause });
      return message(cause, 'The request did not reach the backend.');
    }
  }, []);

  useEffect(() => {
    let current = true;
    void ask((api) => api.get_budgets()).then((refused) => {
      if (current && refused) setError(refused);
    });
    return () => {
      current = false;
    };
  }, [ask, version]);

  const change = useCallback(async (command: (api: Api) => Promise<BudgetsResponse>) => {
    setBusy(true);
    const refused = await ask(command);
    setBusy(false);
    return refused;
  }, [ask]);

  return {
    budgets,
    error,
    busy,
    save: useCallback((budget) => change((api) => api.set_budget(budget)), [change]),
    remove: useCallback((id) => change((api) => api.remove_budget(id)), [change]),
  };
}
