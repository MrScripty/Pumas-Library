import type {
  RuntimeDeviceMode,
  RuntimeProviderId,
  RuntimeProviderMode,
} from '../types/api-runtime-profiles';
import type { ModelCategory, ModelInfo } from '../types/apps';

/**
 * Presentation facts for a runtime provider. The runtime app id, provider
 * modes, device modes and management modes come from the backend registry
 * (`useRuntimeProviders`), not from here.
 */
export interface RuntimeProviderDescriptor {
  id: RuntimeProviderId;
  label: string;
  compatibleExecutableFormats: string[];
  dedicatedPlacementModes: RuntimeProviderMode[];
  supportsGpuLayers: boolean;
  supportsTensorSplit: boolean;
  supportsContextSize: boolean;
  defaultContextSize: string | null;
  canLaunchOnServe: boolean;
  requiresSavedRouteForImplicitServe: boolean;
}

export const runtimeProviderDescriptors: Record<RuntimeProviderId, RuntimeProviderDescriptor> = {
  ollama: {
    id: 'ollama',
    label: 'Ollama',
    compatibleExecutableFormats: ['gguf'],
    dedicatedPlacementModes: [],
    supportsGpuLayers: false,
    supportsTensorSplit: false,
    supportsContextSize: false,
    defaultContextSize: null,
    canLaunchOnServe: false,
    requiresSavedRouteForImplicitServe: false,
  },
  llama_cpp: {
    id: 'llama_cpp',
    label: 'llama.cpp',
    compatibleExecutableFormats: ['gguf'],
    dedicatedPlacementModes: ['llama_cpp_dedicated'],
    supportsGpuLayers: true,
    supportsTensorSplit: true,
    supportsContextSize: true,
    defaultContextSize: '4096',
    canLaunchOnServe: true,
    requiresSavedRouteForImplicitServe: false,
  },
  torch: {
    id: 'torch',
    label: 'Torch',
    compatibleExecutableFormats: ['safetensors'],
    dedicatedPlacementModes: [],
    supportsGpuLayers: false,
    supportsTensorSplit: false,
    supportsContextSize: false,
    defaultContextSize: null,
    canLaunchOnServe: true,
    requiresSavedRouteForImplicitServe: true,
  },
  onnx_runtime: {
    id: 'onnx_runtime',
    label: 'ONNX Runtime',
    compatibleExecutableFormats: ['onnx'],
    dedicatedPlacementModes: [],
    supportsGpuLayers: false,
    supportsTensorSplit: false,
    supportsContextSize: false,
    defaultContextSize: null,
    canLaunchOnServe: false,
    requiresSavedRouteForImplicitServe: true,
  },
  trellis_cpp: {
    id: 'trellis_cpp',
    label: 'trellis.cpp',
    compatibleExecutableFormats: ['gguf'],
    dedicatedPlacementModes: [],
    supportsGpuLayers: false,
    supportsTensorSplit: false,
    supportsContextSize: false,
    defaultContextSize: null,
    canLaunchOnServe: true,
    requiresSavedRouteForImplicitServe: true,
  },
};

const modeLabels: Record<RuntimeProviderMode, string> = {
  ollama_serve: 'Serve',
  llama_cpp_router: 'Router',
  llama_cpp_dedicated: 'Dedicated',
  onnx_serve: 'Serve',
  torch_serve: 'Serve',
  trellis_serve: 'Serve',
};

const deviceModeLabels: Record<RuntimeDeviceMode, string> = {
  auto: 'Auto',
  cpu: 'CPU',
  gpu: 'GPU',
  hybrid: 'Hybrid',
  specific_device: 'Specific device',
};

export function getRuntimeProviderDescriptor(
  provider: RuntimeProviderId
): RuntimeProviderDescriptor {
  return runtimeProviderDescriptors[provider];
}

export function providerLabel(provider: RuntimeProviderId): string {
  return getRuntimeProviderDescriptor(provider).label;
}

export function modeLabel(mode: RuntimeProviderMode): string {
  return modeLabels[mode];
}

export function deviceModeLabel(mode: RuntimeDeviceMode): string {
  return deviceModeLabels[mode];
}

export function modelHasExecutableFormat(model: ModelInfo, formats: string[]): boolean {
  const normalizedFormats = new Set(formats.map((format) => format.toLowerCase()));
  const artifactNames = [
    model.path,
    model.selectedArtifactId,
    model.downloadArtifactId,
    model.downloadSelectedArtifactId,
    ...(model.selectedArtifactFiles ?? []),
  ];

  return (
    normalizedFormats.has(normalized(model.primaryFormat)) ||
    normalizedFormats.has(normalized(model.format)) ||
    artifactNames.some((artifactName) => {
      const normalizedArtifactName = normalized(artifactName);
      return [...normalizedFormats].some((format) => normalizedArtifactName.endsWith(`.${format}`));
    })
  );
}

export function isModelCompatibleWithProvider(
  model: ModelInfo,
  provider: RuntimeProviderId
): boolean {
  return modelHasExecutableFormat(
    model,
    getRuntimeProviderDescriptor(provider).compatibleExecutableFormats
  );
}

export function filterProviderCompatibleModelGroups(
  modelGroups: ModelCategory[],
  provider: RuntimeProviderId
): ModelCategory[] {
  return modelGroups
    .map((group) => ({
      ...group,
      models: group.models.filter((model) => isModelCompatibleWithProvider(model, provider)),
    }))
    .filter((group) => group.models.length > 0);
}

function normalized(value: string | undefined | null): string {
  return value?.trim().toLowerCase() ?? '';
}
