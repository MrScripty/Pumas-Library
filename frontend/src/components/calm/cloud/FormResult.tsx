import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react';
import { PumasError } from '../../../errors';

interface Refusals {
  known: ReadonlyMap<string, string>;
  set: (action: string, refusal: string | null) => void;
}

const RefusalsContext = createContext<Refusals | null>(null);

/**
 * Keeps refusals while their form is not drawn: one that arrives after the
 * owner moved to another provider or closed a row is there when they return.
 */
export function RefusalKeeper({ children }: { children: ReactNode }) {
  const [known, setKnown] = useState<ReadonlyMap<string, string>>(new Map());
  const set = useCallback((action: string, refusal: string | null) => {
    setKnown((current) => {
      const next = new Map(current);
      if (refusal === null) next.delete(action);
      else next.set(action, refusal);
      return next;
    });
  }, []);
  const refusals = useMemo(() => ({ known, set }), [known, set]);
  return <RefusalsContext.Provider value={refusals}>{children}</RefusalsContext.Provider>;
}

export interface Action<Wanted> {
  /** The backend's reason for refusing the last attempt. */
  refusal: string | null;
  /** What to say of the last attempt that was applied. */
  said: string;
  /** Resolves to whether the backend applied it. */
  run: (wanted: Wanted, say?: string) => Promise<boolean>;
  /** Drops `said`: a field changed, so it is no longer about what is shown. */
  edited: () => void;
}

/** What the backend said to one form or button. `name` is unique on the page. */
export function useAction<Wanted>(
  name: string,
  act: (wanted: Wanted) => Promise<string | null>,
): Action<Wanted> {
  const refusals = useContext(RefusalsContext);
  if (!refusals) throw new PumasError('useAction needs a RefusalKeeper');
  const { known, set } = refusals;
  const [said, setSaid] = useState('');
  const run = useCallback(async (wanted: Wanted, say = '') => {
    setSaid('');
    const refused = await act(wanted);
    set(name, refused);
    if (refused === null) setSaid(say);
    return refused === null;
  }, [act, name, set]);
  const edited = useCallback(() => setSaid(''), []);
  return { refusal: known.get(name) ?? null, said, run, edited };
}

/** What came of an action, also for a screen reader. */
export function FormResult({ action }: { action: Pick<Action<never>, 'refusal' | 'said'> }) {
  return action.refusal ? (
    <p className="message error" role="alert" data-testid="cloud-refusal">{action.refusal}</p>
  ) : (
    <p className="note cloud-result" role="status" data-testid="cloud-saved">{action.said}</p>
  );
}
