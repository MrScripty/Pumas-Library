import type {
  RuntimeDeviceMode,
  RuntimeProviderId,
  RuntimeProviderInfo,
  RuntimeProviderMode,
} from '../types/api-runtime-profiles';

/**
 * Presentation of runtime providers. Names, mode labels and capability all
 * come from the backend registry (`get_runtime_providers`, ADR 0014 section
 * 10); nothing here names a provider. An id the backend does not describe
 * keeps its raw name.
 */
const deviceModeLabels: Record<RuntimeDeviceMode, string> = {
  auto: 'Auto',
  cpu: 'CPU',
  gpu: 'GPU',
  hybrid: 'Hybrid',
  specific_device: 'Specific device',
};

/** The backend's name for `provider`, or its raw id when the backend does not describe it. */
export function providerLabel(
  providers: readonly RuntimeProviderInfo[] | null | undefined,
  provider: RuntimeProviderId
): string {
  return providers?.find((entry) => entry.provider === provider)?.display_name || provider;
}

/** The backend's label for one of `providerInfo`'s modes, or the raw mode id. */
export function modeLabel(
  providerInfo: RuntimeProviderInfo | null | undefined,
  mode: RuntimeProviderMode
): string {
  return (
    providerInfo?.provider_mode_labels.find((entry) => entry.provider_mode === mode)?.label || mode
  );
}

export function deviceModeLabel(mode: RuntimeDeviceMode): string {
  return deviceModeLabels[mode];
}

/** Whether the provider places model layers on the GPU in any of its modes. */
export function providerPlacesGpuLayers(providerInfo: RuntimeProviderInfo | undefined): boolean {
  return Boolean(providerInfo?.request_controls.some((entry) => entry.controls.includes('gpu_layers')));
}
