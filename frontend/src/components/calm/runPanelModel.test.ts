import { describe, expect, it } from 'vitest';
import type { ProviderRunOption, RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import { testRuntimeProvider } from '../../test/runtimeProviders';
import {
  buildServingConfig,
  contextScalePositions,
  contextSteps,
  exceedsTrainedContext,
  initialProfileFor,
  nearestStepPosition,
  parseContextEntry,
  parseParallelEntry,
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
  parallelRequests: '3',
  keepLoaded: false,
  modelAlias: ' alias ',
};

describe('request controls', () => {
  it('come from the backend descriptor for the preset’s mode', () => {
    const llama = testRuntimeProvider('llama_cpp');
    expect([...requestControlsFor(llama, profile({}))]).toEqual(['context_size']);
    expect(requestControlsFor(llama, profile({ provider_mode: 'llama_cpp_dedicated' })).has('gpu_layers')).toBe(true);
    expect(requestControlsFor(testRuntimeProvider('onnx_runtime'), profile({ provider: 'onnx_runtime', provider_mode: 'onnx_serve' })).size).toBe(0);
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

  it('send the typed context exactly, grouping removed, and nothing for the default', () => {
    const router = profile({});
    const controls = runControls(requestControlsFor(testRuntimeProvider('llama_cpp'), router), draft.deviceMode);
    expect(buildServingConfig(router, { ...draft, contextSize: '1,048,576' }, controls)?.context_size).toBe(1048576);
    expect(buildServingConfig(router, { ...draft, contextSize: ' 100000 ' }, controls)?.context_size).toBe(100000);
    expect(buildServingConfig(router, { ...draft, contextSize: '' }, controls)?.context_size).toBeNull();
  });

  it('build no request from a refused context rather than the engine default', () => {
    const router = profile({});
    const controls = runControls(requestControlsFor(testRuntimeProvider('llama_cpp'), router), draft.deviceMode);
    expect(buildServingConfig(router, { ...draft, contextSize: 'abc' }, controls)).toBeNull();
    expect(buildServingConfig(router, { ...draft, contextSize: '1,048,' }, controls)).toBeNull();
    // An engine that takes no context per load ignores the field.
    const onnx = profile({ provider: 'onnx_runtime', provider_mode: 'onnx_serve' });
    const none = runControls(requestControlsFor(testRuntimeProvider('onnx_runtime'), onnx), 'gpu');
    expect(buildServingConfig(onnx, { ...draft, contextSize: 'abc' }, none)?.context_size).toBeNull();
  });
});

describe('parallel requests', () => {
  it('are sent only where the backend lists the control', () => {
    const llama = testRuntimeProvider('llama_cpp');
    const dedicated = profile({ provider_mode: 'llama_cpp_dedicated' });
    const perRun = runControls(requestControlsFor(llama, dedicated), 'gpu');
    expect(perRun.parallelRequests).toBe(true);
    expect(buildServingConfig(dedicated, draft, perRun)?.parallel_requests).toBe(3);
    expect(buildServingConfig(dedicated, { ...draft, parallelRequests: '' }, perRun)?.parallel_requests).toBeNull();
    // The router's slots belong to its preset: a typed count is not sent.
    const router = profile({});
    const preset = runControls(requestControlsFor(llama, router), 'gpu');
    expect(preset.parallelRequests).toBe(false);
    expect(buildServingConfig(router, draft, preset)?.parallel_requests).toBeNull();
  });

  it('refuse what is not a count of at least one, and build no request from it', () => {
    expect(parseParallelEntry('')).toEqual({ kind: 'default' });
    expect(parseParallelEntry(' 4 ')).toEqual({ kind: 'count', count: 4 });
    for (const text of ['0', '-1', '1.5', 'two']) {
      expect(parseParallelEntry(text).kind).toBe('invalid');
    }
    // The runtime's most, from the backend's plan.
    expect(parseParallelEntry('8', 8)).toEqual({ kind: 'count', count: 8 });
    expect(parseParallelEntry('9', 8)).toEqual({
      kind: 'invalid',
      reason: 'This engine serves at most 8 requests at once.',
    });
    const dedicated = profile({ provider_mode: 'llama_cpp_dedicated' });
    const controls = runControls(requestControlsFor(testRuntimeProvider('llama_cpp'), dedicated), 'gpu');
    expect(buildServingConfig(dedicated, { ...draft, parallelRequests: '0' }, controls)).toBeNull();
  });
});

describe('placement choices', () => {
  it('offer every device mode when the request may choose, ordered GPU, split, CPU', () => {
    const choices = placementChoices({ ...testRuntimeProvider('llama_cpp'), device_modes: ['auto', 'cpu', 'gpu', 'hybrid'] }, [], 'llama_cpp', true);
    expect(choices.map((choice) => choice.mode)).toEqual(['gpu', 'hybrid', 'cpu', 'auto']);
  });

  it('otherwise offer one choice per preset placement, switching preset', () => {
    const profiles = [
      profile({ profile_id: 'cpu', device: { mode: 'cpu' } }),
      profile({ profile_id: 'gpu', device: { mode: 'gpu' } }),
      profile({ profile_id: 'gpu-2', device: { mode: 'gpu' } }),
      profile({ profile_id: 'other', provider: 'torch', device: { mode: 'hybrid' } }),
    ];
    expect(placementChoices(testRuntimeProvider('llama_cpp'), profiles, 'llama_cpp', false)).toEqual([
      { mode: 'gpu', profileId: 'gpu' },
      { mode: 'cpu', profileId: 'cpu' },
    ]);
  });
});

describe('initial preset and block reasons', () => {
  const llama = testRuntimeProvider('llama_cpp');
  const profiles = [profile({ profile_id: 'a' }), profile({ profile_id: 'b' }), profile({ profile_id: 'c', provider: 'torch' })];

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
      parallel_requests: null,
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

  it('reaches a 1M trained context, and a non-power-of-two one, without a fixed ceiling', () => {
    const million = contextSteps(1048576);
    expect(million).toHaveLength(10);
    expect(million.at(0)).toBe(2048);
    expect(million.at(-1)).toBe(1048576);
    expect(contextSteps(1000000).slice(-2)).toEqual([524288, 1000000]);
  });
});

describe('nearestStepPosition', () => {
  const steps = contextSteps(1048576);

  it('puts a step value on its own stop', () => {
    expect(nearestStepPosition(steps, 2048)).toBe(1);
    expect(nearestStepPosition(steps, 1048576)).toBe(steps.length);
  });

  it('moves a typed count to the nearest stop on the doubling scale', () => {
    // 100,000 lies between 64K and 128K, nearer 128K in ratio.
    expect(steps[nearestStepPosition(steps, 100000) - 1]).toBe(131072);
    expect(steps[nearestStepPosition(steps, 70000) - 1]).toBe(65536);
    expect(nearestStepPosition(steps, 512)).toBe(1);
    expect(nearestStepPosition(steps, 4_000_000)).toBe(steps.length);
  });
});

describe('contextScalePositions', () => {
  it('labels every stop when there are few', () => {
    expect(contextScalePositions(4)).toEqual([0, 1, 2, 3, 4]);
  });

  it('labels a readable subset with both ends for a 1M context', () => {
    const positions = contextScalePositions(contextSteps(1048576).length);
    expect(positions).toEqual([0, 3, 6, 10]);
  });

  it('keeps a full stride before the last label when it thins them', () => {
    // 128K (also the fallback ceiling) and 512K have odd step counts.
    expect(contextScalePositions(7)).toEqual([0, 2, 4, 7]);
    expect(contextScalePositions(9)).toEqual([0, 3, 6, 9]);
    for (let count = 5; count <= 24; count += 1) {
      const positions = contextScalePositions(count);
      const stride = Math.ceil(count / 4);
      expect(positions.length).toBeLessThanOrEqual(5);
      expect(positions[0]).toBe(0);
      expect(positions.at(-1)).toBe(count);
      const gaps = positions.slice(1).map((position, index) => position - (positions[index] ?? 0));
      expect(Math.min(...gaps)).toBeGreaterThanOrEqual(stride);
    }
  });

  it('leaves more than a stride before a long end label', () => {
    // A 200,000-token ceiling has 8 steps; 3,000,000 has 12.
    expect(contextSteps(200000)).toHaveLength(8);
    expect(contextScalePositions(8)).toEqual([0, 2, 4, 6, 8]);
    expect(contextScalePositions(8, true)).toEqual([0, 2, 4, 8]);
    expect(contextScalePositions(12, true)).toEqual([0, 3, 6, 12]);
    // 1,010,000 already has room before its end.
    expect(contextScalePositions(10, true)).toEqual([0, 3, 6, 10]);
    for (let count = 5; count <= 24; count += 1) {
      const positions = contextScalePositions(count, true);
      const last = positions.at(-1) ?? 0;
      expect(last - (positions.at(-2) ?? 0)).toBeGreaterThan(Math.ceil(count / 4));
    }
  });
});

function invalidReason(text: string): string | null {
  const entry = parseContextEntry(text);
  return entry.kind === 'invalid' ? entry.reason : null;
}

describe('parseContextEntry', () => {
  it('reads empty as the engine default and digits, with grouping, as tokens', () => {
    expect(parseContextEntry('')).toEqual({ kind: 'default' });
    expect(parseContextEntry('   ')).toEqual({ kind: 'default' });
    expect(parseContextEntry('8192')).toEqual({ kind: 'tokens', tokens: 8192 });
    expect(parseContextEntry('1,048,576')).toEqual({ kind: 'tokens', tokens: 1048576 });
    expect(parseContextEntry('1_048_576')).toEqual({ kind: 'tokens', tokens: 1048576 });
    expect(parseContextEntry(' 1 048 576 ')).toEqual({ kind: 'tokens', tokens: 1048576 });
  });

  it('refuses what is not a positive whole count, with the reason', () => {
    for (const text of ['abc', '1.5', '-4096', '32k', '1e6', '1,5', '8,19,2', '1 0', '1,048576', '1,048_576']) {
      expect(parseContextEntry(text).kind).toBe('invalid');
      expect(invalidReason(text)).toMatch(/whole number of tokens/);
    }
    expect(invalidReason('0')).toMatch(/more than zero/);
  });

  it('marks a grouped count cut short as incomplete, and nothing else', () => {
    const incomplete = (text: string) => {
      const entry = parseContextEntry(text);
      return entry.kind === 'invalid' && entry.incomplete;
    };
    for (const text of ['1,', '1,0', '1,04', '1,048,', '1,048,5', '1_048_', '1,5']) {
      expect(incomplete(text)).toBe(true);
    }
    for (const text of ['abc', '1.5', '32k', '8,19,2', '1,048_5', '1234,', '0']) {
      expect(incomplete(text)).toBe(false);
    }
  });

  it('refuses a count the run request cannot carry instead of clamping it', () => {
    expect(parseContextEntry('4294967295')).toEqual({ kind: 'tokens', tokens: 4294967295 });
    expect(invalidReason('4294967296')).toMatch(/cannot carry more/);
  });
});

describe('exceedsTrainedContext', () => {
  it('flags a request past the model header and nothing when the header is silent', () => {
    expect(exceedsTrainedContext(1048577, 1048576)).toBe(true);
    expect(exceedsTrainedContext(1048576, 1048576)).toBe(false);
    expect(exceedsTrainedContext(4_000_000, null)).toBe(false);
    expect(exceedsTrainedContext(null, 8192)).toBe(false);
  });
});
