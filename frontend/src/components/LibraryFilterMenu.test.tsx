import { useState } from 'react';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { LibraryFilterMenu, type LibraryFilterGroup } from './LibraryFilterMenu';
import type { LibraryFilter } from './calm/navigation';

const groups: LibraryFilterGroup[] = [
  {
    label: 'Show',
    options: [
      { filter: 'all', label: 'All', count: 3, icon: null },
      { filter: 'running', label: 'Running', count: 1, icon: null },
    ],
  },
  {
    label: 'Kind',
    options: [
      { filter: { kind: 'llm' }, label: 'Language models', count: 2, icon: null },
      { filter: { kind: 'embedding' }, label: 'Embeddings', count: 1, icon: null },
    ],
  },
];

function Harness({ initial = 'all', onChange = vi.fn() }: { initial?: LibraryFilter; onChange?: (filter: LibraryFilter) => void }) {
  const [filter, setFilter] = useState<LibraryFilter>(initial);
  return (
    <LibraryFilterMenu
      filter={filter}
      onFilterChange={(next) => {
        onChange(next);
        setFilter(next);
      }}
      groups={groups}
      describeFilter={(value) => (typeof value === 'object' ? `kind ${value.kind}` : value)}
    />
  );
}

describe('LibraryFilterMenu', () => {
  it('shows no chip while every model is shown', () => {
    render(<Harness />);
    expect(screen.getByRole('button', { name: 'Filter models' })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('button', { name: /^Clear filter/ })).not.toBeInTheDocument();
  });

  it('lists every facet with its count, grouped and marking the one in effect', async () => {
    render(<Harness initial={{ kind: 'llm' }} />);
    await userEvent.click(screen.getByRole('button', { name: 'Filter models' }));
    const dialog = await screen.findByRole('dialog', { name: 'Filter models' });
    const show = within(dialog).getByRole('group', { name: 'Show' });
    const kind = within(dialog).getByRole('group', { name: 'Kind' });
    expect(within(show).getAllByRole('button').map((button) => button.getAttribute('aria-label'))).toEqual(['All, 3', 'Running, 1']);
    expect(within(kind).getByRole('button', { name: 'Language models, 2' })).toHaveAttribute('aria-pressed', 'true');
    expect(within(kind).getByRole('button', { name: 'Embeddings, 1' })).toHaveAttribute('aria-pressed', 'false');
    // Focus enters the popover at its first facet.
    await waitFor(() => expect(within(show).getByRole('button', { name: 'All, 3' })).toHaveFocus());
  });

  it('applies a facet, closes, returns focus to Filter and shows a removable chip', async () => {
    const onChange = vi.fn();
    render(<Harness onChange={onChange} />);
    const trigger = screen.getByRole('button', { name: 'Filter models' });
    await userEvent.click(trigger);
    await userEvent.click(await screen.findByRole('button', { name: 'Running, 1' }));
    expect(onChange).toHaveBeenLastCalledWith('running');
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Filter models' })).not.toBeInTheDocument());
    await waitFor(() => expect(trigger).toHaveFocus());

    const chip = screen.getByRole('button', { name: 'Clear filter: Running' });
    chip.focus();
    await userEvent.keyboard('{Enter}');
    expect(onChange).toHaveBeenLastCalledWith('all');
    expect(screen.queryByRole('button', { name: /^Clear filter/ })).not.toBeInTheDocument();
    expect(trigger).toHaveFocus();
  });

  it('names a filter in effect that no listed option matches', () => {
    render(<Harness initial={{ kind: 'audio' }} />);
    expect(screen.getByRole('button', { name: 'Clear filter: kind audio' })).toBeVisible();
  });

  it('closes on Escape without changing the filter', async () => {
    const onChange = vi.fn();
    render(<Harness onChange={onChange} />);
    const trigger = screen.getByRole('button', { name: 'Filter models' });
    await userEvent.click(trigger);
    await screen.findByRole('dialog', { name: 'Filter models' });
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Filter models' })).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
    expect(onChange).not.toHaveBeenCalled();
  });
});
