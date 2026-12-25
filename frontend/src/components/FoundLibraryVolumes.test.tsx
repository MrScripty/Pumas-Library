import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FoundVolume, FoundVolumeContents, LibraryVolumesReport } from '../hooks/useLibraryVolumes';

const { listLibraryVolumes, findLibraryVolumes, openFoundLibraryVolume, dismissFoundLibraryVolume } = vi.hoisted(() => ({
  listLibraryVolumes: vi.fn(),
  findLibraryVolumes: vi.fn(),
  openFoundLibraryVolume: vi.fn(),
  dismissFoundLibraryVolume: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: { listLibraryVolumes, findLibraryVolumes, openFoundLibraryVolume, dismissFoundLibraryVolume },
}));

const { resetLibraryVolumesStoreForTests } = await import('../hooks/useLibraryVolumes');
const { LibraryVolumesPanel } = await import('./LibraryVolumesPanel');

const OWNER = '/home/other/pumas/shared-resources/models';

const placed: FoundVolume = {
  found_id: 'placed', label: 'Old drive', root: '/media/old-drive', kind: 'placed_files',
  volume_id: '2f0d9a55-7c1b-4f0e-8a83-5f6b1c2d3e4f', owner: { library_root: OWNER, this_library: false },
  model_count: 1, payload_bytes: 3 * 1024 ** 3, can_open: true, code: 'ready',
  reason: `Files of 1 model that belong to the Pumas library in ${OWNER}`, dismissed: false,
};

const damaged: FoundVolume = {
  found_id: 'damaged', label: 'Stick', root: '/media/stick', can_open: false, code: 'marker_damaged',
  reason: '/media/stick/.pumas-volume/volume.json is not a marker Pumas writes', dismissed: false,
};

const contents: FoundVolumeContents = {
  volume: placed,
  models: [{
    model_id: 'llm/acme/tiny', name: 'tiny', payload_bytes: 3 * 1024 ** 3,
    files: [
      { path: 'tiny.gguf', size_bytes: 3 * 1024 ** 3, state: 'present' },
      { path: 'vae/part.safetensors', size_bytes: 2048, state: 'missing' },
    ],
  }],
  left_out: [{ name: 'notes', code: 'marker_damaged', reason: 'it is not a folder Pumas makes' }],
};

type Search = Partial<LibraryVolumesReport['found_search']>;

function respond(found: FoundVolume[], search: Search = {}, rest: Partial<LibraryVolumesReport> = {}) {
  listLibraryVolumes.mockResolvedValue({
    success: true,
    report: {
      contract_version: 1, volumes: [], placements: [], moves: [], issues: [], found,
      found_search: { state: 'finished', drives: 2, not_checked: [], ...search },
      ...rest,
    } satisfies LibraryVolumesReport,
  });
}

beforeEach(() => {
  resetLibraryVolumesStoreForTests();
  vi.clearAllMocks();
});

afterEach(() => {
  vi.useRealTimers();
});

describe('found drives', () => {
  it('shows nothing when this Pumas does not search', async () => {
    respond([], { state: 'off' });
    render(<LibraryVolumesPanel />);
    await screen.findByRole('list', { name: 'Library volumes' });
    expect(screen.queryByText('Found drives')).toBeNull();
  });

  it('offers a drive, says why another cannot be opened, and never offers to add one', async () => {
    respond([placed, damaged]);
    render(<LibraryVolumesPanel />);
    const list = await screen.findByRole('list', { name: 'Found drives' });
    expect(within(list).getByText(placed.reason)).toBeInTheDocument();
    expect(within(list).getByText(`Can't be opened: ${damaged.reason}`)).toBeInTheDocument();
    expect(within(list).queryByRole('button', { name: 'Look inside Stick' })).toBeNull();
    const names = within(list).getAllByRole('button').map((button) => button.getAttribute('aria-label'));
    expect(names).toEqual(['Look inside Old drive', 'Dismiss Old drive', 'Dismiss Stick']);
  });

  it('lists what is inside, with sizes, states, the owner and what was left out', async () => {
    respond([placed]);
    openFoundLibraryVolume.mockResolvedValue({ success: true, result: { outcome: 'opened', contents } });
    render(<LibraryVolumesPanel />);
    fireEvent.click(await screen.findByRole('button', { name: 'Look inside Old drive' }));
    const models = await screen.findByRole('list', { name: 'Models on Old drive' });
    expect(openFoundLibraryVolume).toHaveBeenCalledWith('placed');
    expect(within(models).getByText('llm/acme/tiny')).toBeInTheDocument();
    expect(within(models).getByText('2 files, 3.00 GB')).toBeInTheDocument();
    expect(within(models).getByText('missing')).toBeInTheDocument();
    expect(screen.getByText(/nothing on this drive is changed/)).toHaveTextContent(OWNER);
    expect(screen.getByRole('list', { name: 'Left out of Old drive' })).toHaveTextContent(
      'notes: it is not a folder Pumas makes'
    );
    fireEvent.click(screen.getByRole('button', { name: 'Close Old drive' }));
    expect(screen.queryByRole('list', { name: 'Models on Old drive' })).toBeNull();
  });

  it('shows the reason when a drive is refused after all', async () => {
    respond([placed]);
    const reason = 'this drive is not there any more. Look for drives again';
    openFoundLibraryVolume.mockResolvedValue({
      success: false, result: { outcome: 'refused', code: 'not_found', reason },
    });
    render(<LibraryVolumesPanel />);
    fireEvent.click(await screen.findByRole('button', { name: 'Look inside Old drive' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(reason);
  });

  it('puts a dismissed offer away, and brings it back on request', async () => {
    respond([placed]);
    dismissFoundLibraryVolume.mockImplementation(async (_id: string, dismissed: boolean) => {
      respond([{ ...placed, dismissed }]);
      return { success: true, result: { outcome: 'recorded', volume: { ...placed, dismissed } } };
    });
    render(<LibraryVolumesPanel />);
    fireEvent.click(await screen.findByRole('button', { name: 'Dismiss Old drive' }));
    await waitFor(() => expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull());
    expect(dismissFoundLibraryVolume).toHaveBeenLastCalledWith('placed', true);

    fireEvent.click(screen.getByRole('button', { name: 'Show dismissed (1)' }));
    fireEvent.click(screen.getByRole('button', { name: 'Show Old drive again' }));
    await screen.findByRole('list', { name: 'Found drives' });
    expect(dismissFoundLibraryVolume).toHaveBeenLastCalledWith('placed', false);
  });

  it('looks for drives on request and names the ones it could not check', async () => {
    respond([]);
    findLibraryVolumes.mockImplementation(async () => {
      respond([placed], {
        not_checked: [{ root: '/media/slow', code: 'timed_out', reason: '/media/slow does not answer' }],
      });
    });
    render(<LibraryVolumesPanel />);
    expect(await screen.findByText('No other library drives found.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Look for drives' }));
    await screen.findByRole('list', { name: 'Found drives' });
    expect(findLibraryVolumes).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('list', { name: 'Drives not checked' })).toHaveTextContent('/media/slow does not answer');
  });

  it('notices a drive that is connected while the panel is open, and stops asking when it closes', async () => {
    vi.useFakeTimers();
    respond([]);
    const { unmount } = render(<LibraryVolumesPanel />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull();
    respond([placed]);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(screen.getByRole('list', { name: 'Found drives' })).toBeInTheDocument();
    unmount();
    const calls = listLibraryVolumes.mock.calls.length;
    await vi.advanceTimersByTimeAsync(20_000);
    expect(listLibraryVolumes).toHaveBeenCalledTimes(calls);
  });

  it('says quietly that the main drive could not be marked', async () => {
    const reason = 'Pumas may not write at the top of /: Permission denied';
    respond([], {}, { main_drive_marker: { state: 'not_writable', drive: '/', reason } });
    render(<LibraryVolumesPanel />);
    expect(await screen.findByText(new RegExp(reason))).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
