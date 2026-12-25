import { cleanup, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { Rail } from './Rail';
import type { CalmView } from './navigation';

function renderRail(view: CalmView, onNavigate = vi.fn(), showSharing = false, showCloud = false) {
  render(
    <Rail view={view} engines={[]} showEngines={false} showSharing={showSharing} showCloud={showCloud} ramTotalBytes={null} vramTotalBytes={null} onNavigate={onNavigate} />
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

  it('offers Sharing as a place and marks it current in its view', async () => {
    const onNavigate = renderRail({ kind: 'sharing' }, vi.fn(), true);
    const sharing = screen.getByRole('button', { name: 'Sharing' });
    expect(sharing).toHaveAttribute('aria-current', 'page');
    await userEvent.click(sharing);
    expect(onNavigate).toHaveBeenCalledWith({ kind: 'sharing' });
  });

  it('offers Cloud models as a place only where it is shown', async () => {
    const onNavigate = renderRail({ kind: 'cloud' }, vi.fn(), false, true);
    const cloud = screen.getByRole('button', { name: 'Cloud models' });
    expect(cloud).toHaveAttribute('aria-current', 'page');
    await userEvent.click(cloud);
    expect(onNavigate).toHaveBeenCalledWith({ kind: 'cloud' });
    cleanup();
    renderRail({ kind: 'library' });
    expect(screen.queryByRole('button', { name: 'Cloud models' })).toBeNull();
  });
});
