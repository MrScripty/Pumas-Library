import React, { useId, useState } from 'react';
import { useFocusWithin, useHover, useKeyboard } from '@react-aria/interactions';

type TooltipPosition = 'top' | 'bottom' | 'left' | 'right';

interface TooltipProps {
  children: React.ReactNode;
  content: string;
  position?: TooltipPosition;
  className?: string;
  /**
   * The tip is the trigger's name (an icon-only button), so it labels the
   * trigger instead of describing it; a screen reader then says it once.
   * It replaces any `aria-labelledby` on the child and keeps its description.
   */
  labelsTrigger?: boolean;
  /** Long content (a sentence, not a label) wraps at a bounded width. */
  wraps?: boolean;
}

const positionClasses: Record<TooltipPosition, string> = {
  top: 'absolute bottom-full left-1/2 -translate-x-1/2 mb-1',
  bottom: 'absolute top-full left-1/2 -translate-x-1/2 mt-1',
  left: 'absolute right-full top-1/2 -translate-y-1/2 mr-1',
  // Fixed and anchored to the trigger, so the scrolling rail does not clip it.
  right: 'fixed ml-1',
};

type DescribableProps = { 'aria-describedby'?: string; 'aria-labelledby'?: string };

/**
 * Describes its trigger. Opens on pointer hover and on keyboard focus, closes
 * on Escape, and stays in the DOM while hidden so `aria-describedby` on the
 * trigger always resolves.
 */
export const Tooltip: React.FC<TooltipProps> = ({
  children,
  content,
  position = 'top',
  className = '',
  labelsTrigger = false,
  wraps = false,
}) => {
  const tooltipId = useId();
  const anchorName = position === 'right' ? `--tooltip-${tooltipId.replace(/[^\w-]/g, '')}` : undefined;
  const [isHovered, setIsHovered] = useState(false);
  const [isFocused, setIsFocused] = useState(false);
  const [isDismissed, setIsDismissed] = useState(false);
  const { hoverProps } = useHover({
    onHoverStart: () => {
      setIsDismissed(false);
      setIsHovered(true);
    },
    onHoverEnd: () => setIsHovered(false),
  });
  const { focusWithinProps } = useFocusWithin({
    onFocusWithinChange: (focused) => {
      if (focused) setIsDismissed(false);
      setIsFocused(focused);
    },
  });
  const hasContent = content.length > 0;
  const isOpen = hasContent && !isDismissed && (isHovered || isFocused);
  const { keyboardProps } = useKeyboard({
    onKeyDown: (event) => {
      if (event.key === 'Escape' && isOpen) {
        setIsDismissed(true);
      }
      // Escape and every other key still reach enclosing dialogs and lists.
      event.continuePropagation();
    },
  });

  // The single interactive child is the trigger; otherwise the wrapper is.
  const childElement = React.Children.count(children) === 1 && React.isValidElement<DescribableProps>(children)
    ? children
    : null;
  const describedBy = (existing?: string) => [existing, tooltipId].filter(Boolean).join(' ');
  const trigger = childElement && hasContent
    ? React.cloneElement(childElement, labelsTrigger
      // The tip is the whole name; the child's own description still applies.
      ? { 'aria-labelledby': tooltipId, 'aria-describedby': childElement.props['aria-describedby'] }
      : { 'aria-describedby': describedBy(childElement.props['aria-describedby']) })
    : children;

  return (
    <div
      className={`relative inline-flex ${className}`}
      style={anchorName ? { anchorName } : undefined}
      {...hoverProps}
      {...focusWithinProps}
      {...keyboardProps}
      aria-describedby={!childElement && hasContent ? tooltipId : undefined}
    >
      {trigger}
      {hasContent && (
        <div
          id={tooltipId}
          className={`${positionClasses[position]} px-1.5 py-0.5 bg-[hsl(var(--surface-overlay))] border border-[hsl(var(--border-default))] rounded text-[10px] text-[hsl(var(--text-primary))] ${wraps ? 'w-max max-w-xs whitespace-normal' : 'whitespace-nowrap'} z-50 pointer-events-none`}
          style={anchorName ? { positionAnchor: anchorName, positionArea: 'right' } : undefined}
          role="tooltip"
          hidden={!isOpen}
        >
          {content}
        </div>
      )}
    </div>
  );
};
