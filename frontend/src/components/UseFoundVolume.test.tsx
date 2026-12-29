import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { FoundVolume } from '../hooks/useLibraryVolumes';

const { listLibraryVolumes, registerLibraryVolume, checkLibraryVolume } = vi.hoisted(() => ({
  listLibraryVolumes: vi.fn(),
  registerLibraryVolume: vi.fn(),
  checkLibraryVolume: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: { listLibraryVolumes, registerLibraryVolume, checkLibraryVolume },
}));

const { UseFoundVolume } = await import('./UseFoundVolume');

const drive: FoundVolume = {
  found_id: 'one', label: 'Travel', root: '/media/travel', kind: 'library', is_volume: true,
  volume_id: '2f0d9a55-7c1b-4f0e-8a83-5f6b1c2d3e4f', can_open: true, code: 'ready',
  reason: 'One drive of a Pumas library, with 2 models', dismissed: false,
};
const UNCONFIRMED = '/media/travel belongs to the library at /home/other, which cannot be checked';
const openLibraryVolume = vi.fn();

beforeEach(() => {
  vi.clearAllMocks();
  listLibraryVolumes.mockResolvedValue({ success: true, report: { volumes: [], moves: [], found_search: {} } });
  window.electronAPI = { open_library_volume: openLibraryVolume } as unknown as NonNullable<typeof window.electronAPI>;
});

const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }));

describe('using a found volume', () => {
  it('adds it, and asks first when its library cannot be checked', async () => {
    const onAdded = vi.fn();
    registerLibraryVolume.mockResolvedValueOnce({
      success: false, result: { outcome: 'refused', code: 'owner_unconfirmed', reason: UNCONFIRMED },
    });
    render(<UseFoundVolume volume={drive} onAdded={onAdded} />);
    click('Add Travel to this library');
    expect(await screen.findByRole('alert')).toHaveTextContent(UNCONFIRMED);
    expect(registerLibraryVolume).toHaveBeenLastCalledWith('/media/travel', null, false);
    expect(onAdded).not.toHaveBeenCalled();

    registerLibraryVolume.mockResolvedValueOnce({ success: true, result: { outcome: 'registered', volume: {} } });
    click('Add it here anyway');
    await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
    expect(registerLibraryVolume).toHaveBeenLastCalledWith('/media/travel', null, true);
  });

  it('shows any other refusal without a way around it', async () => {
    registerLibraryVolume.mockResolvedValue({
      success: false, result: { outcome: 'refused', code: 'marker_conflict', reason: 'still used' },
    });
    render(<UseFoundVolume volume={drive} onAdded={vi.fn()} />);
    click('Add Travel to this library');
    expect(await screen.findByRole('alert')).toHaveTextContent('still used');
    expect(screen.queryByRole('button', { name: 'Add it here anyway' })).toBeNull();
  });

  it('restarts to open it by itself only after a check and a confirmation', async () => {
    checkLibraryVolume.mockResolvedValue({
      success: true, result: { outcome: 'ready', volume_id: drive.volume_id, label: 'Travel', root: drive.root },
    });
    openLibraryVolume.mockResolvedValue({ status: 'restarting' });
    render(<UseFoundVolume volume={drive} onAdded={vi.fn()} />);
    click('Open Travel by itself');
    await screen.findByRole('button', { name: 'Restart Pumas' });
    expect(checkLibraryVolume).toHaveBeenCalledWith('/media/travel');
    expect(openLibraryVolume).not.toHaveBeenCalled();
    click('Cancel');
    expect(screen.queryByRole('button', { name: 'Restart Pumas' })).toBeNull();
    click('Open Travel by itself');
    fireEvent.click(await screen.findByRole('button', { name: 'Restart Pumas' }));
    await waitFor(() => expect(openLibraryVolume).toHaveBeenCalledExactlyOnceWith('/media/travel'));
  });

  it('says why it cannot be opened by itself', async () => {
    checkLibraryVolume.mockResolvedValue({
      success: false, result: { outcome: 'refused', code: 'volume_in_use', reason: 'another Pumas is using it' },
    });
    render(<UseFoundVolume volume={drive} onAdded={vi.fn()} />);
    click('Open Travel by itself');
    expect(await screen.findByRole('alert')).toHaveTextContent('another Pumas is using it');
    expect(screen.queryByRole('button', { name: 'Restart Pumas' })).toBeNull();
  });
});
