import { describe, expect, it } from 'vitest';
import { TEST_RUNTIME_PROVIDERS, testRuntimeProvider } from '../test/runtimeProviders';
import { deviceModeLabel, modeLabel, providerLabel, providerPlacesGpuLayers } from './runtimeProviderDescriptors';

describe('runtime provider labels', () => {
  it('names providers and modes as the backend describes them', () => {
    const renamed = [{ ...testRuntimeProvider('onnx_runtime'), display_name: 'ONNX (renamed)' }];
    expect(providerLabel(TEST_RUNTIME_PROVIDERS, 'llama_cpp')).toBe('llama.cpp');
    expect(providerLabel(TEST_RUNTIME_PROVIDERS, 'onnx_runtime')).toBe('ONNX Runtime');
    expect(providerLabel(renamed, 'onnx_runtime')).toBe('ONNX (renamed)');
    const llama = testRuntimeProvider('llama_cpp');
    expect(modeLabel(llama, 'llama_cpp_dedicated')).toBe('Dedicated');
    expect(modeLabel({ ...llama, provider_mode_labels: [{ provider_mode: 'llama_cpp_router', label: 'Shared' }] },
      'llama_cpp_router')).toBe('Shared');
    expect(deviceModeLabel('specific_device')).toBe('Specific device');
  });

  it('keeps raw ids for providers and modes the backend does not describe', () => {
    expect(providerLabel(TEST_RUNTIME_PROVIDERS, 'basalt')).toBe('basalt');
    expect(providerLabel(null, 'llama_cpp')).toBe('llama_cpp');
    expect(providerLabel(TEST_RUNTIME_PROVIDERS, 'future_engine' as never)).toBe('future_engine');
    expect(modeLabel(testRuntimeProvider('onnx_runtime'), 'basalt_serve')).toBe('basalt_serve');
    expect(modeLabel(null, 'onnx_serve')).toBe('onnx_serve');
  });

  it('reads GPU layer placement from the backend request controls', () => {
    expect(providerPlacesGpuLayers(testRuntimeProvider('llama_cpp'))).toBe(true);
    expect(providerPlacesGpuLayers(testRuntimeProvider('onnx_runtime'))).toBe(false);
    expect(providerPlacesGpuLayers(testRuntimeProvider('onnx_runtime'))).toBe(false);
    expect(providerPlacesGpuLayers(undefined)).toBe(false);
  });
});
