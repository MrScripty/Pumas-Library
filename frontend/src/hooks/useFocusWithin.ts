import { useEffect, useMemo, useState, type FocusEvent as ReactFocusEvent } from 'react';

interface FocusWithinOptions {
  /** Focus entered from outside; moving focus inside does not repeat it. */
  onFocusStart?: () => void;
}

/** Whether focus is on an element or inside it. */
export function useFocusWithin({ onFocusStart }: FocusWithinOptions = {}) {
  const [focusedContainer, setFocusedContainer] = useState<HTMLElement | null>(null);

  useEffect(() => {
    if (!focusedContainer) return undefined;
    // Focus can have moved on before this effect could listen for it.
    if (!focusedContainer.contains(focusedContainer.ownerDocument.activeElement)) {
      setFocusedContainer(null);
      return undefined;
    }
    // A native listener, because React drops the blur that its own update
    // causes when it disables or removes the focused element.
    const endWhenLeaving = ({ relatedTarget }: FocusEvent) => {
      if (!(relatedTarget instanceof Node && focusedContainer.contains(relatedTarget))) {
        setFocusedContainer(null);
      }
    };
    focusedContainer.addEventListener('focusout', endWhenLeaving);
    return () => focusedContainer.removeEventListener('focusout', endWhenLeaving);
  }, [focusedContainer]);

  const focusWithinProps = useMemo(() => ({
    onFocus: (event: ReactFocusEvent<HTMLElement>) => {
      // React also reports focus entering a portal's content, which is elsewhere.
      if (focusedContainer || !event.currentTarget.contains(event.target)) return;
      setFocusedContainer(event.currentTarget);
      onFocusStart?.();
    },
  }), [focusedContainer, onFocusStart]);

  return { focusWithinProps, isFocusWithin: focusedContainer !== null };
}
