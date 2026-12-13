import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LibraryVolumesReport } from '../hooks/useLibraryVolumes';

const {
  listLibraryVolumes,
  moveModelToVolume,
  cancelModelMove,
  registerLibraryVolume,
  unregisterLibraryVolume,
} = vi.hoisted(() => ({
  listLibraryVolumes: vi.fn(),
  moveModelToVolume: vi.fn(),
  cancelModelMove: vi.fn(),
  registerLibraryVolume: vi.fn(),
  unregisterLibraryVolume: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: {
    listLibraryVolumes,
    moveModelToVolume,
    cancelModelMove,
    registerLibraryVolume,
    unregisterLibraryVolume,
  },
}));

vi.mock('./ModelMetadataModal', () => ({ ModelMetadataModal: () => null }));

const {
  modelLocation,
  resetLibraryVolumesStoreForTests,
} = await import('../hooks/useLibraryVolumes');
const { ModelStorageControl } = await import('./ModelStorageControl');
const { LibraryVolumesPanel } = await import('./LibraryVolumesPanel');
const { LocalModelsList } = await import('./LocalModelsList');

const ARCHIVE = '6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f';
const MODEL = 'llm/llama/test-model';

function report(overrides: Partial<LibraryVolumesReport> = {}): LibraryVolumesReport {
  return {
    contract_version: 1,
    volumes: [
      {
        volume_id: 'primary', kind: 'primary', label: 'Library', root: '/library', state: 'online',
        total_bytes: 3e12, available_bytes: 5e10, model_count: 3, payload_bytes: 0,
      },
      {
        volume_id: ARCHIVE, kind: 'archive', label: 'Archive', root: '/media/archive', state: 'online',
        total_bytes: 2.6e11, available_bytes: 2e11, model_count: 0, payload_bytes: 0,
      },
    ],
    placements: [],
    moves: [],
    issues: [],
    ...overrides,
  };
}

const offlineArchive = (base: LibraryVolumesReport): LibraryVolumesReport => ({
  ...base,
  volumes: base.volumes.map((volume) => volume.volume_id === ARCHIVE
    ? {
      ...volume, state: 'offline', offline_code: 'root_missing',
      offline_reason: '/media/archive is not there; the drive may be unplugged or unmounted',
      total_bytes: undefined, available_bytes: undefined,
    }
    : volume),
  placements: [{
    model_id: MODEL, volume_id: ARCHIVE, state: 'offline',
    reason: '/media/archive is not there; the drive may be unplugged or unmounted',
    placed_files: 1, payload_bytes: 1024 ** 3,
  }],
});

const moving = (percent: number): LibraryVolumesReport => report({
  moves: [{
    move_id: 'm1', model_id: MODEL, volume_id: ARCHIVE, direction: 'to_volume', phase: 'copying',
    bytes_total: 100, bytes_done: percent, started_at: '2026-12-12T10:00:00Z',
  }],
});

function respond(value: LibraryVolumesReport) {
  listLibraryVolumes.mockResolvedValue({ success: true, report: value });
}

beforeEach(() => {
  resetLibraryVolumesStoreForTests();
  vi.clearAllMocks();
});

afterEach(() => {
  vi.useRealTimers();
});

describe('modelLocation', () => {
  it('projects the backend report without deciding anything itself', () => {
    expect(modelLocation(report(), MODEL)).toBeNull();
    expect(modelLocation(null, MODEL)).toBeNull();
    expect(modelLocation(moving(42), MODEL)).toMatchObject({
      state: 'moving', volumeLabel: 'Archive', move: { direction: 'to_volume', percent: 42 },
    });
    const offline = modelLocation(offlineArchive(report()), MODEL);
    expect(offline).toMatchObject({ state: 'offline', volumeLabel: 'Archive' });
    expect(offline?.reason).toContain('unplugged');
  });
});

describe('ModelStorageControl', () => {
  it('moves a library model to an online volume and shows a refusal with its reason', async () => {
    respond(report());
    moveModelToVolume.mockResolvedValue({
      success: false,
      result: { outcome: 'refused', code: 'insufficient_space', reason: 'Archive has 1.0 GB free; the move needs 2.0 GB' },
    });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    const move = await screen.findByRole('button', { name: 'Move to Archive' });
    expect(screen.getByText('In the library')).toBeVisible();
    fireEvent.click(move);
    await waitFor(() => expect(moveModelToVolume).toHaveBeenCalledWith(MODEL, ARCHIVE));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Not moved: Archive has 1.0 GB free; the move needs 2.0 GB',
    );
  });

  it('shows an archived model offline with the reason and cannot move it back', async () => {
    respond(offlineArchive(report()));
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByText('On Archive, which is offline')).toBeVisible();
    expect(screen.getByText(/unplugged or unmounted/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Move back to the library' })).toBeDisabled();
  });

  it('shows move progress and can cancel while copying', async () => {
    respond(moving(42));
    cancelModelMove.mockResolvedValue({ success: true, result: { outcome: 'accepted', status: {} } });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    const bar = await screen.findByRole('progressbar', { name: 'Moving Test Model' });
    expect(bar).toHaveAttribute('aria-valuenow', '42');
    fireEvent.click(screen.getByRole('button', { name: 'Cancel move' }));
    await waitFor(() => expect(cancelModelMove).toHaveBeenCalledWith(MODEL));
  });

  it('says why a verified move waits to switch', async () => {
    const waiting = moving(100);
    respond({
      ...waiting,
      moves: waiting.moves.map((status) => ({
        ...status,
        phase: 'verifying',
        reason: 'the copy is verified; waiting for the library to be free',
      })),
    });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);
    expect(await screen.findByText(/waiting for the library to be free/)).toBeVisible();
  });

  it('reads the report again while a move runs, then stops', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    listLibraryVolumes
      .mockResolvedValueOnce({ success: true, report: moving(10) })
      .mockResolvedValueOnce({ success: true, report: moving(60) })
      .mockResolvedValue({ success: true, report: report({ placements: [{
        model_id: MODEL, volume_id: ARCHIVE, state: 'online', placed_files: 1, payload_bytes: 100,
      }] }) });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByRole('progressbar', { name: 'Moving Test Model' })).toHaveAttribute('aria-valuenow', '10');
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(screen.getByRole('progressbar', { name: 'Moving Test Model' })).toHaveAttribute('aria-valuenow', '60');
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(await screen.findByText('On Archive')).toBeVisible();
    const calls = listLibraryVolumes.mock.calls.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(listLibraryVolumes.mock.calls.length).toBe(calls);
  });
});

describe('library rows', () => {
  const groups = [{ category: 'llm', models: [{
    id: MODEL, name: 'Test Model', category: 'llm', format: 'gguf', size: 1024 ** 3, primaryFormat: 'gguf',
  }] }];
  const renderList = () => render(<LocalModelsList
    modelGroups={groups as never}
    starredModels={new Set()} excludedModels={new Set()} selectedAppId={null}
    totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
    onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()} onOpenRelatedUrl={vi.fn()}
  />);

  it('marks an archived model with its volume', async () => {
    respond(report({ placements: [{
      model_id: MODEL, volume_id: ARCHIVE, state: 'online', placed_files: 1, payload_bytes: 1,
    }] }));
    renderList();
    expect(await screen.findByLabelText('Stored on Archive')).toBeInTheDocument();
  });

  it('marks an offline model with the reason', async () => {
    respond(offlineArchive(report()));
    renderList();
    expect(await screen.findByLabelText(/Offline: Archive\. .*unplugged or unmounted/)).toBeInTheDocument();
  });

  it('shows a moving model with progress', async () => {
    respond(moving(25));
    renderList();
    expect(await screen.findByRole('progressbar', { name: 'Test Model move' })).toHaveAttribute(
      'aria-valuetext', 'Moving to Archive, 25%',
    );
  });
});

describe('LibraryVolumesPanel', () => {
  it('lists volumes with their state and registers a new one, showing refusals', async () => {
    respond(offlineArchive(report()));
    registerLibraryVolume.mockResolvedValue({
      success: false,
      result: { outcome: 'refused', code: 'same_volume_as_primary', reason: '/home/me/x is on the same filesystem as the library' },
    });
    render(<LibraryVolumesPanel />);

    expect(await screen.findByText('Archive')).toBeVisible();
    expect(screen.getByText(/Offline: .*unplugged or unmounted/)).toBeVisible();
    fireEvent.change(screen.getByLabelText('Folder on another drive'), { target: { value: '/home/me/x' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add volume' }));
    await waitFor(() => expect(registerLibraryVolume).toHaveBeenCalledWith('/home/me/x', null, false));
    expect(await screen.findByRole('alert')).toHaveTextContent('same filesystem');
    expect(screen.queryByRole('button', { name: /take the volume over/ })).toBeNull();
  });

  it('offers a take-over only when the backend cannot check the owning library', async () => {
    respond(report());
    registerLibraryVolume.mockResolvedValueOnce({
      success: false,
      result: {
        outcome: 'refused',
        code: 'owner_unconfirmed',
        reason: '/media/me/archive belongs to the library at /old/library, which cannot be checked',
      },
    });
    render(<LibraryVolumesPanel />);

    fireEvent.change(await screen.findByLabelText('Folder on another drive'), {
      target: { value: '/media/me/archive' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Add volume' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('cannot be checked');
    registerLibraryVolume.mockResolvedValueOnce({
      success: true,
      result: { outcome: 'registered', volume: report().volumes[0] },
    });
    fireEvent.click(screen.getByRole('button', { name: /take the volume over/ }));
    await waitFor(() =>
      expect(registerLibraryVolume).toHaveBeenLastCalledWith('/media/me/archive', null, true)
    );
  });

  it('removes an unused volume and explains a refusal for one in use', async () => {
    respond(report());
    unregisterLibraryVolume.mockResolvedValue({
      success: false,
      result: { outcome: 'refused', code: 'volume_in_use', reason: 'Archive has payload of 1 model(s); move them back first' },
    });
    render(<LibraryVolumesPanel />);
    fireEvent.click(await screen.findByRole('button', { name: 'Remove Archive' }));
    await waitFor(() => expect(unregisterLibraryVolume).toHaveBeenCalledWith(ARCHIVE));
    expect(await screen.findByRole('alert')).toHaveTextContent('move them back first');
  });

  it('lists what the backend reports for a person to act on', async () => {
    respond(report({
      issues: [
        {
          code: 'cleanup_pending', volume_id: ARCHIVE, model_id: MODEL,
          reason: 'leftover archived files of llm/llama/test-model are removed when Archive is connected',
        },
        {
          code: 'unreferenced_payload', volume_id: ARCHIVE, bytes: 2 * 1024 ** 3,
          path: '/media/archive/.pumas-volume/payloads/p1',
          reason: 'archived files on Archive that no model of this library links to',
        },
      ],
    }));
    render(<LibraryVolumesPanel />);
    const notes = await screen.findByRole('list', { name: 'Library volume notes' });
    expect(notes).toHaveTextContent('removed when Archive is connected');
    expect(notes).toHaveTextContent('no model of this library links to');
    expect(notes).toHaveTextContent('/media/archive/.pumas-volume/payloads/p1');
  });
});
