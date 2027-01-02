import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LibraryVolumesReport } from '../hooks/useLibraryVolumes';

const {
  listLibraryVolumes,
  moveModelToVolume,
  cancelModelMove,
  registerLibraryVolume,
  unregisterLibraryVolume,
  chooseLibraryVolumeRecords,
  forgetLibraryVolume,
  checkUnfinishedChange,
} = vi.hoisted(() => ({
  listLibraryVolumes: vi.fn(),
  moveModelToVolume: vi.fn(),
  cancelModelMove: vi.fn(),
  registerLibraryVolume: vi.fn(),
  unregisterLibraryVolume: vi.fn(),
  chooseLibraryVolumeRecords: vi.fn(),
  forgetLibraryVolume: vi.fn(),
  checkUnfinishedChange: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: {
    listLibraryVolumes,
    moveModelToVolume,
    cancelModelMove,
    registerLibraryVolume,
    unregisterLibraryVolume,
    chooseLibraryVolumeRecords,
    forgetLibraryVolume,
    checkUnfinishedChange,
  },
}));

vi.mock('./ModelMetadataModal', () => ({ ModelMetadataModal: () => null }));

const {
  modelLocation,
  offlineHeadline,
  offlineState,
  resetLibraryVolumesStoreForTests,
} = await import('../hooks/useLibraryVolumes');
const { ModelStorageControl } = await import('./ModelStorageControl');
const { LibraryVolumesPanel } = await import('./LibraryVolumesPanel');
const { LocalModelsList } = await import('./LocalModelsList');

const SECOND = '6a1f9a7e-1c1e-4c39-9d3f-1b1e2c3d4e5f';
const MODEL = 'llm/llama/test-model';
const UNPLUGGED = '/media/second-drive is not there; the drive may be unplugged or unmounted';

function report(overrides: Partial<LibraryVolumesReport> = {}): LibraryVolumesReport {
  return {
    contract_version: 1,
    volumes: [
      {
        volume_id: 'primary', kind: 'primary', label: 'Main volume', root: '/library', state: 'online',
        total_bytes: 3e12, available_bytes: 5e10, model_count: 3, payload_bytes: 0,
      },
      {
        volume_id: SECOND, kind: 'additional', label: 'Second drive', root: '/media/second-drive',
        state: 'online', total_bytes: 2.6e11, available_bytes: 2e11, model_count: 0, payload_bytes: 0,
      },
    ],
    placements: [],
    moves: [],
    issues: [],
    found: [],
    found_search: { state: 'off', drives: 0, not_checked: [] },
    ...overrides,
  };
}

const offlineSecond = (base: LibraryVolumesReport): LibraryVolumesReport => ({
  ...base,
  volumes: base.volumes.map((volume) => volume.volume_id === SECOND
    ? {
      ...volume, state: 'offline', offline_code: 'root_missing', offline_category: 'not_connected',
      offline_reason: UNPLUGGED,
      total_bytes: undefined, available_bytes: undefined,
    }
    : volume),
  placements: [{
    model_id: MODEL, volume_id: SECOND, state: 'offline', reason: UNPLUGGED,
    placed_files: 1, payload_bytes: 1024 ** 3,
  }],
});

const THIRD = '0b5c3d1e-2f4a-4b6c-8d9e-0f1a2b3c4d5e';
const STOPPED = 'the move stopped part way and will finish when its volume is back: Second drive is offline';

const withThirdDrive = (base: LibraryVolumesReport): LibraryVolumesReport => ({
  ...base,
  volumes: [...base.volumes, {
    volume_id: THIRD, kind: 'additional', label: 'Third drive', root: '/media/third-drive',
    state: 'online', total_bytes: 1e12, available_bytes: 9e11, model_count: 0, payload_bytes: 0,
  }],
});

const interrupted = (): LibraryVolumesReport => report({
  placements: [{
    model_id: MODEL, volume_id: SECOND, state: 'interrupted', reason: STOPPED,
    placed_files: 1, payload_bytes: 100,
  }],
  moves: [{
    move_id: 'm1', model_id: MODEL, volume_id: SECOND, direction: 'to_volume', phase: 'interrupted',
    bytes_total: 100, bytes_done: 100, reason: STOPPED, started_at: '2026-12-12T10:00:00Z',
  }],
});

const moving = (percent: number): LibraryVolumesReport => report({
  moves: [{
    move_id: 'm1', model_id: MODEL, volume_id: SECOND, direction: 'to_volume', phase: 'copying',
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
  it('keeps what a move that stopped before its first link refuses', () => {
    const refused = { code: 'move_in_progress' as const, reason: STOPPED };
    const stopped = { ...interrupted(), placements: [{
      model_id: MODEL, volume_id: 'primary', state: 'interrupted' as const, reason: STOPPED,
      placed_files: 0, payload_bytes: 0, changes_refused: refused, deletion_refused: refused,
    }] };
    expect(modelLocation(stopped, MODEL)).toMatchObject({
      state: 'interrupted', changesRefused: refused, deletionRefused: true,
    });
  });

  it('projects the backend report without deciding anything itself', () => {
    expect(modelLocation(report(), MODEL)).toBeNull();
    expect(modelLocation(null, MODEL)).toBeNull();
    expect(modelLocation(moving(42), MODEL)).toMatchObject({
      state: 'moving',
      volumeLabel: 'Second drive',
      move: { direction: 'to_volume', percent: 42, targetLabel: 'Second drive' },
    });
    const offline = modelLocation(offlineSecond(report()), MODEL);
    expect(offline).toMatchObject({ state: 'offline', volumeLabel: 'Second drive', offlineCategory: 'not_connected' });
    expect(offline?.reason).toContain('unplugged');
  });

  it('names the primary volume as the target of a move to it', () => {
    const toPrimary = moving(30);
    toPrimary.moves = toPrimary.moves.map((status) => ({ ...status, direction: 'to_primary' }));
    expect(modelLocation(toPrimary, MODEL)?.move).toMatchObject({ targetLabel: 'Main volume' });
  });
});

describe('offlineHeadline', () => {
  it('words the category the backend sends', () => {
    expect(offlineHeadline('Second drive', 'not_connected')).toBe("Offline: Second drive isn't connected");
    expect(offlineHeadline('Second drive', 'unusable')).toBe("Offline: Second drive can't be used right now");
    // An older backend sends no category: the drive reads as not connected.
    expect(offlineHeadline('Second drive', undefined)).toBe("Offline: Second drive isn't connected");
  });
});

describe('offlineState', () => {
  it('words the category the backend sends', () => {
    expect(offlineState('not_connected')).toBe('Offline: not connected');
    expect(offlineState('unusable')).toBe("Offline: can't be used right now");
  });
});

describe('ModelStorageControl', () => {
  it('moves a model to an online volume and shows a refusal with its reason', async () => {
    respond(report());
    moveModelToVolume.mockResolvedValue({
      success: false,
      result: {
        outcome: 'refused',
        code: 'insufficient_space',
        reason: 'Second drive has 1.0 GB free, and 2.0 GB is needed',
      },
    });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    const move = await screen.findByRole('button', { name: 'Move to Second drive' });
    expect(screen.getByText('Stored on Main volume')).toBeVisible();
    fireEvent.click(move);
    await waitFor(() => expect(moveModelToVolume).toHaveBeenCalledWith(MODEL, SECOND));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Not moved: Second drive has 1.0 GB free, and 2.0 GB is needed',
    );
  });

  it('shows a model whose volume is unplugged offline with the reason and cannot move it', async () => {
    respond(offlineSecond(report()));
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByText("Offline: Second drive isn't connected")).toBeVisible();
    expect(screen.getByText(/unplugged or unmounted/)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Move to Main volume' })).toBeDisabled();
  });

  it('offers moves only to volumes that are online', async () => {
    respond({ ...offlineSecond(report()), placements: [] });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByText('No other library volume is connected.')).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Move to/ })).toBeNull();
  });

  it('offers every other online volume and shows the backend refusing a move between two of them', async () => {
    respond(withThirdDrive(report({ placements: [{
      model_id: MODEL, volume_id: SECOND, state: 'online', placed_files: 1, payload_bytes: 100,
    }] })));
    moveModelToVolume.mockResolvedValue({
      success: false,
      result: {
        outcome: 'refused',
        code: 'split_placement',
        reason: `${MODEL} already has files on another volume; move it to Main volume first`,
      },
    });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByText('Stored on Second drive')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Move to Main volume' })).toBeEnabled();
    expect(screen.queryByRole('button', { name: 'Move to Second drive' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Move to Third drive' }));
    await waitFor(() => expect(moveModelToVolume).toHaveBeenCalledWith(MODEL, THIRD));
    expect(await screen.findByRole('alert')).toHaveTextContent('move it to Main volume first');
  });

  it('offers no move while a move is stopped part way and says why', async () => {
    respond(interrupted());
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByText('A move to or from Second drive stopped part way')).toBeVisible();
    expect(screen.getByText(/will finish when its volume is back/)).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Move to/ })).toBeNull();
  });

  it('offers to check a change that did not finish and says what was found', async () => {
    const reason = `An earlier change of ${MODEL} did not finish`;
    const held = report({ unfinished_changes: [{ model_id: MODEL, reason }] });
    respond(held);
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);
    expect(await screen.findByText(`${reason}.`)).toBeVisible();

    checkUnfinishedChange.mockResolvedValueOnce({
      success: false,
      result: { outcome: 'kept', reason: 'model.gguf is missing' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Check and release' }));
    expect(await screen.findByText('Nothing was changed. model.gguf is missing.')).toBeVisible();
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Check and release' })).toHaveAttribute('aria-disabled', 'false'),
    );

    checkUnfinishedChange.mockResolvedValueOnce({
      success: true,
      result: { outcome: 'released', model_ids: [MODEL], found: `${MODEL} is whole` },
    });
    respond(report());
    fireEvent.click(screen.getByRole('button', { name: 'Check and release' }));
    expect(
      await screen.findByText(`${MODEL} is whole. Test Model can be moved and deleted again.`),
    ).toBeVisible();
    expect(checkUnfinishedChange).toHaveBeenLastCalledWith(MODEL);
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Check and release' })).toBeNull());
  });

  it('shows no check for a model without an unfinished change', async () => {
    respond(report({ unfinished_changes: [{ model_id: 'llm/other/model', reason: 'held' }] }));
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);
    expect(await screen.findByText('Stored on Main volume')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Check and release' })).toBeNull();
  });

  it('shows move progress and can cancel while copying', async () => {
    respond(moving(42));
    cancelModelMove.mockResolvedValue({ success: true, result: { outcome: 'accepted', status: {} } });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    const bar = await screen.findByRole('progressbar', { name: 'Moving Test Model' });
    expect(bar).toHaveAttribute('aria-valuenow', '42');
    expect(screen.getByText('Moving to Second drive')).toBeVisible();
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
        model_id: MODEL, volume_id: SECOND, state: 'online', placed_files: 1, payload_bytes: 100,
      }] }) });
    render(<ModelStorageControl modelId={MODEL} modelName="Test Model" />);

    expect(await screen.findByRole('progressbar', { name: 'Moving Test Model' })).toHaveAttribute('aria-valuenow', '10');
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(screen.getByRole('progressbar', { name: 'Moving Test Model' })).toHaveAttribute('aria-valuenow', '60');
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(await screen.findByText('Stored on Second drive')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Move to Main volume' })).toBeEnabled();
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

  it('does not mark a usable model by the volume its files are on', async () => {
    respond(report({ placements: [{
      model_id: MODEL, volume_id: SECOND, state: 'online', placed_files: 1, payload_bytes: 1,
    }] }));
    renderList();
    expect(await screen.findByText('Test Model')).toBeInTheDocument();
    await waitFor(() => expect(listLibraryVolumes).toHaveBeenCalled());
    await act(async () => { await Promise.resolve(); });
    expect(screen.queryByLabelText(/Second drive/)).toBeNull();
    expect(screen.queryByText(/Second drive/)).toBeNull();
  });

  it('marks an offline model with the reason', async () => {
    respond(offlineSecond(report()));
    renderList();
    expect(
      await screen.findByLabelText(/Offline: Second drive isn't connected\. .*unplugged or unmounted/),
    ).toBeInTheDocument();
  });

  it('marks a model whose move stopped part way with the reason', async () => {
    respond(interrupted());
    renderList();
    expect(
      await screen.findByLabelText(/^Move interrupted: Second drive\. .*will finish when its volume is back/),
    ).toBeInTheDocument();
  });

  it('shows a moving model with progress', async () => {
    respond(moving(25));
    renderList();
    expect(await screen.findByRole('progressbar', { name: 'Test Model move' })).toHaveAttribute(
      'aria-valuetext', 'Moving to Second drive, 25%',
    );
  });
});

describe('LibraryVolumesPanel', () => {
  it('lists volumes with their state and registers a new one, showing refusals', async () => {
    respond(offlineSecond(report()));
    registerLibraryVolume.mockResolvedValue({
      success: false,
      result: { outcome: 'refused', code: 'same_volume_as_primary', reason: '/home/me/x is on the same filesystem as the library' },
    });
    render(<LibraryVolumesPanel isShown />);

    expect(await screen.findByRole('heading', { name: 'Library volumes' })).toBeVisible();
    expect(screen.getByText('Second drive')).toBeVisible();
    expect(screen.getByText("lists every model of the library")).toBeVisible();
    expect(screen.getByText(/^Offline: not connected/)).toHaveTextContent(/unplugged or unmounted/);
    expect(screen.queryByRole('button', { name: 'Remove Main volume' })).toBeNull();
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
        reason: '/media/me/second-drive belongs to the library at /old/library, which cannot be checked',
      },
    });
    render(<LibraryVolumesPanel isShown />);

    fireEvent.change(await screen.findByLabelText('Folder on another drive'), {
      target: { value: '/media/me/second-drive' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Add volume' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('cannot be checked');
    registerLibraryVolume.mockResolvedValueOnce({
      success: true,
      result: { outcome: 'registered', volume: report().volumes[0] },
    });
    fireEvent.click(screen.getByRole('button', { name: /take the volume over/ }));
    await waitFor(() =>
      expect(registerLibraryVolume).toHaveBeenLastCalledWith('/media/me/second-drive', null, true)
    );
  });

  it('removes an unused volume and explains a refusal for one in use', async () => {
    respond(report());
    unregisterLibraryVolume.mockResolvedValue({
      success: false,
      result: {
        outcome: 'refused',
        code: 'volume_in_use',
        reason: 'Second drive holds files of 1 model(s); move them to Main volume, or delete them, first',
      },
    });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Remove Second drive' }));
    await waitFor(() => expect(unregisterLibraryVolume).toHaveBeenCalledWith(SECOND));
    expect(await screen.findByRole('alert')).toHaveTextContent('move them to Main volume');
  });

  it('lists what the backend reports for a person to act on', async () => {
    respond(report({
      issues: [
        {
          code: 'cleanup_pending', volume_id: SECOND, model_id: MODEL,
          reason: 'leftover files of llm/llama/test-model on Second drive are removed when that volume is connected',
        },
        {
          code: 'unreferenced_payload', volume_id: SECOND, bytes: 2 * 1024 ** 3,
          path: '/media/second-drive/.pumas-volume/payloads/p1',
          reason: 'model files on Second drive that no link in this library points to',
        },
      ],
    }));
    render(<LibraryVolumesPanel isShown />);
    const notes = await screen.findByRole('list', { name: 'Library volume notes' });
    expect(notes).toHaveTextContent('removed when that volume is connected');
    expect(notes).toHaveTextContent('no link in this library points to');
    expect(notes).toHaveTextContent('/media/second-drive/.pumas-volume/payloads/p1');
  });

  const second = (more: Partial<LibraryVolumesReport['volumes'][number]>) => {
    const base = report();
    return { ...base, volumes: base.volumes.map((volume) => (volume.volume_id === SECOND ? { ...volume, ...more } : volume)) };
  };

  it('shows models of an earlier release being completed, and why some wait', async () => {
    respond(second({ completing: { completed: 3, remaining: 8, current: MODEL, held_back: [] } }));
    const { unmount } = render(<LibraryVolumesPanel isShown />);
    expect(await screen.findByText(/3 of 11 done, now llm\/llama\/test-model/)).toBeInTheDocument();
    unmount();

    resetLibraryVolumesStoreForTests();
    respond(second({
      completing: {
        completed: 10, remaining: 1,
        held_back: [{ model_id: MODEL, code: 'insufficient_space', reason: 'Second drive has no room for it' }],
      },
    }));
    render(<LibraryVolumesPanel isShown />);
    expect(await screen.findByText(/10 models on this drive now have their details there too/)).toHaveTextContent(
      '1 model still keeps its details only in the library. Pumas tries again by itself.'
    );
    expect(screen.getByRole('list', { name: 'Models on Second drive that wait' })).toHaveTextContent(
      `${MODEL}: Second drive has no room for it`
    );
  });

  it('says why nothing can be changed, and offers the choice only when the records went apart', async () => {
    respond(second({ changes_refused: { code: 'not_writable', reason: 'Second drive is read-only' } }));
    const { unmount } = render(<LibraryVolumesPanel isShown />);
    expect(await screen.findByText(/can't be changed now: Second drive is read-only/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /details/ })).toBeNull();
    unmount();

    resetLibraryVolumesStoreForTests();
    respond(second({ changes_refused: { code: 'records_diverged', reason: 'Second drive holds other records' } }));
    chooseLibraryVolumeRecords.mockResolvedValueOnce({
      success: false,
      result: { outcome: 'refused', code: 'volume_offline', reason: 'Second drive is not available' },
    });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Keep the details on Second drive' }));
    // It cannot be taken back, so it says first what it does.
    expect(await screen.findByRole('alertdialog')).toHaveTextContent(/Changes made since that copy of the drive are lost/);
    expect(chooseLibraryVolumeRecords).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Keep these' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Second drive is not available');
    expect(chooseLibraryVolumeRecords).toHaveBeenLastCalledWith(SECOND, 'volume');
    chooseLibraryVolumeRecords.mockResolvedValueOnce({ success: true, result: { outcome: 'chosen' } });
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
    fireEvent.click(screen.getByRole('button', { name: "Keep this library's details" }));
    expect(await screen.findByRole('alertdialog')).toHaveTextContent(/listed again under their old names/);
    fireEvent.click(screen.getByRole('button', { name: 'Keep these' }));
    await waitFor(() => expect(chooseLibraryVolumeRecords).toHaveBeenLastCalledWith(SECOND, 'library'));
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
  });
});

describe('forgetting a drive', () => {
  const question = (removed: string[], confirmation: string) => ({
    success: false,
    result: {
      outcome: 'needs_confirmation', volume_id: SECOND, confirmation,
      warning: 'Forget Second drive only when its drive will not come back.',
      removed, kept: [{ model_id: 'llm/llama/split', reason: '1 of its model files are on Main volume' }],
    },
  });

  it('is offered for a drive that is not connected, and asks first', async () => {
    respond(report());
    const { unmount } = render(<LibraryVolumesPanel isShown />);
    expect(await screen.findByRole('button', { name: 'Remove Second drive' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Forget Second drive' })).toBeNull();
    unmount();

    resetLibraryVolumesStoreForTests();
    respond(offlineSecond(report()));
    forgetLibraryVolume.mockResolvedValueOnce(question([MODEL], 'first'));
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Forget Second drive' }));
    const dialog = await screen.findByRole('alertdialog');
    expect(dialog).toHaveTextContent('only when its drive will not come back');
    expect(screen.getByRole('list', { name: 'Leave the library' })).toHaveTextContent(MODEL);
    expect(screen.getByRole('list', { name: 'Stay' })).toHaveTextContent('llm/llama/split: 1 of its model files');
    expect(forgetLibraryVolume).toHaveBeenLastCalledWith(SECOND, undefined);
    fireEvent.click(screen.getByRole('button', { name: 'Keep it' }));
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
    expect(forgetLibraryVolume).toHaveBeenCalledTimes(1);
  });

  it('asks again when what goes has changed, and says why it is refused', async () => {
    respond(offlineSecond(report()));
    forgetLibraryVolume
      .mockResolvedValueOnce(question([MODEL], 'first'))
      .mockResolvedValueOnce(question([MODEL, 'llm/llama/second'], 'second'))
      .mockResolvedValueOnce({
        success: false,
        result: { outcome: 'refused', code: 'volume_connected', reason: 'Second drive is connected.' },
      });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Forget Second drive' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Forget this drive' }));
    expect(await screen.findByText('llm/llama/second')).toBeInTheDocument();
    expect(forgetLibraryVolume).toHaveBeenLastCalledWith(SECOND, 'first');
    await waitFor(() => expect(screen.getByRole('button', { name: 'Forget this drive' })).toBeEnabled());
    fireEvent.click(screen.getByRole('button', { name: 'Forget this drive' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Second drive is connected.');
    expect(forgetLibraryVolume).toHaveBeenLastCalledWith(SECOND, 'second');
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull());
  });

  it('says where the details and files are when the drive is gone from the list', async () => {
    respond(offlineSecond(report()));
    forgetLibraryVolume
      .mockResolvedValueOnce(question([MODEL], 'first'))
      .mockImplementationOnce(() => {
        const left = report();
        respond({ ...left, volumes: left.volumes.slice(0, 1) });
        return Promise.resolve({
          success: true,
          result: {
            outcome: 'forgotten', volume_id: SECOND, removed: [MODEL],
            kept: [{ model_id: 'llm/llama/split', reason: 'Pumas keeps its files in /library/llm/llama/split' }],
            saved_to: '/library/.pumas-volumes/forgotten/one',
          },
        });
      });
    render(<LibraryVolumesPanel isShown />);
    fireEvent.click(await screen.findByRole('button', { name: 'Forget Second drive' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Forget this drive' }));
    const status = screen.getByRole('status', { name: 'Forgotten drive' });
    await waitFor(() => expect(status).toHaveFocus());
    expect(status).toHaveTextContent('details of the models that left the library are saved in /library/.pumas-volumes/forgotten/one');
    expect(status).toHaveTextContent('llm/llama/split stays: Pumas keeps its files in /library/llm/llama/split');
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Forget Second drive' })).toBeNull());
    expect(status).toHaveFocus();
  });
});

describe('the details of a model on a volume', () => {
  it('says when they cannot be changed', async () => {
    const away = { code: 'volume_offline' as const, reason: 'Second drive is not available' };
    const readOnly = { code: 'not_writable' as const, reason: 'Second drive is read-only' };
    const placed = { model_id: MODEL, volume_id: SECOND, placed_files: 1, payload_bytes: 100 };
    const shown = async (placement: Partial<LibraryVolumesReport['placements'][number]>, text: RegExp) => {
      resetLibraryVolumesStoreForTests();
      respond(report({ placements: [{ ...placed, state: 'offline', ...placement }] }));
      const { unmount } = render(<ModelStorageControl modelId={MODEL} modelName="Test" />);
      expect(await screen.findByText(text)).toBeInTheDocument();
      unmount();
    };
    await shown({ changes_refused: away, deletion_refused: away }, /can't be deleted, until Second drive is back/);
    // Moved by v0.9.0: it can still be deleted.
    await shown({ changes_refused: away }, /can't be changed until Second drive is back/);
    // Its files are on the main drive: that one is not away.
    await shown(
      { volume_id: 'primary', state: 'online', changes_refused: away, deletion_refused: away },
      /can't be deleted, now: Second drive is not available/,
    );
    await shown({ state: 'online', changes_refused: readOnly }, /can't be changed now: Second drive is read-only/);
    // A file is missing, and the drive is there.
    resetLibraryVolumesStoreForTests();
    respond(report({ placements: [{ ...placed, state: 'offline', reason: '1 of its files are missing from the volume' }] }));
    render(<ModelStorageControl modelId={MODEL} modelName="Test" />);
    expect(await screen.findByText(/files are missing/)).toBeInTheDocument();
    expect(screen.queryByText(/can't be/)).toBeNull();
  });
});
