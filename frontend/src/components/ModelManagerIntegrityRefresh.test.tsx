import { useState } from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { LibraryFilter } from './calm/navigation';
import type { ModelLibraryUpdateNotification } from '../types/api';
import type { CatalogModel } from '@pumas/desktop-contract';
import type { DownloadStatus } from '../hooks/modelDownloadState';
import type { RecoveryRefusal } from '../utils/recoveryRefusals';
import { useModels } from '../hooks/useModels';
import { ModelManager } from './ModelManager';
import { writeModelLibrarySnapshot } from '../utils/modelLibrarySnapshot';
import { LauncherRootRecoveryProvider } from '../hooks/useLauncherRootRecovery';
import userEvent from '@testing-library/user-event';

const libraryScopeId = `display-v1:${'a'.repeat(64)}`;

const {
  getElectronAPIMock,
  getModelsMock,
  isApiAvailableMock,
  downloadActivities,
  resumeDownloadMock,
  pickerState,
  retryPickerMock,
  recoveryState,
} = vi.hoisted(() => ({
  getElectronAPIMock: vi.fn(),
  getModelsMock: vi.fn(),
  isApiAvailableMock: vi.fn<() => boolean>(),
  // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- widens the inferred type that later updates rely on
  downloadActivities: {} as Record<string, DownloadStatus>,
  resumeDownloadMock: vi.fn(),
  pickerState: { error: null as string | null, busy: false },
  retryPickerMock: vi.fn(),
  recoveryState: {
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- widens the inferred type that later updates rely on
    refusals: {} as Record<string, RecoveryRefusal>,
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-type-assertion -- widens the inferred type that later updates rely on
    downloadErrors: {} as Record<string, string>,
    clearRecoveryRefusal: vi.fn(),
    setDownloadErrors: vi.fn(),
  },
}));

vi.mock('../api/adapter', () => ({
  api: {
    get_conversion_setup: vi.fn(async () => ({ success: true, setup: null })),
    check_conversion_environment: vi.fn(async () => ({ success: true, ready: false })),
    list_model_conversions: vi.fn(async () => ({ success: true, conversions: [] })),
  },
  getElectronAPI: getElectronAPIMock,
  isAPIAvailable: isApiAvailableMock,
}));

vi.mock('../api/models', () => ({
  modelsAPI: {
    getModels: getModelsMock,
    scanSharedStorage: vi.fn(),
  },
}));

vi.mock('../api/import', () => ({
  importAPI: {
    searchModelsFTS: vi.fn(),
  },
}));

vi.mock('../hooks/useDownloadCompletionRefresh', () => ({
  useDownloadCompletionRefresh: vi.fn(),
}));

vi.mock('../hooks/useExistingLibraryChooser', () => ({
  useExistingLibraryChooser: () => ({
    chooseExistingLibrary: vi.fn(),
    isChoosingExistingLibrary: false,
  }),
}));

vi.mock('../hooks/useHfAuthPrompt', () => ({
  useHfAuthPrompt: () => ({
    closeHfAuth: vi.fn(),
    isHfAuthOpen: false,
    openHfAuth: vi.fn(),
  }),
}));

vi.mock('../hooks/useModelDownloads', () => ({
  useModelDownloads: () => ({
    cancelDownload: vi.fn(),
    downloadErrors: recoveryState.downloadErrors,
    downloadStatusByRepo: downloadActivities,
    hasActiveDownloads: false,
    pauseDownload: vi.fn(),
    resumeDownload: resumeDownloadMock,
    setDownloadErrors: recoveryState.setDownloadErrors,
    startDownload: vi.fn(),
  }),
}));

vi.mock('../hooks/useModelImportPicker', () => ({
  useModelImportPicker: () => ({
    closeImportDialog: vi.fn(),
    completeImport: vi.fn(),
    importPaths: [],
    openImportPicker: retryPickerMock,
    pickerError: pickerState.error,
    isPicking: pickerState.busy,
    showImportDialog: false,
  }),
}));

vi.mock('../hooks/useModelLibraryActions', () => ({
  useModelLibraryActions: () => ({
    expandedRelated: new Set<string>(),
    handleDeleteModel: vi.fn(),
    handleRecoverPartialDownload: vi.fn(),
    handleToggleRelated: vi.fn(),
    openRemoteUrl: vi.fn(),
    recoveringPartialModelIds: new Set<string>(),
    recoveryRefusals: recoveryState.refusals,
    clearRecoveryRefusal: recoveryState.clearRecoveryRefusal,
    relatedModelsById: {},
  }),
}));

vi.mock('../hooks/useNetworkStatus', () => ({
  useNetworkStatus: () => ({
    circuitBreakerRejections: 0,
    isOffline: false,
    isRateLimited: false,
    successRate: 1,
  }),
}));

vi.mock('../hooks/useRemoteModelSearch', () => ({
  useRemoteModelSearch: () => ({
    error: null,
    hydrateModelDetails: vi.fn(),
    hydratingRepoIds: new Set<string>(),
    isLoading: false,
    kinds: [],
    results: [],
  }),
}));

vi.mock('./HuggingFaceAuthDialog', () => ({
  HuggingFaceAuthDialog: () => null,
}));

vi.mock('./LinkHealthStatus', () => ({
  LinkHealthStatus: () => null,
}));

vi.mock('./MigrationReportsPanel', () => ({
  MigrationReportsPanel: () => null,
}));

vi.mock('./ModelImportDialog', () => ({
  ModelImportDialog: () => null,
}));

vi.mock('./NetworkStatusBanner', () => ({
  NetworkStatusBanner: () => null,
}));

vi.mock('./RemoteModelsList', () => ({
  RemoteModelsList: () => null,
}));

function makeRecord(id: string, hasIntegrityIssue: boolean): CatalogModel {
  return {
    id,
    modelDir: `/models/${id}`,
    modelType: 'llm',
    inputModalities: [],
    outputModalities: [],
    adapter: false,
    displayName: 'Qwen Test',
    dependencyCount: 0,
    relatedAvailable: false,
    artifact: { state: 'complete' },
    integrity: hasIntegrityIssue ? { state: 'duplicate', count: 2, otherModelIds: ['other'] } : { state: 'clean' },
  };
}

const harnessInitialFilter: { value: LibraryFilter } = { value: 'all' };

function Harness() {
  getElectronAPIMock.mockReturnValue({
    get_launcher_root_bootstrap: () => ({ status: 'ready', selectionAction: 'select-library', libraryScopeId }),
    notify_launcher_root_presentation_committed: async () => undefined,
    onLauncherRootPresentationTimeout: () => () => undefined,
    ...getElectronAPIMock(),
  });
  return <LauncherRootRecoveryProvider><HarnessContent /></LauncherRootRecoveryProvider>;
}

function HarnessContent() {
  const { modelGroups, libraryLoadStatus, fetchModels } = useModels();
  const [mode, setMode] = useState<'library' | 'maintenance'>('library');
  const [filter, setFilter] = useState<LibraryFilter>(harnessInitialFilter.value);

  return (
    <>
      {/* Stands in for the rail's Library, a way back that is not the page's Back. */}
      <button type="button" onClick={() => setMode('library')}>Rail library</button>
      {/* Stands in for the title bar's Downloads, which also switches the filter. */}
      <button type="button" onClick={() => { setFilter('downloads'); setMode('library'); }}>Bar downloads</button>
      <ModelManager
        mode={mode}
        searchQuery=""
        filter={filter}
        onFilterChange={setFilter}
        onShowDiscover={vi.fn()}
        onShowMaintenance={() => setMode('maintenance')}
        onShowLibrary={() => setMode('library')}
        engineInfo={(provider) => ({ name: provider, iconSrc: '' })}
        modelGroups={modelGroups}
        libraryLoadStatus={libraryLoadStatus}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="ollama"
        onChooseExistingLibrary={vi.fn()}
        onModelsImported={fetchModels}
      />
    </>
  );
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
  });
}

describe('ModelManager integrity refresh acceptance', () => {
  it.each(['gguf', 'safetensors'])('opens format conversion for a complete %s model without starting work', async (format) => {
    vi.useRealTimers();
    getModelsMock.mockResolvedValue({ success: true, models: {
      qwen: { ...makeRecord('qwen', false), format },
    } });
    render(<Harness />);
    expect(await screen.findByText('Qwen Test')).toBeVisible();
    expect(screen.getByText(format === 'gguf' ? 'GGUF' : 'Safetensors')).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: /^Convert to / }));
    await waitFor(() => expect(screen.getByRole('dialog', { name: 'Convert model format' })).toBeVisible());
    expect(screen.getByText(format === 'gguf' ? /Output: Safetensors \(F16\)/ : /Output: GGUF \(F16\)/)).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Install conversion tools' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Start conversion' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Close' }));
    await flushMicrotasks();
    expect(screen.getByRole('button', { name: 'Import models' })).toBeEnabled();
  });

  beforeEach(() => {
    vi.clearAllMocks();
    pickerState.error = null;
    pickerState.busy = false;
    for (const key of Object.keys(downloadActivities)) delete downloadActivities[key];
    for (const key of Object.keys(recoveryState.refusals)) delete recoveryState.refusals[key];
    for (const key of Object.keys(recoveryState.downloadErrors)) delete recoveryState.downloadErrors[key];
    vi.useFakeTimers();
    isApiAvailableMock.mockReturnValue(true);
    localStorage.clear();
    getElectronAPIMock.mockReturnValue(null);
    harnessInitialFilter.value = 'all';
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('keeps the library header to one row with filter, import and maintenance controls', async () => {
    vi.useRealTimers();
    getModelsMock.mockResolvedValue({ success: true, models: { qwen: makeRecord('qwen', false) } });
    render(<Harness />);
    expect(await screen.findByText('Qwen Test')).toBeVisible();

    // The rail owns Find models; the header no longer repeats it, and no filter chip shows for "All".
    expect(screen.queryByRole('button', { name: 'Find models' })).not.toBeInTheDocument();
    expect(screen.queryByRole('toolbar', { name: 'Show' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^Clear filter/ })).not.toBeInTheDocument();
    // The maintenance page is mounted but hidden, so its runs survive a trip to the list.
    expect(screen.queryByRole('heading', { name: 'Library maintenance' })).not.toBeInTheDocument();
    const hiddenHeading = screen.getByRole('heading', { name: 'Library maintenance', level: 1, hidden: true });
    expect(hiddenHeading).not.toBeVisible();

    const filterButton = screen.getByRole('button', { name: 'Filter models' });
    await userEvent.click(filterButton);
    const filters = await screen.findByRole('dialog', { name: 'Filter models' });
    expect(within(filters).getByRole('group', { name: 'Show' })).toBeVisible();
    expect(within(filters).getByRole('button', { name: 'All, 1' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(within(filters).getByRole('button', { name: 'Language models, 1' }));
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Filter models' })).not.toBeInTheDocument());
    await waitFor(() => expect(filterButton).toHaveFocus());
    await userEvent.click(screen.getByRole('button', { name: 'Clear filter: Language models' }));
    expect(screen.queryByRole('button', { name: /^Clear filter/ })).not.toBeInTheDocument();
    expect(filterButton).toHaveFocus();

    const maintenanceButton = screen.getByRole('button', { name: 'Library maintenance' });
    await userEvent.click(maintenanceButton);
    const heading = screen.getByRole('heading', { name: 'Library maintenance', level: 1 });
    expect(heading).toHaveFocus();
    expect(screen.getByRole('region', { name: 'Library maintenance' })).toBeVisible();
    // The list stays mounted but hidden, so a maintenance run keeps refreshing it.
    expect(screen.getByText('Qwen Test')).not.toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Back to Library' }));
    expect(heading).not.toBeVisible();
    expect(await screen.findByText('Qwen Test')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Library maintenance' })).toHaveFocus();
    expect(heading).toBe(hiddenHeading);
  });

  it('returns the list to its scroll position however the user leaves maintenance', async () => {
    vi.useRealTimers();
    getModelsMock.mockResolvedValue({ success: true, models: { qwen: makeRecord('qwen', false) } });
    render(<Harness />);
    expect(await screen.findByText('Qwen Test')).toBeVisible();
    const region = screen.getByRole('region', { name: 'Model library' });
    // jsdom has no layout, so give the region a scroll position it keeps.
    let scrollTop = 0;
    Object.defineProperty(region, 'scrollTop', { get: () => scrollTop, set: (value: number) => { scrollTop = value; } });

    scrollTop = 240;
    await userEvent.click(screen.getByRole('button', { name: 'Library maintenance' }));
    expect(scrollTop).toBe(0);
    await userEvent.click(screen.getByRole('button', { name: 'Rail library' }));
    expect(screen.getByText('Qwen Test')).toBeVisible();
    expect(scrollTop).toBe(240);

    // Coming back to a different list (Downloads) starts at its top.
    await userEvent.click(screen.getByRole('button', { name: 'Library maintenance' }));
    expect(scrollTop).toBe(0);
    scrollTop = 50; // the maintenance page itself was scrolled
    await userEvent.click(screen.getByRole('button', { name: 'Bar downloads' }));
    expect(screen.getByRole('button', { name: 'Clear filter: Downloading' })).toBeVisible();
    expect(scrollTop).toBe(0);
  });

  it('keeps Downloading in the filter menu while it is the filter, even with no downloads', async () => {
    vi.useRealTimers();
    harnessInitialFilter.value = 'downloads';
    getModelsMock.mockResolvedValue({ success: true, models: { qwen: makeRecord('qwen', false) } });
    render(<Harness />);
    expect(screen.getByRole('button', { name: 'Clear filter: Downloading' })).toBeVisible();
    await userEvent.click(screen.getByRole('button', { name: 'Filter models' }));
    const filters = await screen.findByRole('dialog', { name: 'Filter models' });
    expect(within(filters).getByRole('button', { name: 'Downloading, 0' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('shows picker failure with keyboard retry and disables import while choosing', async () => {
    vi.useRealTimers();
    getModelsMock.mockResolvedValue({ success: true, models: {} });
    pickerState.error = 'Model file picker unavailable. Try again.';
    const { rerender } = render(<Harness />);
    expect(screen.getByRole('alert')).toHaveTextContent(pickerState.error);
    const retry = screen.getByRole('button', { name: 'Retry model selection' });
    retry.focus();
    await userEvent.keyboard('{Enter}');
    expect(retryPickerMock).toHaveBeenCalledTimes(1);
    pickerState.error = null;
    pickerState.busy = true;
    rerender(<Harness />);
    await userEvent.click(screen.getByRole('button', { name: 'Import models' }));
    const importMenu = await screen.findByRole('dialog', { name: 'Import models' });
    expect(within(importMenu).getByRole('button', { name: 'From files…' })).toBeDisabled();
    expect(within(importMenu).getByRole('button', { name: 'From S3…' })).toBeEnabled();
    expect(screen.getByText('Choosing model files…')).toHaveAttribute('role', 'status');
    expect(screen.queryByRole('button', { name: 'Retry model selection' })).not.toBeInTheDocument();
  });

  it('counts catalog models separately from visibly identified download activity with exact controls', async () => {
    getModelsMock.mockResolvedValue({ success: true, models: { qwen: makeRecord('qwen', false) } });
    downloadActivities['download-exact-id'] = {
      downloadId: 'download-exact-id',
      status: 'paused', repoId: 'publisher/Qwen', modelName: 'Qwen Test',
      progress: 0.25,
    };
    render(<Harness />);
    await flushMicrotasks();

    expect(screen.getByText(/^1 model,/)).toBeInTheDocument();
    expect(screen.getAllByText('Qwen Test')).toHaveLength(2);
    expect(screen.getByText('Download activity · paused')).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Resume download' }));
    expect(resumeDownloadMock).toHaveBeenCalledExactlyOnceWith('download-exact-id');
  });

  it('renders an associated paused download once with the catalog name and exact resume control', async () => {
    getModelsMock.mockResolvedValue({ success: true, models: { qwen: makeRecord('qwen', true) } });
    downloadActivities['download-exact-id'] = {
      downloadId: 'download-exact-id', libraryModelId: 'qwen',
      status: 'paused', repoId: 'publisher/Qwen', modelName: 'Qwen Test',
      progress: 0.25,
    };
    render(<Harness />);
    await flushMicrotasks();

    expect(screen.getByText(/^1 model,/)).toBeInTheDocument();
    expect(screen.getAllByText('Qwen Test')).toHaveLength(1);
    expect(screen.queryByText('Download activity · paused')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Resume download' }));
    expect(resumeDownloadMock).toHaveBeenCalledExactlyOnceWith('download-exact-id');
  });

  it('shows a refused resume in place of its ticket, and checking again clears only that row', async () => {
    vi.useRealTimers();
    const recoveryToken = `v1:${'a'.repeat(64)}`;
    const message = 'Another download is tracked for this model\'s folder. Resume, finish or cancel that download in Downloads, then check again.';
    getModelsMock.mockResolvedValue({ success: true, models: {
      partial: {
        ...makeRecord('partial', false),
        artifact: {
          state: 'partial', reasons: ['part_file_present'],
          recovery: { recoveryToken, repoId: 'org/partial', selectedArtifactFiles: ['weights.gguf'] },
        },
      },
    } });
    recoveryState.refusals['partial'] = {
      recoveryToken,
      unavailable: { reasonCode: 'download_tracked_elsewhere', message, actions: ['retry'] },
    };
    recoveryState.downloadErrors['partial'] = message;
    recoveryState.downloadErrors['other'] = 'Another row keeps its error.';
    render(<Harness />);

    // The row names the reason in its status and in its note.
    expect((await screen.findAllByText(message)).length).toBeGreaterThan(0);
    expect(screen.queryByRole('button', { name: /Resume partial download/ })).not.toBeInTheDocument();
    const callsBefore = getModelsMock.mock.calls.length;
    await userEvent.click(screen.getByRole('button', { name: 'Check again' }));

    expect(recoveryState.clearRecoveryRefusal).toHaveBeenCalledExactlyOnceWith('partial');
    expect(recoveryState.setDownloadErrors).toHaveBeenCalledOnce();
    const clearError = recoveryState.setDownloadErrors.mock.calls[0]?.[0] as (
      previous: Record<string, string>,
    ) => Record<string, string>;
    expect(clearError({ ...recoveryState.downloadErrors })).toEqual({ other: 'Another row keeps its error.' });
    await waitFor(() => expect(getModelsMock.mock.calls.length).toBeGreaterThan(callsBefore));
  });

  it('shows loading rather than an empty library or a zero count before the first response', () => {
    getModelsMock.mockReturnValue(new Promise(() => {}));
    render(<Harness />);

    expect(screen.getByRole('status')).toHaveTextContent('Loading library');
    expect(screen.queryByText('No library models found')).not.toBeInTheDocument();
    expect(screen.queryByText(/^0 models,/)).not.toBeInTheDocument();
    expect(screen.getByText('Reading the library')).toBeInTheDocument();
  });

  it.each(['rejected', 'unsuccessful', 'unavailable'] as const)(
    'does not claim an empty library when the backend is %s',
    async (failure) => {
      if (failure === 'rejected') getModelsMock.mockRejectedValue(new Error('Backend startup failed'));
      if (failure === 'unsuccessful') getModelsMock.mockRejectedValue(new Error('Invalid desktop catalog response'));
      if (failure === 'unavailable') isApiAvailableMock.mockReturnValue(false);
      render(<Harness />);
      await flushMicrotasks();

      expect(screen.getByRole('alert')).toHaveTextContent('Library unavailable');
      expect(screen.queryByText('No library models found')).not.toBeInTheDocument();
      expect(screen.queryByText(/^0 models,/)).not.toBeInTheDocument();
    },
  );

  it('still displays the genuine empty-library state after a successful empty response', async () => {
    getModelsMock.mockResolvedValue({ success: true, models: {} });
    render(<Harness />);
    await flushMicrotasks();

    expect(screen.getByText('No library models found')).toBeInTheDocument();
    expect(screen.getByText(/^0 models,/)).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('keeps saved partial models visible while clearly identifying a failed refresh', async () => {
    writeModelLibrarySnapshot([{
      category: 'llm',
      models: [{ id: 'saved-partial', name: 'Saved partial model', category: 'llm', isPartialDownload: true }],
    }], libraryScopeId);
    getModelsMock.mockRejectedValue(new Error('Backend startup failed'));
    render(<Harness />);
    expect(screen.getByText('Saved partial model')).toBeInTheDocument();
    await flushMicrotasks();

    expect(screen.getByText('Saved partial model')).toBeInTheDocument();
    expect(screen.getByRole('alert')).toHaveTextContent('Showing previously loaded models');
    expect(screen.getByRole('progressbar', { name: 'Saved partial model download' }))
      .toHaveAttribute('aria-valuetext', 'Partial download, progress unknown');
    expect(screen.getByText('Count unavailable')).toBeInTheDocument();
    expect(screen.queryByText('No library models found')).not.toBeInTheDocument();
  });

  it('clears the integrity header and ISSUE badge after backend-pushed refresh returns clean model data', async () => {
    let notifyModelLibraryUpdate: ((notification: unknown) => void) | null = null;

    getElectronAPIMock.mockReturnValue({
      onModelLibraryUpdate: vi.fn((callback: (notification: ModelLibraryUpdateNotification) => void) => {
        notifyModelLibraryUpdate = (notification) =>
          callback(notification as ModelLibraryUpdateNotification);
        return vi.fn();
      }),
    });
    getModelsMock
      .mockResolvedValueOnce({
        success: true,
        models: {
          'llm/qwen/test': makeRecord('llm/qwen/test', true),
        },
      })
      .mockResolvedValueOnce({
        success: true,
        models: {
          'llm/qwen/test': makeRecord('llm/qwen/test', false),
        },
      });

    render(<Harness />);

    await flushMicrotasks();

    expect(screen.getByText(/Library integrity warning:/)).toBeInTheDocument();
    expect(screen.getByText('Damaged file')).toBeInTheDocument();

    await act(async () => {
      notifyModelLibraryUpdate?.({
        cursor: 'model-library-updates:2',
        events: [
          {
            cursor: 'model-library-updates:2',
            model_id: 'llm/qwen/test',
            change_kind: 'metadata_modified',
            fact_family: 'metadata',
            refresh_scope: 'summary_and_detail',
          },
        ],
        stale_cursor: false,
        snapshot_required: false,
      });
      vi.advanceTimersByTime(250);
      await Promise.resolve();
    });

    expect(screen.queryByText(/Library integrity warning:/)).not.toBeInTheDocument();
    expect(screen.queryByText('Damaged file')).not.toBeInTheDocument();
    expect(screen.getByText('Qwen Test')).toBeInTheDocument();
  });
});
