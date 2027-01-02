import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ModelRunOptions, RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import { TEST_RUNTIME_PROVIDERS } from '../../test/runtimeProviders';
import { projectEngines } from './engines';
import { formatTokenCount } from './format';

const { getRunOptions, getParts, serveModel, setUpEngine, profileState, actionState, servingState } = vi.hoisted(() => ({
  getRunOptions: vi.fn(),
  getParts: vi.fn(),
  setUpEngine: vi.fn(),
  serveModel: vi.fn(),
  profileState: { profiles: [] as RuntimeProfileConfig[], statuses: [] as Array<Record<string, unknown>> },
  servingState: { rows: [] as Array<Record<string, unknown>>, loads: [] as Array<Record<string, unknown>>, unloads: [] as Array<Record<string, unknown>>, failedUnloads: [] as Array<Record<string, unknown>> },
  actionState: { phase: 'idle', message: null as string | null, messageSource: null as 'action' | 'loaded' | null, servedStatus: null as Record<string, unknown> | null },
}));

vi.mock('../../api/adapter', () => ({
  getElectronAPI: () => ({ get_model_run_options: getRunOptions, get_model_parts: getParts }),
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
    snapshot: { loads: servingState.loads, unloads: servingState.unloads, failed_unloads: servingState.failedUnloads },
    servedModels: [],
    routerProfiles: [],
    controlObservation: { kind: 'known', rows: servingState.rows },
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

function options(fitGpu: 'fits' | 'exceeds_gpu_memory', trained: number | null = 32768): ModelRunOptions {
  const placements = [
    { device_mode: 'gpu' as const, vram_bytes: 5 * GIB, ram_bytes: 0, context_bytes: null, fit: fitGpu },
    { device_mode: 'cpu' as const, vram_bytes: 0, ram_bytes: 5 * GIB, context_bytes: null, fit: 'fits' as const },
  ];
  return {
    model_id: 'llm/qwen',
    trained_context_tokens: trained,
    serving_task: {
      state: 'known',
      tasks: ['chat', 'completion'],
      category: 'llm',
      declared_task: 'text-generation',
      reason: 'llm models (text-generation) need an engine that serves chat or completion',
    },
    estimate: { bytes: 5 * GIB, basis: 'package_size_without_context' },
    memory: { ram_free_bytes: 40 * GIB, ram_total_bytes: 64 * GIB, vram_free_bytes: 4 * GIB, vram_total_bytes: 24 * GIB },
    providers: [
      { provider: 'torch', runnable: true, refusal: null, placements: [], parallel_requests: null },
      { provider: 'llama_cpp', runnable: true, refusal: null, placements, parallel_requests: null },
      {
        provider: 'onnx_runtime',
        runnable: false,
        refusal: { code: 'invalid_format', severity: 'non_critical', message: 'selected provider does not support this model artifact format' },
        placements: [],
        parallel_requests: null,
      },
    ],
  };
}

function engines() {
  return projectEngines({
    providers: TEST_RUNTIME_PROVIDERS,
    profiles: profileState.profiles,
    statuses: [],
    servedModels: [],
    installedVersionsByAppId: { 'llama-cpp': ['b1'], torch: [] },
    legacyIconStates: {},
    theme: 'dark',
  });
}

function mount(onOpenEngine = vi.fn(), onPreviewChange = vi.fn()) {
  mountWithContainer(onOpenEngine, onPreviewChange);
  return { onOpenEngine, onPreviewChange };
}

function mountWithContainer(onOpenEngine = vi.fn(), onPreviewChange = vi.fn()) {
  return render(panel(onOpenEngine, onPreviewChange));
}

function panel(onOpenEngine = vi.fn(), onPreviewChange = vi.fn()) {
  return (
    <div className="calm">
      <RunPanel
        model={{ id: 'llm/qwen', name: 'Qwen', category: 'llm', format: 'gguf', size: 5 * GIB }}
        engines={engines()}
        onClose={vi.fn()}
        onOpenEngine={onOpenEngine}
        onSetUpEngine={setUpEngine}
        onCopy={vi.fn()}
        onPreviewChange={onPreviewChange}
      />
    </div>
  );
}

describe('RunPanel', () => {
  beforeEach(() => {
    profileState.profiles = [preset('gpu-preset', 'gpu'), preset('cpu-preset', 'cpu')];
    getRunOptions.mockReset().mockResolvedValue({ success: true, options: options('fits') });
    getParts.mockReset().mockResolvedValue({
      success: true,
      parts: { model_id: 'llm/qwen', runtimes: [], files: [], reason: 'It is served from its own files.' },
    });
    serveModel.mockReset().mockResolvedValue(undefined);
    setUpEngine.mockReset();
    actionState.phase = 'idle';
    actionState.message = null;
    actionState.messageSource = null;
    actionState.servedStatus = null;
    profileState.statuses = [];
    servingState.rows = [];
    servingState.loads = [];
    servingState.unloads = [];
    servingState.failedUnloads = [];
  });

  it('connects the parts an engine still needs before it runs the model', async () => {
    const parts = (state: string) => ({
      success: true,
      parts: {
        model_id: 'llm/qwen',
        reason: null,
        files: [{ model_id: null, model_name: 'Qwen', file: 'qwen.gguf', bytes: 1 }],
        runtimes: [{
          runtime: 'many-files', provider: 'llama_cpp', label: 'llama.cpp', state,
          reason: state === 'ready' ? 'It has every part.' : 'To connect: Weights.',
          has_recipes: false, recipes: [], recipe: null, connected: null, replaces: null,
          parts: [{
            slot: 'weights', label: 'Weights', need: 'required', alternatives: [], note: null, connected: null,
            candidates: [{ file: 0, fit: 'confirmed', reason: 'Its own weights.' }], proposed: 0, missing: null,
          }],
        }],
      },
    });
    getParts.mockResolvedValue(parts('incomplete'));
    mount();
    fireEvent.click(await screen.findByRole('button', { name: 'Connect parts' }));
    expect(await screen.findByLabelText(/Weights/)).toHaveValue('\nqwen.gguf');
    const back = screen.getByRole('button', { name: 'Back to running it' });
    expect(back).toHaveFocus();
    fireEvent.click(back);
    expect(screen.getByRole('button', { name: 'Connect parts' })).toHaveFocus();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    expect(run).toBeDisabled();
    expect(screen.getByText('Connect this model’s parts first.')).toBeInTheDocument();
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

  it('says how long the model has been loading, and offers to stop it', async () => {
    actionState.phase = 'starting';
    servingState.loads = [
      { model_id: 'llm/qwen', profile_id: 'gpu-preset', can_be_stopped: true, started_at: new Date(Date.now() - 400_000).toISOString() },
    ];
    mount();
    expect(await screen.findByRole('button', { name: 'Stop loading Qwen' })).toBeInTheDocument();
    expect(screen.getByText(/^6 min \d+ s$/)).toBeInTheDocument();
  });

  it('says what an unload waits for, and offers not to wait', async () => {
    actionState.phase = 'uncertain';
    servingState.unloads = [
      { model_id: 'llm/qwen', profile_id: 'gpu-preset', waits_for: 1, forced: false, started_at: new Date().toISOString() },
    ];
    mount();
    expect(await screen.findByRole('heading', { name: /Unloading from llama\.cpp/ })).toBeInTheDocument();
    expect(screen.getByText('Unloading, waiting for 1 response. It takes no new requests.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Force stop Qwen' })).toBeEnabled();
  });

  it('says why a model stayed, also when it was stopped before the panel was opened', async () => {
    const row = { model_id: 'llm/qwen', profile_id: 'gpu-preset', provider: 'llama_cpp', load_state: 'loaded' };
    servingState.rows = [row];
    actionState.servedStatus = row;
    servingState.failedUnloads = [
      { model_id: 'llm/qwen', profile_id: 'gpu-preset', failed_at: '', reason: 'the runtime does not react', force_also_stops: ['llm/b'] },
    ];
    mount();
    expect(await screen.findByText('Could not stop Qwen: the runtime does not react')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Force stop Qwen' }));
    expect(screen.getByText('llm/b runs in the same engine and can stop too.')).toBeInTheDocument();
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
    // Torch can run it but is not installed: it offers install on its page.
    fireEvent.click(screen.getByRole('button', { name: 'Install' }));
    expect(setUpEngine).toHaveBeenCalledWith('torch', 'install');
    expect(onOpenEngine).not.toHaveBeenCalled();
  });

  it('asks for a preset when an installed engine that can run the model has none', async () => {
    profileState.profiles = [];
    const { onOpenEngine } = mount();
    expect(await screen.findByText('No preset yet')).toBeInTheDocument();
    expect(screen.queryByRole('radio', { name: /llama\.cpp/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Set up' }));
    expect(setUpEngine).toHaveBeenCalledWith('llama_cpp', 'preset');
    expect(onOpenEngine).not.toHaveBeenCalled();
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

  it('scales the context slider to a 1M trained context with a readable subset of labels', async () => {
    getRunOptions.mockResolvedValue({ success: true, options: options('fits', 1048576) });
    const { container } = mountWithContainer();
    const slider = await screen.findByRole('slider', { name: 'Context length' });
    expect(slider).toHaveAttribute('max', '10');
    const labels = [...container.querySelectorAll('.ctx-scale span')].map((label) => label.textContent);
    expect(labels).toEqual(['Default', '8K', '64K', '1M']);
    expect(screen.getByText(new RegExp(`trained on 1M tokens \\(${formatTokenCount(1048576)}\\)`))).toBeInTheDocument();
    fireEvent.change(slider, { target: { value: '10' } });
    expect(slider).toHaveAttribute('aria-valuetext', `1M tokens (${formatTokenCount(1048576)})`);
    expect(screen.getByRole('textbox', { name: 'Context length in tokens' })).toHaveValue('1048576');
    expect(screen.queryByText(/1024K/)).not.toBeInTheDocument();
  });

  it('labels a ceiling that is not a binary round count exactly', async () => {
    getRunOptions.mockResolvedValue({ success: true, options: options('fits', 1000000) });
    const { container } = mountWithContainer();
    await screen.findByRole('slider', { name: 'Context length' });
    const labels = [...container.querySelectorAll('.ctx-scale span')].map((label) => label.textContent);
    expect(labels).toEqual(['Default', '8K', '64K', '1,000,000']);
    expect(screen.getByText(/trained on 1,000,000 tokens\./)).toBeInTheDocument();
  });

  it('leaves room before a long ceiling label', async () => {
    getRunOptions.mockResolvedValue({ success: true, options: options('fits', 200000) });
    const { container } = mountWithContainer();
    await screen.findByRole('slider', { name: 'Context length' });
    const labels = [...container.querySelectorAll('.ctx-scale span')].map((label) => label.textContent);
    // Without the room, 64K would sit a quarter of the track before "200,000".
    expect(labels).toEqual(['Default', '4K', '16K', '200,000']);
  });

  it('takes a typed context, moves the slider to the nearest stop and runs with the exact count', async () => {
    getRunOptions.mockResolvedValue({ success: true, options: options('fits', 1048576) });
    mount();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    await waitFor(() => expect(run).toBeEnabled());
    const typed = screen.getByRole('textbox', { name: 'Context length in tokens' });
    fireEvent.change(typed, { target: { value: '100000' } });
    const slider = screen.getByRole('slider', { name: 'Context length' });
    // 128K is the seventh stop from 2K.
    expect(slider).toHaveValue('7');
    expect(slider).toHaveAttribute('aria-valuetext', '100,000 tokens');
    fireEvent.click(run);
    await waitFor(() => expect(serveModel).toHaveBeenCalledTimes(1));
    expect(serveModel.mock.calls[0]?.[0]).toMatchObject({ context_size: 100000 });
  });

  it('leaves the context to the engine when the field is empty or the slider is on Default', async () => {
    mount();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    await waitFor(() => expect(run).toBeEnabled());
    const typed = screen.getByRole('textbox', { name: 'Context length in tokens' });
    fireEvent.change(typed, { target: { value: '8192' } });
    fireEvent.change(screen.getByRole('slider', { name: 'Context length' }), { target: { value: '0' } });
    expect(typed).toHaveValue('');
    expect(screen.getByRole('slider', { name: 'Context length' })).toHaveAttribute('aria-valuetext', 'Engine default');
    fireEvent.click(run);
    await waitFor(() => expect(serveModel).toHaveBeenCalledTimes(1));
    expect(serveModel.mock.calls[0]?.[0]).toMatchObject({ context_size: null });
    // The typed field is the one place to enter an exact count.
    expect(screen.queryByText('Exact context')).not.toBeInTheDocument();
  });

  it('refuses a typed context that is not a token count, with the reason', async () => {
    mount();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    await waitFor(() => expect(run).toBeEnabled());
    const typed = screen.getByRole('textbox', { name: 'Context length in tokens' });
    fireEvent.change(typed, { target: { value: '32k' } });
    const reason = 'Enter a whole number of tokens, or leave it empty for the engine default.';
    expect(screen.getByText(reason).closest('[role="status"]')).toHaveAttribute('id', typed.getAttribute('aria-describedby')?.split(' ')[0]);
    expect(typed).toHaveAttribute('aria-invalid', 'true');
    expect(screen.getByRole('slider', { name: 'Context length' })).toHaveAttribute('aria-valuetext', 'Not a token count');
    fireEvent.change(typed, { target: { value: '0' } });
    expect(screen.getByRole('slider', { name: 'Context length' })).toHaveAttribute('aria-valuetext', 'Zero tokens');
    expect(screen.getByText('Enter more than zero tokens, or leave it empty for the engine default.')).toBeInTheDocument();
    expect(run).toBeDisabled();
    fireEvent.change(typed, { target: { value: '32768' } });
    expect(screen.queryByText(reason)).not.toBeInTheDocument();
    expect(run).toBeEnabled();
  });

  it('holds Run without interrupting while a grouped count is being typed', async () => {
    mount();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    await waitFor(() => expect(run).toBeEnabled());
    const typed = screen.getByRole('textbox', { name: 'Context length in tokens' });
    const reason = 'Enter a whole number of tokens, or leave it empty for the engine default.';
    fireEvent.focus(typed);
    fireEvent.change(typed, { target: { value: '16,' } });
    expect(screen.queryByText(reason)).not.toBeInTheDocument();
    expect(typed).toHaveAttribute('aria-invalid', 'false');
    expect(run).toBeDisabled();
    // Left unfinished, the reason is given.
    fireEvent.blur(typed);
    expect(screen.getByText(reason)).toBeInTheDocument();
    expect(typed).toHaveAttribute('aria-invalid', 'true');
    fireEvent.focus(typed);
    fireEvent.change(typed, { target: { value: '16,384' } });
    expect(screen.queryByText(reason)).not.toBeInTheDocument();
    expect(run).toBeEnabled();
  });

  it('warns, without clamping, when the typed context passes the trained context', async () => {
    mount();
    const run = await screen.findByRole('button', { name: 'Run on llama.cpp' });
    await waitFor(() => expect(run).toBeEnabled());
    fireEvent.change(screen.getByRole('textbox', { name: 'Context length in tokens' }), { target: { value: '65536' } });
    expect(
      screen.getByText(`Longer than the 32K tokens (${formatTokenCount(32768)}) this model was trained on.`, { exact: false })
    ).toBeInTheDocument();
    expect(screen.getByRole('slider', { name: 'Context length' })).toHaveValue('5');
    expect(run).toBeEnabled();
    fireEvent.click(run);
    await waitFor(() => expect(serveModel).toHaveBeenCalledTimes(1));
    expect(serveModel.mock.calls[0]?.[0]).toMatchObject({ context_size: 65536 });
  });

  it('keeps a context typed as soon as the field appears', async () => {
    mount();
    // Type inside the waitFor callback: it runs on the DOM mutation right
    // after the field first commits, before that commit's effects flush,
    // which is the window an effect-based draft reset used to clobber.
    await waitFor(() => {
      fireEvent.change(screen.getByRole('textbox', { name: 'Context length in tokens' }), { target: { value: '12345' } });
    });
    // Let every pending effect of the preset selection run.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Run on llama.cpp' })).toBeEnabled());
    expect(screen.getByRole('textbox', { name: 'Context length in tokens' })).toHaveValue('12345');
  });

  it('starts a fresh draft when the placement switches to another preset', async () => {
    mount();
    const typed = await screen.findByRole('textbox', { name: 'Context length in tokens' });
    fireEvent.change(typed, { target: { value: '12345' } });
    fireEvent.click(screen.getByRole('radio', { name: 'CPU' }));
    await waitFor(() => expect(screen.getByRole('radio', { name: 'CPU' })).toBeChecked());
    expect(screen.getByRole('textbox', { name: 'Context length in tokens' })).toHaveValue('');
  });

  it('seeds the context from a running instance once and never over an edit', async () => {
    servingState.rows = [
      { model_id: 'llm/qwen', profile_id: 'gpu-preset', provider: 'llama_cpp', load_state: 'loaded', context_size: 16384 },
    ];
    const view = mountWithContainer();
    const typed = await screen.findByRole('textbox', { name: 'Context length in tokens' });
    await waitFor(() => expect(typed).toHaveValue('16384'));
    fireEvent.change(typed, { target: { value: '8192' } });
    servingState.rows = [
      { model_id: 'llm/qwen', profile_id: 'gpu-preset', provider: 'llama_cpp', load_state: 'loaded', context_size: 32768 },
    ];
    view.rerender(panel());
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(typed).toHaveValue('8192');
  });

  it('keeps an edit when a running instance appears after it', async () => {
    const view = mountWithContainer();
    const typed = await screen.findByRole('textbox', { name: 'Context length in tokens' });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Run on llama.cpp' })).toBeEnabled());
    fireEvent.change(typed, { target: { value: '8192' } });
    servingState.rows = [
      { model_id: 'llm/qwen', profile_id: 'gpu-preset', provider: 'llama_cpp', load_state: 'loaded', context_size: 32768 },
    ];
    view.rerender(panel());
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(typed).toHaveValue('8192');
  });

  it('keeps the slider on the last request while the field holds something else', async () => {
    mount();
    const typed = await screen.findByRole('textbox', { name: 'Context length in tokens' });
    const slider = screen.getByRole('slider', { name: 'Context length' });
    fireEvent.change(typed, { target: { value: '8192' } });
    expect(slider).toHaveValue('3');
    fireEvent.change(typed, { target: { value: '8192x' } });
    expect(slider).toHaveValue('3');
    fireEvent.change(typed, { target: { value: '' } });
    expect(slider).toHaveValue('0');
  });

  it('requests the stop under the thumb when it is chosen without moving', async () => {
    getRunOptions.mockResolvedValue({ success: true, options: options('fits', 1048576) });
    mount();
    const typed = await screen.findByRole('textbox', { name: 'Context length in tokens' });
    const slider = screen.getByRole('slider', { name: 'Context length' });
    fireEvent.change(typed, { target: { value: '100000' } });
    expect(slider).toHaveValue('7');
    // A right-click, or a release without a press on the slider, keeps the typed count.
    fireEvent.pointerDown(slider, { button: 2 });
    fireEvent.pointerUp(slider, { button: 2 });
    fireEvent.pointerUp(slider);
    expect(typed).toHaveValue('100000');
    fireEvent.pointerDown(slider, { button: 0 });
    fireEvent.pointerUp(slider, { button: 0 });
    expect(typed).toHaveValue('131072');
    // Choosing the stop the request already is leaves the entry as typed.
    fireEvent.change(typed, { target: { value: '131,072' } });
    fireEvent.pointerDown(slider, { button: 0 });
    fireEvent.pointerUp(slider, { button: 0 });
    expect(typed).toHaveValue('131,072');
  });

  it('marks a scale label only when the request is exactly that stop', async () => {
    const { container } = mountWithContainer();
    const typed = await screen.findByRole('textbox', { name: 'Context length in tokens' });
    const current = () => [...container.querySelectorAll('.ctx-scale span[data-current="true"]')].map((label) => label.textContent);
    expect(current()).toEqual(['Default']);
    fireEvent.change(typed, { target: { value: '4096' } });
    expect(current()).toEqual(['4K']);
    // Past the trained 32K the slider sits on 32K, but the request is not 32K.
    fireEvent.change(typed, { target: { value: '65536' } });
    expect(current()).toEqual([]);
    fireEvent.change(typed, { target: { value: 'abc' } });
    expect(current()).toEqual([]);
  });

  it('keeps Run disabled with the reason when no preset exists', async () => {
    profileState.profiles = [];
    mount();
    expect(await screen.findByText('Selected provider does not support this model artifact format')).toBeInTheDocument();
    expect(await screen.findByText(/This engine has no preset yet/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Run on llama.cpp' })).toBeDisabled();
  });

  describe('requests at once', () => {
    const plan = (slots: number, perRequest: number | null) => ({
      scope: 'per_run' as const,
      slots,
      source: 'pumas_default' as const,
      default_slots: 2,
      maximum: null,
      context_sharing: perRequest === null ? ('shared' as const) : ('per_request' as const),
      context_per_request: perRequest,
      kv_cache_tokens: perRequest === null ? null : perRequest * slots,
      description: 'Backend description of the slots.',
    });
    const withPlan = (slots: number, perRequest: number | null): ModelRunOptions => {
      const base = options('fits');
      return {
        ...base,
        providers: base.providers.map((entry) =>
          entry.provider === 'llama_cpp'
            ? {
                ...entry,
                parallel_requests: plan(slots, perRequest),
                placements: entry.placements.map((placement) => ({ ...placement, context_bytes: GIB })),
              }
            : entry
        ),
      };
    };

    beforeEach(() => {
      profileState.profiles = [{ ...preset('dedicated', 'gpu'), provider_mode: 'llama_cpp_dedicated' }];
    });

    it('show the backend plan, its per-request context, and send the typed count', async () => {
      getRunOptions.mockResolvedValue({ success: true, options: withPlan(2, 8192) });
      mount();
      const field = await screen.findByRole('textbox', { name: 'Requests at once' });
      expect(field).toHaveAttribute('placeholder', '2');
      expect(screen.getByText(/Each request can use 8K tokens/)).toBeInTheDocument();
      expect(screen.getByText(/Backend description of the slots\./)).toBeInTheDocument();
      expect(screen.getByText(/Includes 1(\.0)? GB of context for 2 requests at once\./)).toBeInTheDocument();
      // The run being set up is sent, so the backend answers for it.
      await waitFor(() =>
        expect(getRunOptions).toHaveBeenCalledWith('llm/qwen', expect.objectContaining({ profile_id: 'dedicated' }))
      );
      fireEvent.change(field, { target: { value: '3' } });
      await waitFor(
        () =>
          expect(getRunOptions).toHaveBeenLastCalledWith(
            'llm/qwen',
            expect.objectContaining({ profile_id: 'dedicated', parallel_requests: 3 })
          ),
        { timeout: 2000 }
      );
      const run = screen.getByRole('button', { name: 'Run on llama.cpp' });
      await waitFor(() => expect(run).toBeEnabled());
      fireEvent.click(run);
      await waitFor(() => expect(serveModel).toHaveBeenCalledTimes(1));
      expect(serveModel.mock.calls[0]?.[0]).toMatchObject({ profile_id: 'dedicated', parallel_requests: 3 });
    });

    it('holds Run with the reason when the count is not a whole number', async () => {
      getRunOptions.mockResolvedValue({ success: true, options: withPlan(2, null) });
      mount();
      const field = await screen.findByRole('textbox', { name: 'Requests at once' });
      expect(screen.getByText(/The requests share the context\./)).toBeInTheDocument();
      fireEvent.change(field, { target: { value: '0' } });
      expect(await screen.findByText(/at least 1/)).toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Run on llama.cpp' })).toBeDisabled();
    });

    it('are not offered when the backend gives no plan', async () => {
      profileState.profiles = [preset('gpu-preset', 'gpu')];
      mount();
      await screen.findByRole('button', { name: 'Run on llama.cpp' });
      expect(screen.queryByText('Requests at once')).not.toBeInTheDocument();
    });
  });
});
