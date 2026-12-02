import { describe, expect, it } from 'vitest';
import type { ProviderRunOption, RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import { testRuntimeProvider } from '../../test/runtimeProviders';
import {
  buildServingConfig,
  contextSteps,
  initialProfileFor,
  placementChoices,
  requestControlsFor,
  runControls,
  serveBlockReason,
  type RunDraft,
} from './runPanelModel';

function profile(overrides: Partial<RuntimeProfileConfig>): RuntimeProfileConfig {
  return {
    profile_id: 'p',
    provider: 'llama_cpp',
    provider_mode: 'llama_cpp_router',
    management_mode: 'managed',
    name: 'P',
    enabled: true,
    device: { mode: 'gpu' },
    scheduler: { auto_load: true },
    ...overrides,
  };
}

const draft: RunDraft = {
  deviceMode: 'cpu',
  deviceId: 'cuda:1',
  gpuLayers: '12',
  tensorSplit: '1,1',
  contextSize: '8192',
  keepLoaded: false,
  modelAlias: ' alias ',
};

describe('request controls', () => {
  it('come from the backend descriptor for the preset’s mode', () => {
    const llama = testRuntimeProvider('llama_cpp');
    expect([...requestControlsFor(llama, profile({}))]).toEqual(['context_size']);
    expect(requestControlsFor(llama, profile({ provider_mode: 'llama_cpp_dedicated' })).has('gpu_layers')).toBe(true);
    expect(requestControlsFor(testRuntimeProvider('ollama'), profile({ provider: 'ollama', provider_mode: 'ollama_serve' })).size).toBe(0);
    expect(requestControlsFor(undefined, profile({})).size).toBe(0);
  });

  it('build a request that leaves preset-owned fields unset', () => {
    const router = profile({});
    const routerConfig = buildServingConfig(router, draft, runControls(requestControlsFor(testRuntimeProvider('llama_cpp'), router), draft.deviceMode));
    expect(routerConfig).toMatchObject({
      device_mode: 'gpu',
      device_id: null,
      gpu_layers: null,
      tensor_split: null,
      context_size: 8192,
      keep_loaded: false,
      model_alias: 'alias',
    });
    const dedicated = profile({ provider_mode: 'llama_cpp_dedicated' });
    const controls = runControls(requestControlsFor(testRuntimeProvider('llama_cpp'), dedicated), 'gpu');
    expect(buildServingConfig(dedicated, { ...draft, deviceMode: 'gpu' }, controls)).toMatchObject({
      device_mode: 'gpu',
      gpu_layers: 12,
      tensor_split: [1, 1],
    });
    expect(buildServingConfig(undefined, draft, controls)).toBeNull();
  });
});

describe('placement choices', () => {
  it('offer every device mode when the request may choose, ordered GPU, split, CPU', () => {
    const choices = placementChoices(testRuntimeProvider('ollama'), [], 'ollama', true);
    expect(choices.map((choice) => choice.mode)).toEqual(['gpu', 'hybrid', 'cpu', 'auto']);
  });

  it('otherwise offer one choice per preset placement, switching preset', () => {
    const profiles = [
      profile({ profile_id: 'cpu', device: { mode: 'cpu' } }),
      profile({ profile_id: 'gpu', device: { mode: 'gpu' } }),
      profile({ profile_id: 'gpu-2', device: { mode: 'gpu' } }),
      profile({ profile_id: 'other', provider: 'ollama', device: { mode: 'hybrid' } }),
    ];
    expect(placementChoices(testRuntimeProvider('llama_cpp'), profiles, 'llama_cpp', false)).toEqual([
      { mode: 'gpu', profileId: 'gpu' },
      { mode: 'cpu', profileId: 'cpu' },
    ]);
  });
});

describe('initial preset and block reasons', () => {
  const llama = testRuntimeProvider('llama_cpp');
  const profiles = [profile({ profile_id: 'a' }), profile({ profile_id: 'b' }), profile({ profile_id: 'c', provider: 'ollama' })];

  it('prefers the saved route, then a running preset, then the default', () => {
    const pick = (overrides: Partial<Parameters<typeof initialProfileFor>[0]>) =>
      initialProfileFor({ provider: 'llama_cpp', modelId: 'm', profiles, statuses: [], routes: [], defaultProfileId: null, descriptor: llama, ...overrides })?.profile_id;
    expect(pick({ routes: [{ provider: 'llama_cpp', model_id: 'm', profile_id: 'b', auto_load: true }] })).toBe('b');
    expect(pick({ statuses: [{ profile_id: 'b', state: 'running' }] })).toBe('b');
    expect(pick({})).toBe('a');
    expect(pick({ provider: 'onnx_runtime' })).toBeUndefined();
  });

  it('carries the backend refusal and explains a preset that cannot start itself', () => {
    const refused: ProviderRunOption = {
      provider: 'onnx_runtime',
      runnable: false,
      refusal: { code: 'invalid_format', severity: 'non_critical', message: 'no onnx here' },
      placements: [],
    };
    const base = { profileError: null, profilesLoading: false, statuses: [], descriptor: llama };
    expect(serveBlockReason({ ...base, profile: profiles[0], runOption: refused })).toBe('no onnx here');
    expect(serveBlockReason({ ...base, profile: undefined, runOption: undefined })).toMatch(/no preset/);
    expect(serveBlockReason({ ...base, profile: profiles[0], runOption: undefined })).toBeNull();
    const external = profile({ management_mode: 'external' });
    expect(serveBlockReason({ ...base, profile: external, runOption: undefined })).toMatch(/Start this engine/);
  });
});

describe('contextSteps', () => {
  it('doubles up to the trained context and ends on it', () => {
    expect(contextSteps(12000)).toEqual([2048, 4096, 8192, 12000]);
    expect(contextSteps(8192)).toEqual([2048, 4096, 8192]);
    expect(contextSteps(null).at(-1)).toBe(131072);
  });
});
