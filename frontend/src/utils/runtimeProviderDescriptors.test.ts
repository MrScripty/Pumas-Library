import { describe, expect, it } from 'vitest';
import { testRuntimeProvider } from '../test/runtimeProviders';
import { deviceModeLabel, modeLabel, providerLabel, providerPlacesGpuLayers } from './runtimeProviderDescriptors';

describe('runtime provider labels', () => {
  it('names known providers and modes and keeps unknown ids as given', () => {
    expect(providerLabel('ollama')).toBe('Ollama');
    expect(providerLabel('llama_cpp')).toBe('llama.cpp');
    expect(providerLabel('onnx_runtime')).toBe('ONNX Runtime');
    expect(providerLabel('trellis_cpp')).toBe('trellis.cpp');
    expect(providerLabel('basalt')).toBe('Basalt');
    expect(providerLabel('future_engine' as never)).toBe('future_engine');
    expect(modeLabel('llama_cpp_dedicated')).toBe('Dedicated');
    expect(modeLabel('onnx_serve')).toBe('Serve');
    expect(modeLabel('basalt_serve')).toBe('Serve');
    expect(deviceModeLabel('specific_device')).toBe('Specific device');
  });

  it('reads GPU layer placement from the backend request controls', () => {
    expect(providerPlacesGpuLayers(testRuntimeProvider('llama_cpp'))).toBe(true);
    expect(providerPlacesGpuLayers(testRuntimeProvider('ollama'))).toBe(false);
    expect(providerPlacesGpuLayers(testRuntimeProvider('onnx_runtime'))).toBe(false);
    expect(providerPlacesGpuLayers(undefined)).toBe(false);
  });
});
