import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ModelRunOptions, RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import { TEST_RUNTIME_PROVIDERS } from '../../test/runtimeProviders';
import { projectEngines } from './engines';

const { getRunOptions, serveModel, profileState, actionState } = vi.hoisted(() => ({
  getRunOptions: vi.fn(),
  serveModel: vi.fn(),
  profileState: { profiles: [] as RuntimeProfileConfig[], statuses: [] as Array<Record<string, unknown>> },
  actionState: { phase: 'idle', message: null as string | null, messageSource: null as 'action' | 'loaded' | null, servedStatus: null as Record<string, unknown> | null },
}));

vi.mock('../../api/adapter', () => ({
  getElectronAPI: () => ({ get_model_run_options: getRunOptions }),
  isAPIAvailable: () => true,
  api: {
    get_model_capabilities: () => Promise.resolve({ error: { code: 'model_not_found', message: 'not served in this test' } }),
  },
}));
vi.mock('../../hooks/useRuntimeProfiles', () => ({
  useRuntimeProfiles: () => ({
    profiles: profileState.profiles,
    routes: [],
    statuses: profileState.statuses,
    defaultProfileId: null,
    isLoading: false,
    error: null,
    refreshRuntimeProfiles: vi.fn(),
  }),
}));
vi.mock('../../hooks/useServingStatus', () => ({
  useServingStatus: () => ({
    servedModels: [],
    routerProfiles: [],
    controlObservation: { kind: 'known', rows: [] },
    refreshServingStatus: vi.fn(),
  }),
}));
vi.mock('../model-serve/useModelServingActions', () => ({
  useModelServingActions: () => ({
    actionPhase: actionState.phase,
    isLoading: false,
    isUnavailable: false,
    isSubmitting: false,
    message: actionState.message,
    messageSource: actionState.messageSource,
    serveError: null,
    servedStatus: actionState.servedStatus,
    serveModel,
    unloadModel: vi.fn(),
  }),
}));

import { RunPanel } from './RunPanel';

const GIB = 1024 ** 3;

function preset(id: string, mode: 'gpu' | 'cpu'): RuntimeProfileConfig {
  return {
    profile_id: id,
    provider: 'llama_cpp',
    provider_mode: 'llama_cpp_router',
    management_mode: 'managed',
    name: id,
    enabled: true,
    device: { mode },
    scheduler: { auto_load: true },
  };
}

function options(fitGpu: 'fits' | 'exceeds_gpu_memory'): ModelRunOptions {
  const placements = [
    { device_mode: 'gpu' as const, vram_bytes: 5 * GIB, ram_bytes: 0, fit: fitGpu },
    { device_mode: 'cpu' as const, vram_bytes: 0, ram_bytes: 5 * GIB, fit: 'fits' as const },
  ];
  return {
    model_id: 'llm/qwen',
    trained_context_tokens: 32768,
    estimate: { bytes: 5 * GIB, basis: 'package_size_without_context' },
    memory: { ram_free_bytes: 40 * GIB, ram_total_bytes: 64 * GIB, vram_free_bytes: 4 * GIB, vram_total_bytes: 24 * GIB },
    providers: [
      { provider: 'ollama', runnable: true, refusal: null, placements: [] },
      { provider: 'llama_cpp', runnable: true, refusal: null, placements },
      {
        provider: 'onnx_runtime',
        runnable: false,
        refusal: { code: 'invalid_format', severity: 'non_critical', message: 'selected provider does not support this model artifact format' },
        placements: [],
      },
      { provider: 'torch', runnable: false, refusal: { code: 'invalid_format', severity: 'non_critical', message: 'no safetensors' }, placements: [] },
    ],
  };
}

function engines() {
  return projectEngines({
    providers: TEST_RUNTIME_PROVIDERS,
    plugins: new Map([['llama-cpp', { displayName: 'llama.cpp', description: null }]]),
    profiles: profileState.profiles,
    statuses: [],
    servedModels: [],
    installedVersionsByAppId: { 'llama-cpp': ['b1'], ollama: [] },
    legacyIconStates: {},
  });
}

function mount(onOpenEngine = vi.fn(), onPreviewChange = vi.fn()) {
  render(
    <div className="calm">
      <RunPanel
        model={{ id: 'llm/qwen', name: 'Qwen', category: 'llm', format: 'gguf', size: 5 * GIB }}
        engines={engines()}
        onClose={vi.fn()}
        onOpenEngine={onOpenEngine}
        onCopy={vi.fn()}
        onPreviewChange={onPreviewChange}
      />
    </div>
  );
  return { onOpenEngine, onPreviewChange };
}

describe('RunPanel', () => {
  beforeEach(() => {
    profileState.profiles = [preset('gpu-preset', 'gpu'), preset('cpu-preset', 'cpu')];
    getRunOptions.mockReset().mockResolvedValue({ success: true, options: options('fits') });
    serveModel.mockReset().mockResolvedValue(undefined);
    actionState.phase = 'idle';
    actionState.message = null;
    actionState.messageSource = null;
    actionState.servedStatus = null;
    profileState.statuses = [];
  });

  it('names the preset and runtime version of a running model instead of its instance id', async () => {
    profileState.profiles = [{ ...preset('runtime-1796236216807', 'gpu'), name: 'Fast GPU' }];
    profileState.statuses = [{ profile_id: 'runtime-1796236216807', state: 'running', runtime_version: 'b4120' }];
    actionState.message = 'Loaded on runtime-1796236216807';
    actionState.messageSource = 'loaded';
    actionState.servedStatus = { model_id: 'llm/qwen', provider: 'llama_cpp', profile_id: 'runtime-1796236216807', load_state: 'loaded', device_mode: 'gpu', keep_loaded: true };
    mount();
    expect(await screen.findByText('Running on llama.cpp')).toBeInTheDocument();
    expect(screen.getByText('Preset Fast GPU, llama.cpp b4120')).toBeInTheDocument();
    expect(screen.queryByText(/Loaded on runtime-/)).not.toBeInTheDocument();
  });

  it('still shows a failed stop while the model is reported running', async () => {
    profileState.profiles = [{ ...preset('gpu-preset', 'gpu'), name: 'Fast GPU' }];
    actionState.message = 'Unload request failed: the runtime did not answer';
    actionState.messageSource = 'action';
    actionState.servedStatus = { model_id: 'llm/qwen', provider: 'llama_cpp', profile_id: 'gpu-preset', load_state: 'loaded', device_mode: 'gpu', keep_loaded: true };
    mount();
    expect(await screen.findByText('Unload request failed: the runtime did not answer')).toBeInTheDocument();
  });

  it('blocks another run while the last request is unconfirmed', async () => {
    actionState.phase = 'uncertain';
    mount();
    expect(await screen.findByText(/Serving status unavailable/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Run on llama.cpp' })).toBeDisabled();
  });

  it('renders engines and refusal reasons from the backend and picks a runnable engine', async () => {
    const { onOpenEngine } = mount();
    expect(await screen.findByText('Selected provider does not support this model artifact format')).toBeInTheDocument();
    expect(getRunOptions).toHaveBeenCalledWith('llm/qwen');
    await waitFor(() => expect(screen.getByRole('radio', { name: /llama\.cpp/ })).toBeChecked());
    // Ollama can run it but is not installed: it offers install on its page.
    fireEvent.click(screen.getByRole('button', { name: 'Install' }));
    expect(onOpenEngine).toHaveBeenCalledWith('ollama');
  });

  it('offers one placement per preset, shows the fit verdict and previews memory on the band', async () => {
    const { onPreviewChange } = mount();
    const where = await screen.findByRole('group', { name: /Where it runs/ });
    expect(within(where).getAllByRole('radio').map((radio) => radio.closest('label')?.textContent)).toEqual(['GPU', 'CPU']);
    expect(screen.getByText(/Fits in GPU memory/)).toBeInTheDocument();
    await waitFor(() =>
      expect(onPreviewChange).toHaveBeenLastCalledWith({ provider: 'llama_cpp', modelName: 'Qwen', vramBytes: 5 * GIB, ramBytes: 0 })
    );
  });

  it('names what does not fit and switches to the placement that does', async () => {
    getRunOptions.mockResolvedValue({ success: true, options: options('exceeds_gpu_memory') });
    mount();
    expect(await screen.findByText('Not enough GPU memory free.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Use CPU' }));
    await waitFor(() => expect(screen.getByRole('radio', { name: 'CPU' })).toBeChecked());
    expect(screen.getByText(/Fits in system memory/)).toBeInTheDocument();
  });

  it('runs with the chosen preset and only the request fields the engine accepts', async () => {
    mount();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    await waitFor(() => expect(run).toBeEnabled());
    fireEvent.change(screen.getByRole('slider', { name: 'Context length' }), { target: { value: '3' } });
    fireEvent.click(run);
    await waitFor(() => expect(serveModel).toHaveBeenCalledTimes(1));
    expect(serveModel.mock.calls[0]?.[0]).toMatchObject({
      provider: 'llama_cpp',
      profile_id: 'gpu-preset',
      device_mode: 'gpu',
      gpu_layers: null,
      context_size: 8192,
      keep_loaded: true,
    });
  });

  it('keeps Run disabled with the reason when no preset exists', async () => {
    profileState.profiles = [];
    mount();
    expect(await screen.findByText('Selected provider does not support this model artifact format')).toBeInTheDocument();
    expect(await screen.findByText(/This engine has no preset yet/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Run on llama.cpp' })).toBeDisabled();
  });
});
