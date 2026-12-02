import { useCallback, useEffect, useRef, useState } from 'react';

export interface Toast {
  id: number;
  message: string;
}

const TOAST_MS = 4200;

/**
 * Short confirmations of a finished action. Toasts own one timer each; the
 * hook clears every timer on unmount so none fires into a dead tree.
 */
export function useToasts() {
  const [toasts, setToasts] = useState<Toast[]>([]);
  const nextId = useRef(1);
  const timers = useRef(new Map<number, ReturnType<typeof setTimeout>>());

  const dismiss = useCallback((id: number) => {
    const timer = timers.current.get(id);
    if (timer) {
      clearTimeout(timer);
      timers.current.delete(id);
    }
    setToasts((current) => current.filter((toast) => toast.id !== id));
  }, []);

  const show = useCallback(
    (message: string) => {
      const id = nextId.current++;
      setToasts((current) => [...current, { id, message }]);
      timers.current.set(
        id,
        setTimeout(() => dismiss(id), TOAST_MS)
      );
    },
    [dismiss]
  );

  useEffect(() => {
    const owned = timers.current;
    return () => {
      for (const timer of owned.values()) {
        clearTimeout(timer);
      }
      owned.clear();
    };
  }, []);

  return { toasts, show, dismiss };
}

export function Toasts({ toasts }: { toasts: readonly Toast[] }) {
  return (
    <div className="toasts" role="status" aria-live="polite">
      {toasts.map((toast) => (
        <div key={toast.id} className="toast">
          <span>{toast.message}</span>
        </div>
      ))}
    </div>
  );
}
