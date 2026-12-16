import type {
  RuntimeDeviceMode,
  RuntimeProviderId,
  RuntimeProviderInfo,
  RuntimeProviderMode,
} from '../types/api-runtime-profiles';

/**
 * Presentation labels for runtime providers and their modes. What a provider
 * can run, how it places models and which request fields it accepts come
 * from the backend registry (`get_runtime_providers`); nothing here decides
 * capability. Unknown ids keep their raw name.
 */
const providerLabels: Partial<Record<RuntimeProviderId, string>> = {
  ollama: 'Ollama',
  llama_cpp: 'llama.cpp',
  torch: 'Torch',
  onnx_runtime: 'ONNX Runtime',
  trellis_cpp: 'trellis.cpp',
  sd_cpp: 'stable-diffusion.cpp',
  strata: 'Strata',
  basalt: 'Basalt',
};

const modeLabels: Partial<Record<RuntimeProviderMode, string>> = {
  ollama_serve: 'Serve',
  llama_cpp_router: 'Router',
  llama_cpp_dedicated: 'Dedicated',
  onnx_serve: 'Serve',
  torch_serve: 'Serve',
  trellis_serve: 'Serve',
  sd_serve: 'Serve',
  strata_serve: 'Serve',
  basalt_serve: 'Serve',
};

const deviceModeLabels: Record<RuntimeDeviceMode, string> = {
  auto: 'Auto',
  cpu: 'CPU',
  gpu: 'GPU',
  hybrid: 'Hybrid',
  specific_device: 'Specific device',
};

export function providerLabel(provider: RuntimeProviderId): string {
  return providerLabels[provider] ?? provider;
}

export function modeLabel(mode: RuntimeProviderMode): string {
  return modeLabels[mode] ?? mode;
}

export function deviceModeLabel(mode: RuntimeDeviceMode): string {
  return deviceModeLabels[mode];
}

/** Whether the provider places model layers on the GPU in any of its modes. */
export function providerPlacesGpuLayers(providerInfo: RuntimeProviderInfo | undefined): boolean {
  return Boolean(providerInfo?.request_controls.some((entry) => entry.controls.includes('gpu_layers')));
}
