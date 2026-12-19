import type { ReactNode } from 'react';
import { Tooltip } from '../ui';

/**
 * One symbol action of a calm list row (Library and Find models): named for
 * assistive technology, with its name as the tooltip. `reveal` keeps it out of
 * sight until the row is hovered or focused; `go` marks the row's main action.
 */
export function RowAct({
  label,
  onClick,
  children,
  reveal = false,
  go = false,
  disabled = false,
  pressed,
  className = '',
}: {
  label: string;
  onClick?: () => void;
  children: ReactNode;
  reveal?: boolean;
  go?: boolean;
  disabled?: boolean;
  pressed?: boolean;
  className?: string;
}) {
  return (
    <Tooltip content={label}>
      <button
        type="button"
        className={`act${reveal ? ' reveal' : ''}${go ? ' go' : ''} ${className}`}
        aria-label={label}
        aria-pressed={pressed}
        onClick={onClick}
        disabled={disabled}
      >
        {children}
      </button>
    </Tooltip>
  );
}
