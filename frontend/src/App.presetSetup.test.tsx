import { useSyncExternalStore } from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ModelInfo } from './types/apps';
import type { ModelRunOptions, RuntimeProfileConfig, RuntimeProviderInfo } from './types/api-runtime-profiles';
import { TEST_RUNTIME_PROVIDERS } from './test/runtimeProviders';
import { UNSUPPORTED_VERSION_STATE } from './utils/appVersionState';

// "Set up" on a run panel engine tile, through the shell: the engine's page
// opens on a new preset, and saving or cancelling it returns to the panel.

const { store, upsertProfile, getRunOptions, scrolled } = vi.hoisted(() => {
  const listeners = new Set<() => void>();
  const store = {
    profiles: [] as RuntimeProfileConfig[],
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    snapshot: () => store.profiles,
    set: (profiles: RuntimeProfileConfig[]) => {
      store.profiles = profiles;
      listeners.forEach((listener) => listener());
    },
  };
  return { store, upsertProfile: vi.fn(), getRunOptions: vi.fn(), scrolled: [] as Element[] };
});

// An engine that runs on a GPU only and offers managed presets only, as the
// backend declares Strata.
const STRATA: RuntimeProviderInfo = {
  provider: 'strata',
  display_name: 'Strata',
  description: 'Looped GGUF runtime',
  provider_mode_labels: [{ provider_mode: 'strata_serve', label: 'Serve' }],
  app_id: 'strata',
  version_managed: true,
  provider_modes: ['strata_serve'],
  device_modes: ['gpu', 'specific_device'],
  default_device_mode: 'gpu',
  default_device_mode_reason: "The installed runtime records no device support, so the default follows the runtime's declared device order.",
  supports_managed_profiles: true,
  supports_external_profiles: false,
  artifact_formats: ['gguf'],
  serving_tasks: ['chat'],
  launch_on_serve_modes: ['strata_serve'],
  request_controls: [{ provider_mode: 'strata_serve', controls: ['context_size'] }],
  preset_parallel_requests: [],
};
const PROVIDERS = [...TEST_RUNTIME_PROVIDERS, STRATA];

const MODEL: ModelInfo = { id: 'llm/qwen4', name: 'Qwen4', category: 'llm', format: 'gguf', size: 5 * 1024 ** 3 };

vi.mock('./api/adapter', () => ({
  getElectronAPI: () => ({ get_model_run_options: getRunOptions, upsert_runtime_profile: upsertProfile }),
  isAPIAvailable: () => true,
  api: {},
}));
vi.mock('./hooks/useRuntimeProfiles', () => ({
  useRuntimeProfiles: () => {
    const profiles = useSyncExternalStore(store.subscribe, store.snapshot);
    return {
      profiles,
      statuses: [],
      routes: [],
      defaultProfileId: null,
      isLoading: false,
      error: null,
      refreshRuntimeProfiles: () => Promise.resolve(),
    };
  },
}));
vi.mock('./hooks/useRuntimeProviders', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./hooks/useRuntimeProviders')>()),
  useRuntimeProviders: () => ({ providers: PROVIDERS, isLoading: false, error: null, refresh: vi.fn() }),
}));
vi.mock('./hooks/useInstalledRuntimeVersions', () => ({
  useInstalledRuntimeVersions: () => ({ versions: ['v0.4.0'], isLoading: false, error: null, refresh: vi.fn() }),
}));
vi.mock('./hooks/useSelectedAppVersions', () => ({
  useSelectedAppVersions: () => ({
    appVersions: UNSUPPORTED_VERSION_STATE,
    installationProgress: null,
    installedVersionsByAppId: { strata: ['v0.4.0'], 'llama-cpp': [], ollama: [] },
  }),
}));
vi.mock('./hooks/useServingStatus', () => ({
  useServingStatus: () => ({
    servedModels: [],
    routerProfiles: [],
    controlObservation: { kind: 'known', rows: [] },
    endpoint: null,
    refreshServingStatus: () => Promise.resolve(),
  }),
}));
vi.mock('./components/model-serve/useModelServingActions', () => ({
  useModelServingActions: () => ({
    actionPhase: 'idle',
    isLoading: false,
    isUnavailable: false,
    message: null,
    messageSource: null,
    serveError: null,
    servedStatus: null,
    serveModel: vi.fn(),
    unloadModel: vi.fn(),
  }),
}));
vi.mock('./hooks/useStatus', () => ({
  useStatus: () => ({ status: null, systemResources: null, networkAvailable: true, modelLibraryLoaded: true, refetch: vi.fn() }),
}));
vi.mock('./hooks/useDiskSpace', () => ({ useDiskSpace: () => ({ diskSpacePercent: null, fetchDiskSpace: vi.fn() }) }));
vi.mock('./hooks/useLauncherUpdates', () => ({
  useLauncherUpdates: () => ({
    checkLauncherUpdates: vi.fn(),
    checkLauncherVersion: vi.fn(),
    isCheckingLauncherUpdates: false,
    launcherUpdateAvailable: false,
    launcherUpdateState: null,
    openLauncherUpdate: vi.fn(),
  }),
}));
vi.mock('./hooks/useOllamaProcess', () => ({
  useOllamaProcess: () => ({ isStarting: false, isStopping: false, launchError: null, launchLogPath: null }),
}));
vi.mock('./hooks/useTorchProcess', () => ({
  useTorchProcess: () => ({ isStarting: false, isStopping: false, launchError: null, launchLogPath: null }),
}));
vi.mock('./hooks/useModels', () => ({
  useModels: () => ({
    modelGroups: [{ category: 'llm', models: [MODEL] }],
    libraryLoadStatus: 'ready',
    libraryDiagnostics: null,
    scanModels: vi.fn(),
    fetchModels: vi.fn(),
  }),
}));
vi.mock('./hooks/useActiveModelDownload', () => ({
  useActiveModelDownload: () => ({ activeDownload: null, activeDownloadCount: 0, activeDownloadError: null }),
}));
vi.mock('./hooks/useRuntimeInstalls', () => ({
  useRuntimeInstalls: () => ({ installs: [], failures: [], error: null }),
  dismissRuntimeInstallFailure: vi.fn(),
}));
vi.mock('./hooks/useAppImportDialog', () => ({
  useAppImportDialog: () => ({ importPaths: [], showImportDialog: false }),
}));
vi.mock('./hooks/useAppProcessActions', () => ({ useAppProcessActions: () => ({}) }));
vi.mock('./hooks/useAppStartupChecks', () => ({ useAppStartupChecks: () => undefined }));
vi.mock('./hooks/useAppWindowActions', () => ({ useAppWindowActions: () => ({}) }));
vi.mock('./hooks/useModelPreferences', () => ({
  useModelPreferences: () => ({ excludedModels: new Set(), starredModels: new Set(), toggleLink: vi.fn(), toggleStar: vi.fn() }),
}));
vi.mock('./components/calm/useThemePreference', () => ({
  useThemePreference: () => ({ resolved: 'light', toggle: vi.fn() }),
}));
vi.mock('./components/ModelImportDropZone', () => ({ ModelImportDropZone: () => null }));
vi.mock('./components/calm/MemoryBand', () => ({ MemoryBand: () => null }));
vi.mock('./components/calm/TitleBar', () => ({ TitleBar: () => null }));
// The library is a list whose serve button opens the run panel.
vi.mock('./components/ModelManager', () => ({
  ModelManager: ({ onServeModel }: { onServeModel: (model: ModelInfo) => void }) => (
    <button type="button" onClick={() => onServeModel(MODEL)}>
      Serve Qwen4
    </button>
  ),
}));

import App from './App';

function runOptions(): ModelRunOptions {
  const placement = { device_mode: 'gpu' as const, vram_bytes: 5 * 1024 ** 3, ram_bytes: 0, context_bytes: null, fit: 'fits' as const };
  return {
    model_id: MODEL.id,
    trained_context_tokens: 32768,
    serving_task: {
      state: 'known',
      tasks: ['chat', 'completion'],
      category: 'llm',
      declared_task: 'text-generation',
      reason: 'llm models (text-generation) need an engine that serves chat or completion',
    },
    estimate: { bytes: 5 * 1024 ** 3, basis: 'package_size_without_context' },
    memory: { ram_free_bytes: null, ram_total_bytes: null, vram_free_bytes: null, vram_total_bytes: null },
    providers: [{ provider: 'strata', runnable: true, refusal: null, placements: [placement], parallel_requests: null }],
  };
}

function runPanel() {
  return screen.getByRole('complementary', { name: 'Qwen4' });
}

async function openSetUp() {
  const tile = (await within(runPanel()).findByText('No preset yet')).closest('.etile') as HTMLElement;
  fireEvent.click(within(tile).getByRole('button', { name: 'Set up' }));
}

function presetEditor() {
  return screen.getByRole('region', { name: 'Presets' });
}

describe('App preset setup from the run panel', () => {
  beforeEach(() => {
    store.set([]);
    scrolled.length = 0;
    Element.prototype.scrollIntoView = function scrollIntoView(this: Element) {
      scrolled.push(this);
    };
    getRunOptions.mockReset().mockResolvedValue({ success: true, options: runOptions() });
    upsertProfile.mockReset().mockImplementation((profile: RuntimeProfileConfig) => {
      store.set([...store.profiles, profile]);
      return Promise.resolve({ success: true });
    });
  });

  it('opens the engine page on a new preset with the provider defaults, in view and focused', async () => {
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Serve Qwen4' }));
    await openSetUp();

    expect(screen.queryByRole('complementary', { name: 'Qwen4' })).not.toBeInTheDocument();
    expect(screen.getByRole('heading', { level: 1, name: 'Strata' })).toBeInTheDocument();
    const presets = presetEditor();
    expect(within(presets).getByRole('status')).toHaveTextContent('New preset to run Qwen4');
    expect(scrolled).toContain(presets);
    // The declared defaults: the first mode, management and device it offers.
    expect(within(presets).getByLabelText('Mode')).toHaveValue('strata_serve');
    expect(within(presets).getByLabelText('Management')).toHaveValue('managed');
    expect(within(presets).getByLabelText('Device')).toHaveValue('gpu');
    expect(within(presets).getByLabelText('Name')).toHaveFocus();
    expect(within(presets).getByRole('button', { name: 'Cancel' })).toBeInTheDocument();
  });

  it('returns to the run panel with the saved preset chosen', async () => {
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Serve Qwen4' }));
    await openSetUp();
    const presets = presetEditor();
    fireEvent.change(within(presets).getByLabelText('Name'), { target: { value: 'Strata GPU' } });
    await act(async () => {
      fireEvent.click(within(presets).getByRole('button', { name: 'Save' }));
    });

    expect(upsertProfile).toHaveBeenCalledTimes(1);
    const [saved] = upsertProfile.mock.calls[0] as [RuntimeProfileConfig];
    expect(saved).toMatchObject({
      provider: 'strata',
      provider_mode: 'strata_serve',
      management_mode: 'managed',
      name: 'Strata GPU',
      device: { mode: 'gpu' },
    });
    const panel = await screen.findByRole('complementary', { name: 'Qwen4' });
    // Back over the library it was opened from, on the new preset.
    expect(screen.getByRole('button', { name: 'Serve Qwen4' })).toBeInTheDocument();
    await waitFor(() => expect(within(panel).getByRole('radio', { name: /Strata/ })).toBeChecked());
    expect(within(panel).getByRole('combobox')).toHaveDisplayValue('Strata GPU');
    expect(within(panel).getByRole('group', { name: /Where it runs/ })).toBeInTheDocument();
  });

  it('opens the editor when the run panel was opened from that engine page, and cancel returns', async () => {
    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: /^Strata/ }));
    expect(screen.getByRole('heading', { level: 1, name: 'Strata' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Run Qwen4 on Strata' }));
    await openSetUp();

    const presets = presetEditor();
    expect(within(presets).getByRole('status')).toHaveTextContent('New preset to run Qwen4');
    expect(scrolled).toContain(presets);
    expect(within(presets).getByLabelText('Name')).toHaveFocus();

    fireEvent.click(within(presets).getByRole('button', { name: 'Cancel' }));
    expect(await screen.findByRole('complementary', { name: 'Qwen4' })).toBeInTheDocument();
    expect(screen.queryByText('New preset to run Qwen4')).not.toBeInTheDocument();
    expect(upsertProfile).not.toHaveBeenCalled();

    // Asking again on the same page opens the editor again.
    await openSetUp();
    expect(within(presetEditor()).getByRole('status')).toHaveTextContent('New preset to run Qwen4');
  });
});
