import { useCallback, useState } from 'react';

export interface Action<Args extends unknown[]> {
  /** The backend's reason for refusing the last attempt. */
  refusal: string | null;
  done: boolean;
  /** Resolves to whether the backend applied it. */
  run: (...args: Args) => Promise<boolean>;
}

/** Keeps what the backend said to one form or button, to show beside it. */
export function useAction<Args extends unknown[]>(
  act: (...args: Args) => Promise<string | null>,
): Action<Args> {
  const [refusal, setRefusal] = useState<string | null>(null);
  const [done, setDone] = useState(false);
  const run = useCallback(async (...args: Args) => {
    setDone(false);
    const refused = await act(...args);
    setRefusal(refused);
    setDone(refused === null);
    return refused === null;
  }, [act]);
  return { refusal, done, run };
}

/** What came of an action, also for a screen reader. */
export function FormResult({ action, saved }: { action: Pick<Action<never>, 'refusal' | 'done'>; saved?: string }) {
  if (action.refusal) {
    return <p className="message error" role="alert" data-testid="cloud-refusal">{action.refusal}</p>;
  }
  return saved ? (
    <p className="note cloud-result" role="status" data-testid="cloud-saved">{action.done ? saved : ''}</p>
  ) : null;
}
