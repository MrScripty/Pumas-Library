import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { PRIMARY_VOLUME_ID, resetLibraryVolumesStoreForTests } from '../hooks/useLibraryVolumes';
import { DownloadVolumeSelect } from './DownloadVolumeSelect';

const { listLibraryVolumes } = vi.hoisted(() => ({ listLibraryVolumes: vi.fn() }));
vi.mock('../api/models', () => ({ modelsAPI: { listLibraryVolumes } }));

const volume = (volume_id: string, label: string, more: object = {}) => ({
  volume_id, label, kind: volume_id === PRIMARY_VOLUME_ID ? 'primary' : 'additional',
  root: `/${label}`, state: 'online', model_count: 0, payload_bytes: 0, ...more,
});

function respond(volumes: object[]) {
  listLibraryVolumes.mockResolvedValue({
    success: true,
    report: {
      contract_version: 1, volumes, placements: [], moves: [], issues: [], found: [],
      found_search: { state: 'finished' },
    },
  });
}

const main = volume(PRIMARY_VOLUME_ID, 'Main volume');

describe('DownloadVolumeSelect', () => {
  beforeEach(() => {
    resetLibraryVolumesStoreForTests();
    listLibraryVolumes.mockReset();
  });

  it('is not shown without a second volume', async () => {
    respond([main]);
    const { container } = render(<DownloadVolumeSelect volumeId={PRIMARY_VOLUME_ID} onChange={vi.fn()} />);
    await vi.waitFor(() => expect(listLibraryVolumes).toHaveBeenCalled());
    expect(container).toBeEmptyDOMElement();
  });

  it('offers the volumes that can take a download', async () => {
    respond([
      main,
      volume('second', 'Second drive', { available_bytes: 5_000_000_000 }),
      volume('away', 'Old drive', { state: 'offline', offline_category: 'not_connected' }),
      volume('locked', 'Locked drive', { changes_refused: { code: 'not_writable', reason: 'read-only' } }),
    ]);
    const onChange = vi.fn();
    render(<DownloadVolumeSelect volumeId={PRIMARY_VOLUME_ID} onChange={onChange} />);
    const select = await screen.findByRole('combobox', { name: 'Download to' });
    expect(select).toHaveValue(PRIMARY_VOLUME_ID);
    expect(screen.getByRole('option', { name: /Second drive \(.* free\)/ })).toBeEnabled();
    expect(screen.getByRole('option', { name: /Old drive .*not connected/ })).toBeDisabled();
    expect(screen.getByRole('option', { name: /Locked drive .*can't be changed now/ })).toBeDisabled();
    fireEvent.change(select, { target: { value: 'second' } });
    expect(onChange).toHaveBeenCalledWith('second');
  });

  it('keeps showing a chosen volume that was removed', async () => {
    respond([main]);
    render(<DownloadVolumeSelect volumeId="second" onChange={vi.fn()} />);
    expect(await screen.findByRole('combobox', { name: 'Download to' })).toHaveDisplayValue('A volume that was removed');
  });
});
