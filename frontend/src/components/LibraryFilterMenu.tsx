/**
 * The library's one filter control: a popover holding every facet, and a
 * removable chip for the facet in effect. The chip shows only while a filter
 * other than "All" is set. Counts come from the caller's projection.
 */

import { useId, useRef, useState, type ReactNode } from 'react';
import { Check, ListFilter, X } from 'lucide-react';
import { Popover } from './ui';
import type { LibraryFilter } from './calm/navigation';

export interface LibraryFilterOption {
  filter: LibraryFilter;
  label: string;
  count: number;
  icon: ReactNode;
}

export interface LibraryFilterGroup {
  label: string;
  options: readonly LibraryFilterOption[];
}

export function libraryFilterKey(filter: LibraryFilter): string {
  return typeof filter === 'object' ? `kind:${filter.kind}` : filter;
}

interface LibraryFilterMenuProps {
  filter: LibraryFilter;
  onFilterChange: (filter: LibraryFilter) => void;
  groups: readonly LibraryFilterGroup[];
  /** Names the filter in effect when no listed option matches it, such as a kind no visible model has. */
  describeFilter: (filter: LibraryFilter) => string;
}

function FilterGroup({
  group,
  current,
  onSelect,
}: {
  group: LibraryFilterGroup;
  current: string;
  onSelect: (filter: LibraryFilter) => void;
}) {
  const headingId = useId();
  if (group.options.length === 0) {
    return null;
  }
  return (
    <div className="menu-group">
      <p className="menu-h" id={headingId}>{group.label}</p>
      <div role="group" aria-labelledby={headingId}>
        {group.options.map((option) => {
          const pressed = libraryFilterKey(option.filter) === current;
          return (
            <button
              key={libraryFilterKey(option.filter)}
              type="button"
              className="menu-item"
              aria-pressed={pressed}
              aria-label={`${option.label}, ${option.count}`}
              onClick={() => onSelect(option.filter)}
            >
              {option.icon}
              <span className="t">{option.label}</span>
              <span className="n" aria-hidden="true">{option.count}</span>
              <Check className="i xs tick" aria-hidden="true" />
            </button>
          );
        })}
      </div>
    </div>
  );
}

export function LibraryFilterMenu({ filter, onFilterChange, groups, describeFilter }: LibraryFilterMenuProps) {
  const [isOpen, setIsOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const current = libraryFilterKey(filter);
  const active =
    filter === 'all'
      ? null
      : (groups.flatMap((group) => group.options).find((option) => libraryFilterKey(option.filter) === current) ?? null);
  const activeLabel = filter === 'all' ? null : (active?.label ?? describeFilter(filter));

  const select = (next: LibraryFilter) => {
    onFilterChange(next);
    setIsOpen(false);
  };

  return (
    <>
      {activeLabel && (
        <button
          type="button"
          className="chip active-filter"
          aria-label={`Clear filter: ${activeLabel}`}
          onClick={() => {
            onFilterChange('all');
            // The chip goes away with the filter, so focus moves to Filter rather than the page.
            triggerRef.current?.focus();
          }}
        >
          {active?.icon}
          <span>{activeLabel}</span>
          <X className="i xs" aria-hidden="true" />
        </button>
      )}
      <Popover
        isOpen={isOpen}
        onOpenChange={setIsOpen}
        label="Filter models"
        rootClassName="menu-anchor"
        contentClassName="menu"
        trigger={(triggerProps) => (
          <button
            {...triggerProps}
            ref={(element) => {
              triggerProps.ref(element);
              triggerRef.current = element;
            }}
            type="button"
            className="btn"
            aria-label="Filter models"
          >
            <ListFilter className="i sm" aria-hidden="true" />
            Filter
          </button>
        )}
      >
        {groups.map((group) => (
          <FilterGroup key={group.label} group={group} current={current} onSelect={select} />
        ))}
      </Popover>
    </>
  );
}
