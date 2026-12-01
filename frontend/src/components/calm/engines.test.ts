import { ValidationError } from '../../errors';
import { describe, expect, it } from 'vitest';
import type { RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import type { ServedModelStatus } from '../../types/api-serving';
import { TEST_RUNTIME_PROVIDERS } from '../../test/runtimeProviders';
import { decodePluginInfo, engineMemory, engineStateText, projectEngines, servedMemoryPool } from './engines';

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
    plugins: decodePluginInfo({ plugins: [{ id: 'llama-cpp', displayName: 'llama.cpp', description: 'GGUF runtime' }] }),
    profiles: [profile('llama', 'llama_cpp')],
    statuses: [],
    servedModels: [],
    installedVersionsByAppId: { 'llama-cpp': ['b1'], ollama: [] },
    legacyIconStates: {},
  };

  it('lists every registered provider in registry order with its manifest name or app id', () => {
    const engines = projectEngines(base);
    expect(engines.map((engine) => engine.provider)).toEqual(['ollama', 'llama_cpp', 'onnx_runtime', 'torch']);
    expect(engines[1]?.name).toBe('llama.cpp');
    expect(engines[1]?.description).toBe('GGUF runtime');
    expect(engines[0]?.name).toBe('ollama');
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

  it('keeps only active served rows and shows the loaded dot for loaded ones', () => {
    const engines = projectEngines({
      ...base,
      statuses: [{ profile_id: 'llama', state: 'running' }],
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
      plugins: new Map(),
      profiles: [],
      statuses: [],
      servedModels: [served({ memory_bytes: 4 }), served({ model_id: 'llm/b', memory_bytes: 3, device_mode: 'cpu' })],
      installedVersionsByAppId: {},
      legacyIconStates: {},
    });
    if (!llama) throw new ValidationError('missing llama.cpp engine', 'engines');
    expect(engineMemory(llama)).toEqual({ vramBytes: 4, ramBytes: 3 });
  });
});

describe('decodePluginInfo', () => {
  it('reads valid manifests and skips malformed entries', () => {
    const plugins = decodePluginInfo({
      plugins: [{ id: 'a', displayName: 'A' }, { id: 1, displayName: 'B' }, { id: 'c', displayName: ' ' }, null],
    });
    expect([...plugins.keys()]).toEqual(['a']);
    expect(decodePluginInfo(null).size).toBe(0);
    expect(decodePluginInfo({ plugins: 'no' }).size).toBe(0);
  });
});
