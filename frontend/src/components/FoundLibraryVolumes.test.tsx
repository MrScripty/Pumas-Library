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
  model_count: 1, payload_bytes: 3 * 1024 ** 3, can_open: true, is_volume: false, code: 'ready',
  reason: `Files of 1 model that belong to the Pumas library in ${OWNER}`, dismissed: false,
};

const damaged: FoundVolume = {
  found_id: 'damaged', label: 'Stick', root: '/media/stick', can_open: false, is_volume: false, code: 'marker_damaged',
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
    render(<LibraryVolumesPanel isShown />);
    await screen.findByRole('list', { name: 'Library volumes' });
    expect(screen.queryByText('Found drives')).toBeNull();
  });

  it('offers a drive, says why another cannot be opened, and never offers to add one', async () => {
    respond([placed, damaged]);
    render(<LibraryVolumesPanel isShown />);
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
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Look inside Old drive' }));
    const models = await screen.findByRole('list', { name: 'Models on Old drive' });
    expect(openFoundLibraryVolume).toHaveBeenCalledWith('placed');
    expect(within(models).getByText('llm/acme/tiny')).toBeInTheDocument();
    expect(within(models).getByText('2 files, 3.00 GB')).toBeInTheDocument();
    expect(within(models).queryByText('missing')).toBeNull();
    fireEvent.click(within(models).getByText('llm/acme/tiny'));
    expect(await within(models).findByText('missing')).toBeInTheDocument();
    expect(screen.getByText(/nothing on this drive is changed/)).toHaveTextContent(OWNER);
    expect(screen.getByRole('list', { name: 'Left out of Old drive' })).toHaveTextContent(
      'notes: it is not a folder Pumas makes'
    );
    fireEvent.click(screen.getByRole('button', { name: 'Close Old drive' }));
    expect(screen.queryByRole('list', { name: 'Models on Old drive' })).toBeNull();
  });

  it('makes the rows of a large drive a part at a time', async () => {
    respond([placed]);
    const models = Array.from({ length: 450 }, (_, index) => ({
      model_id: `llm/acme/m${index}`, name: 'm', payload_bytes: 0, files: [],
    }));
    openFoundLibraryVolume.mockResolvedValue({
      success: true, result: { outcome: 'opened', contents: { ...contents, models } },
    });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Look inside Old drive' }));
    const list = await screen.findByRole('list', { name: 'Models on Old drive' });
    expect(screen.getByText('450 models listed')).toBeInTheDocument();
    expect(within(list).getAllByText(/llm\/acme/)).toHaveLength(200);
    fireEvent.click(within(list).getByRole('button', { name: 'Show 200 more models (250 left)' }));
    expect(within(list).getByText('llm/acme/m200').closest('summary')).toHaveFocus();
    fireEvent.click(within(list).getByRole('button', { name: 'Show 50 more models (50 left)' }));
    expect(within(list).getByText('llm/acme/m400').closest('summary')).toHaveFocus();
    expect(within(list).getAllByText(/llm\/acme/)).toHaveLength(450);
    expect(within(list).queryByRole('button', { name: /more/ })).toBeNull();
  });

  it('shows the reason when a drive is refused after all, also when the drive is gone', async () => {
    respond([placed]);
    const reason = 'this drive is not there any more. Look for drives again';
    openFoundLibraryVolume.mockImplementation(async () => {
      respond([]);
      return { success: false, result: { outcome: 'refused', code: 'not_found', reason } };
    });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Look inside Old drive' }));
    await waitFor(() => expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull());
    expect(screen.getByRole('alert')).toHaveTextContent(`Old drive: ${reason}`);
    respond([placed]);
    fireEvent.focus(window);
    await screen.findByRole('list', { name: 'Found drives' });
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
  });

  it('says that it is looking inside, keeps focus, and tells how much it found', async () => {
    respond([placed]);
    let answer: (value: unknown) => void = () => undefined;
    openFoundLibraryVolume.mockReturnValue(new Promise((resolve) => { answer = resolve; }));
    render(<LibraryVolumesPanel isShown />);
    const button = await screen.findByRole('button', { name: 'Look inside Old drive' });
    button.focus();
    fireEvent.click(button);
    fireEvent.click(button);
    expect(await screen.findByText('Looking inside…')).toHaveAttribute('role', 'status');
    expect(openFoundLibraryVolume).toHaveBeenCalledTimes(1);
    answer({ success: true, result: { outcome: 'opened', contents } });
    expect(await screen.findByText('1 model listed')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Close Old drive' })).toHaveFocus();
  });

  it('drops the reason with the drive when it was about something else', async () => {
    vi.useFakeTimers();
    respond([placed]);
    openFoundLibraryVolume.mockResolvedValue({
      success: false, result: { outcome: 'refused', code: 'in_use', reason: 'another program is changing it' },
    });
    render(<LibraryVolumesPanel isShown />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    fireEvent.click(screen.getByRole('button', { name: 'Look inside Old drive' }));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.getByRole('alert')).toHaveTextContent('another program is changing it');
    respond([]);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(screen.queryByRole('alert')).toBeNull();
    // Connected again: what was said before is not true any more.
    respond([placed]);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(screen.getByRole('list', { name: 'Found drives' })).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('leaves focus where the person went meanwhile', async () => {
    respond([placed]);
    dismissFoundLibraryVolume.mockImplementation(async () => {
      respond([{ ...placed, dismissed: true }]);
      return { success: true, result: { outcome: 'recorded', volume: { ...placed, dismissed: true } } };
    });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Dismiss Old drive' }));
    screen.getByLabelText('Folder on another drive').focus();
    await waitFor(() => expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull());
    expect(screen.getByLabelText('Folder on another drive')).toHaveFocus();
  });

  it('shows what failed when the backend does not answer an action', async () => {
    respond([placed]);
    openFoundLibraryVolume.mockRejectedValue(new Error('no answer'));
    findLibraryVolumes.mockRejectedValue(new Error('not started'));
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Look inside Old drive' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('no answer');
    fireEvent.click(screen.getByRole('button', { name: 'Look for drives' }));
    expect(await screen.findByText('not started')).toBeInTheDocument();
  });

  it('says that the list may be old when it cannot be read again', async () => {
    vi.useFakeTimers();
    respond([placed]);
    render(<LibraryVolumesPanel isShown />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    listLibraryVolumes.mockRejectedValue(new Error('no answer'));
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(screen.getByText(/this may be out of date: no answer/)).toBeInTheDocument();
    expect(screen.getByRole('list', { name: 'Found drives' })).toBeInTheDocument();
  });

  it('reads again after an action, not a report that was already on its way', async () => {
    vi.useFakeTimers();
    respond([placed]);
    render(<LibraryVolumesPanel isShown />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    // A slow check from before the click.
    const before: unknown = await listLibraryVolumes();
    let answer: (value: unknown) => void = () => undefined;
    listLibraryVolumes.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
    await act(() => vi.advanceTimersByTimeAsync(5000));
    dismissFoundLibraryVolume.mockImplementation(async () => {
      respond([{ ...placed, dismissed: true }]);
      return { success: true, result: { outcome: 'recorded', volume: { ...placed, dismissed: true } } };
    });
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss Old drive' }));
    await act(() => vi.advanceTimersByTimeAsync(0));
    answer(before);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull();
  });

  it('puts a dismissed offer away, and brings it back on request', async () => {
    respond([placed]);
    dismissFoundLibraryVolume.mockImplementation(async (_id: string, dismissed: boolean) => {
      respond([{ ...placed, dismissed }]);
      return { success: true, result: { outcome: 'recorded', volume: { ...placed, dismissed } } };
    });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Dismiss Old drive' }));
    await waitFor(() => expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull());
    expect(dismissFoundLibraryVolume).toHaveBeenLastCalledWith('placed', true);
    await waitFor(() => expect(screen.getByRole('heading', { name: 'Found drives' })).toHaveFocus());
    expect(screen.getByText('No library drives found except dismissed ones.')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Show dismissed (1)' }));
    fireEvent.click(screen.getByRole('button', { name: 'Show again: Old drive' }));
    await screen.findByRole('list', { name: 'Found drives' });
    expect(dismissFoundLibraryVolume).toHaveBeenLastCalledWith('placed', false);
  });

  it('looks for drives on request and names the ones it could not check', async () => {
    respond([]);
    findLibraryVolumes.mockImplementation(async () => {
      respond([placed], {
        not_checked: [{ root: '/media/slow', code: 'timed_out', reason: 'it does not answer' }],
      });
    });
    render(<LibraryVolumesPanel isShown />);
    expect(await screen.findByText('No other library drives found.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Look for drives' }));
    await screen.findByRole('list', { name: 'Found drives' });
    expect(findLibraryVolumes).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('list', { name: 'Drives not checked' })).toHaveTextContent(
      '/media/slow was not checked: it does not answer'
    );
    expect(screen.getByText('1 drive found.')).toBeInTheDocument();
  });

  it('notices a drive that is connected while the panel is seen, and stops asking when it is hidden or closed', async () => {
    vi.useFakeTimers();
    respond([]);
    const { rerender, unmount } = render(<LibraryVolumesPanel isShown />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByRole('list', { name: 'Found drives' })).toBeNull();
    respond([placed]);
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(screen.getByRole('list', { name: 'Found drives' })).toBeInTheDocument();
    // Back to the library: the page stays mounted, also during a search.
    respond([placed], { state: 'searching' });
    await act(() => vi.advanceTimersByTimeAsync(5000));
    rerender(<LibraryVolumesPanel isShown={false} />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    const calls = listLibraryVolumes.mock.calls.length;
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(listLibraryVolumes).toHaveBeenCalledTimes(calls);
    rerender(<LibraryVolumesPanel isShown />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(listLibraryVolumes).toHaveBeenCalledTimes(calls + 1);
    unmount();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(listLibraryVolumes).toHaveBeenCalledTimes(calls + 1);
  });

  it('does not ask while the window is minimised', async () => {
    vi.useFakeTimers();
    respond([]);
    render(<LibraryVolumesPanel isShown />);
    await act(() => vi.advanceTimersByTimeAsync(0));
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
    const calls = listLibraryVolumes.mock.calls.length;
    await act(() => vi.advanceTimersByTimeAsync(20_000));
    expect(listLibraryVolumes).toHaveBeenCalledTimes(calls);
    hidden.mockRestore();
    await act(() => vi.advanceTimersByTimeAsync(5000));
    expect(listLibraryVolumes).toHaveBeenCalledTimes(calls + 1);
  });

  it('says quietly that the main drive could not be marked', async () => {
    const reason = 'Pumas may not write at the top of /: Permission denied';
    respond([], {}, { main_drive_marker: { state: 'not_writable', drive: '/', reason } });
    render(<LibraryVolumesPanel isShown />);
    expect(await screen.findByText(new RegExp(reason))).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
