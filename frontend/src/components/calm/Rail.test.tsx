import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Rail } from './Rail';
import type { CalmView } from './navigation';

function renderRail(view: CalmView, onNavigate = vi.fn(), showServing = false) {
  render(
    <Rail view={view} engines={[]} showEngines={false} showServing={showServing} ramTotalBytes={null} vramTotalBytes={null} onNavigate={onNavigate} />
  );
  return onNavigate;
}

describe('Rail', () => {
  it('keeps Library current on the library maintenance page and returns to the library from there', async () => {
    const onNavigate = renderRail({ kind: 'maintenance' });
    const library = screen.getByRole('button', { name: 'Library' });
    expect(library).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('button', { name: 'Find models' })).not.toHaveAttribute('aria-current');
    await userEvent.click(library);
    expect(onNavigate).toHaveBeenCalledWith({ kind: 'library' });
  });

  it('marks Find models current only in its own view', () => {
    renderRail({ kind: 'discover' });
    expect(screen.getByRole('button', { name: 'Find models' })).toHaveAttribute('aria-current', 'page');
    expect(screen.getByRole('button', { name: 'Library' })).not.toHaveAttribute('aria-current');
  });

  it.each([
    ['Cloud models', 'cloud'],
    ['Sharing', 'sharing'],
    ['Access', 'access'],
    ['Requests', 'requests'],
    ['Usage', 'usage'],
  ] as const)('offers %s as a place and marks it current in its view', async (name, kind) => {
    const onNavigate = renderRail({ kind }, vi.fn(), true);
    const place = screen.getByRole('button', { name });
    expect(place).toHaveAttribute('aria-current', 'page');
    await userEvent.click(place);
    expect(onNavigate).toHaveBeenCalledWith({ kind });
  });

  it('has no places about serving in the library-only build', () => {
    renderRail({ kind: 'library' });
    for (const name of ['Cloud models', 'Access', 'Requests', 'Usage', 'Sharing']) {
      expect(screen.queryByRole('button', { name })).toBeNull();
    }
  });

  it('keeps the places about serving together, after those for models on this machine', () => {
    renderRail({ kind: 'library' }, vi.fn(), true);
    expect(screen.getAllByRole('button').map((place) => place.getAttribute('aria-label'))).toEqual([
      'Library', 'Find models', 'Cloud models', 'Access', 'Requests', 'Usage', 'Sharing',
    ]);
  });
});
