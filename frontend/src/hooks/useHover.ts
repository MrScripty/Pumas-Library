import { useEffect, useMemo, useState, type PointerEvent as ReactPointerEvent } from 'react';

interface HoverOptions {
  /** Ends a hover in progress and ignores new ones. */
  isDisabled?: boolean;
  onHoverStart?: () => void;
}

function contains(container: Element, target: EventTarget | null): boolean {
  return target instanceof Node && container.contains(target);
}

/**
 * Whether a mouse or pen is over an element. Touch never counts, because a
 * tap has no pointer leaving afterwards and the hover would stick.
 */
export function useHover({ isDisabled = false, onHoverStart }: HoverOptions = {}) {
  const [hoveredElement, setHoveredElement] = useState<Element | null>(null);
  if (isDisabled && hoveredElement) {
    setHoveredElement(null);
  }

  useEffect(() => {
    if (!hoveredElement) return undefined;
    // No pointerleave arrives when the element under the pointer is removed or
    // shrinks away; the next pointerover elsewhere shows the hover has ended.
    const endWhenOutside = (event: PointerEvent) => {
      if (event.pointerType !== 'touch' && !contains(hoveredElement, event.target)) {
        setHoveredElement(null);
      }
    };
    const { ownerDocument } = hoveredElement;
    ownerDocument.addEventListener('pointerover', endWhenOutside, true);
    return () => ownerDocument.removeEventListener('pointerover', endWhenOutside, true);
  }, [hoveredElement]);

  const hoverProps = useMemo(() => ({
    onPointerEnter: (event: ReactPointerEvent) => {
      // React also reports entering a portal's content, which is elsewhere.
      if (isDisabled || event.pointerType === 'touch' || !contains(event.currentTarget, event.target)) return;
      setHoveredElement(event.currentTarget);
      onHoverStart?.();
    },
    onPointerLeave: (event: ReactPointerEvent) => {
      if (event.pointerType !== 'touch') setHoveredElement(null);
    },
  }), [isDisabled, onHoverStart]);

  return { hoverProps, isHovered: hoveredElement !== null };
}
