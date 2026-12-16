import { ValidationError } from '../../errors';
import { describe, expect, it } from 'vitest';
import type { RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import type { ServedModelStatus } from '../../types/api-serving';
import { TEST_RUNTIME_PROVIDERS } from '../../test/runtimeProviders';
import { engineMemory, engineStateText, projectEngines, servedMemoryPool } from './engines';

function profile(id: string, provider: RuntimeProfileConfig['provider']): RuntimeProfileConfig {
  return {
    profile_id: id,
    provider,
    provider_mode: provider === 'llama_cpp' ? 'llama_cpp_router' : 'ollama_serve',
    management_mode: 'managed',
    name: id,
    enabled: true,
    device: { mode: 'gpu' },
    scheduler: { auto_load: true },
  };
}

function served(overrides: Partial<ServedModelStatus>): ServedModelStatus {
  return {
    model_id: 'llm/a',
    provider: 'llama_cpp',
    profile_id: 'llama',
    load_state: 'loaded',
    device_mode: 'gpu',
    keep_loaded: true,
    ...overrides,
  };
}

describe('projectEngines', () => {
  const base = {
    providers: TEST_RUNTIME_PROVIDERS,
    profiles: [profile('llama', 'llama_cpp')],
    statuses: [],
    servedModels: [],
    installedVersionsByAppId: { 'llama-cpp': ['b1'], ollama: [] },
    legacyIconStates: {},
    theme: 'dark' as const,
  };

  it('lists every registered provider in registry order with the name and image the backend gives', () => {
    const engines = projectEngines(base);
    expect(engines.map((engine) => engine.provider)).toEqual(['ollama', 'llama_cpp', 'onnx_runtime', 'torch']);
    expect(engines.map((engine) => engine.name)).toEqual(['Ollama', 'llama.cpp', 'ONNX Runtime', 'Torch']);
    expect(engines[1]?.description).toBe('Native GGUF runtime and OpenAI-compatible model server');
    expect(engines.map((engine) => engine.iconSrc)).toEqual([
      './ollama-icon.svg',
      './llama-cpp-icon.svg',
      './onnx-runtime-icon.svg',
      './torch-icon.svg',
    ]);
  });

  it('draws a monogram for an engine without an image and names an unnamed one by its app id', () => {
    const [llama] = TEST_RUNTIME_PROVIDERS.filter((entry) => entry.provider === 'llama_cpp');
    if (!llama) throw new ValidationError('missing llama.cpp provider', 'engines');
    const { engine_image: _image, ...imageless } = llama;
    const [engine] = projectEngines({
      ...base,
      providers: [{ ...imageless, display_name: '', description: ' ' }],
    });
    expect(engine?.iconSrc).toBeNull();
    expect(engine?.name).toBe('llama-cpp');
    expect(engine?.description).toBeNull();
  });

  it("shows a plugin's dark image on the dark theme and its image otherwise", () => {
    const [llama] = TEST_RUNTIME_PROVIDERS.filter((entry) => entry.provider === 'llama_cpp');
    if (!llama) throw new ValidationError('missing llama.cpp provider', 'engines');
    const themed = { ...llama, engine_image: 'two-tone-icon.svg', engine_image_dark: 'two-tone-icon-dark.svg' };
    const iconFor = (descriptor: typeof llama, theme: 'light' | 'dark') =>
      projectEngines({ ...base, providers: [descriptor], theme })[0]?.iconSrc;
    expect(iconFor(themed, 'dark')).toBe('./two-tone-icon-dark.svg');
    expect(iconFor(themed, 'light')).toBe('./two-tone-icon.svg');
    // Without a dark image, or with one that is not a shipped file name, both
    // themes show the image; without either, the monogram.
    expect(iconFor(llama, 'dark')).toBe('./llama-cpp-icon.svg');
    expect(iconFor({ ...themed, engine_image_dark: '../dark.svg' }, 'dark')).toBe('./two-tone-icon.svg');
    const { engine_image: _image, ...imageless } = llama;
    expect(iconFor(imageless, 'dark')).toBeNull();
    expect(iconFor(imageless, 'light')).toBeNull();
  });

  it('derives state from installed versions, preset statuses and the shell-started process', () => {
    expect(projectEngines(base).map((engine) => engine.state)).toEqual(['missing', 'stopped', 'stopped', 'stopped']);
    const running = projectEngines({ ...base, statuses: [{ profile_id: 'llama', state: 'running', endpoint_url: 'http://x' }] });
    expect(running[1]?.state).toBe('running');
    expect(running[1]?.endpointUrl).toBe('http://x');
    const failed = projectEngines({ ...base, statuses: [{ profile_id: 'llama', state: 'failed', last_error: 'port busy' }] });
    expect(failed[1]?.state).toBe('error');
    expect(failed[1]?.pip).toBe('error');
    expect(failed[1]?.lastError).toBe('port busy');
    const legacy = projectEngines({ ...base, legacyIconStates: { ollama: 'running' } });
    expect(legacy[0]?.state).toBe('running');
  });

  it('keeps only active served rows, shows the loaded dot and treats a loaded model as running', () => {
    const engines = projectEngines({
      ...base,
      servedModels: [served({}), served({ model_id: 'llm/b', load_state: 'failed' })],
    });
    expect(engines[1]?.served.map((row) => row.model_id)).toEqual(['llm/a']);
    expect(engines[1]?.pip).toBe('loaded');
    const llama = engines[1];
    if (!llama) throw new ValidationError('missing llama.cpp engine', 'engines');
    expect(engineStateText(llama)).toBe('Running, 1 loaded');
  });
});

describe('served memory attribution', () => {
  it('attributes reported memory only for single-device placements', () => {
    expect(servedMemoryPool(served({ memory_bytes: 10 }))).toBe('vram');
    expect(servedMemoryPool(served({ memory_bytes: 10, device_mode: 'cpu' }))).toBe('ram');
    expect(servedMemoryPool(served({ memory_bytes: 10, device_mode: 'hybrid' }))).toBeNull();
    expect(servedMemoryPool(served({ memory_bytes: 10, device_mode: 'auto' }))).toBeNull();
    expect(servedMemoryPool(served({ memory_bytes: null }))).toBeNull();
    expect(servedMemoryPool(served({ memory_bytes: 10, load_state: 'loading' }))).toBeNull();
  });

  it('sums an engine’s attributed memory per pool', () => {
    const [, llama] = projectEngines({
      providers: TEST_RUNTIME_PROVIDERS,
      profiles: [],
      statuses: [],
      servedModels: [served({ memory_bytes: 4 }), served({ model_id: 'llm/b', memory_bytes: 3, device_mode: 'cpu' })],
      installedVersionsByAppId: {},
      legacyIconStates: {},
      theme: 'dark',
    });
    if (!llama) throw new ValidationError('missing llama.cpp engine', 'engines');
    expect(engineMemory(llama)).toEqual({ vramBytes: 4, ramBytes: 3 });
  });
});
