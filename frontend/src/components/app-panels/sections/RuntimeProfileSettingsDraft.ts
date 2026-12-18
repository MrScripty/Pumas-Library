import { runtimeProviderManagementModes } from '../../../hooks/useRuntimeProviders';
import type {
  RuntimeProfileConfig,
  RuntimeProviderInfo,
} from '../../../types/api-runtime-profiles';
import { providerPlacesGpuLayers } from '../../../utils/runtimeProviderDescriptors';
import type { RuntimeProfileDraft } from './RuntimeProfileSettingsShared';

export function profileToDraft(profile: RuntimeProfileConfig): RuntimeProfileDraft {
  return {
    profile_id: profile.profile_id,
    provider: profile.provider,
    provider_mode: profile.provider_mode,
    management_mode: profile.management_mode,
    name: profile.name,
    enabled: profile.enabled,
    endpoint_url: profile.endpoint_url ?? '',
    port: profile.port?.toString() ?? '',
    device_mode: profile.device.mode,
    device_id: profile.device.device_id ?? '',
    gpu_layers: profile.device.gpu_layers?.toString() ?? '',
    cpu_moe_layers: profile.device.cpu_moe_layers?.toString() ?? '',
    fit_target_mib: profile.device.fit_target_mib?.toString() ?? '',
    fit_min_context: profile.device.fit_min_context?.toString() ?? '',
    ubatch_size: profile.device.ubatch_size?.toString() ?? '',
    runtime_version: profile.runtime_version ?? '',
    parallel_requests: profile.scheduler.parallel_requests?.toString() ?? '',
  };
}

/**
 * A new profile's defaults: the first mode of each kind the backend offers,
 * and the device mode the backend chose from what the installed build runs.
 */
export function newProfileDraft(providerInfo: RuntimeProviderInfo): RuntimeProfileDraft {
  const { provider } = providerInfo;

  return {
    profile_id: `runtime-${Date.now()}`,
    provider,
    provider_mode: providerInfo.provider_modes[0] ?? 'ollama_serve',
    management_mode: runtimeProviderManagementModes(providerInfo)[0] ?? 'managed',
    name: `New ${providerInfo.display_name} Profile`,
    enabled: true,
    endpoint_url: '',
    port: '',
    device_mode: providerInfo.default_device_mode ?? 'auto',
    device_id: '',
    gpu_layers: '',
    cpu_moe_layers: '',
    fit_target_mib: '',
    fit_min_context: '',
    ubatch_size: '',
    runtime_version: '',
    parallel_requests: '',
  };
}

export function draftToProfile(
  draft: RuntimeProfileDraft,
  providerInfo: RuntimeProviderInfo | undefined
): RuntimeProfileConfig {
  const keepsDeviceId = draft.device_mode === 'gpu' || draft.device_mode === 'specific_device';
  const keepsGpuLayers =
    providerPlacesGpuLayers(providerInfo) &&
    (draft.device_mode === 'gpu' ||
      draft.device_mode === 'hybrid' ||
      draft.device_mode === 'specific_device');

  return {
    profile_id: draft.profile_id.trim(),
    provider: draft.provider,
    provider_mode: draft.provider_mode,
    management_mode: draft.management_mode,
    name: draft.name.trim(),
    enabled: draft.enabled,
    endpoint_url: draft.endpoint_url.trim() || null,
    port: draft.port.trim() ? Number.parseInt(draft.port, 10) : null,
    device: {
      mode: draft.device_mode,
      device_id: keepsDeviceId ? draft.device_id.trim() || null : null,
      gpu_layers: keepsGpuLayers ? parseLlamaCppGpuLayers(draft) : null,
      tensor_split: null,
      cpu_moe_layers: keepsGpuLayers ? optionalCount(draft.cpu_moe_layers) : null,
      fit_target_mib: keepsGpuLayers ? optionalCount(draft.fit_target_mib) : null,
      fit_min_context: keepsGpuLayers ? optionalCount(draft.fit_min_context) : null,
      ubatch_size: keepsGpuLayers ? optionalCount(draft.ubatch_size) : null,
    },
    scheduler: {
      auto_load: true,
      max_concurrent_models: null,
      keep_alive_seconds: null,
      parallel_requests: presetParallelRequests(draft, providerInfo)
        ? optionalCount(draft.parallel_requests)
        : null,
    },
    runtime_version: draftRuntimeVersion(draft),
  };
}

/**
 * The parallel-requests setting the backend offers for the draft's mode, for
 * a preset Pumas launches; absent where that runtime takes none.
 */
export function presetParallelRequests(
  draft: Pick<RuntimeProfileDraft, 'provider_mode' | 'management_mode'>,
  providerInfo: RuntimeProviderInfo | undefined
) {
  if (draft.management_mode !== 'managed') {
    return undefined;
  }
  return providerInfo?.preset_parallel_requests.find((entry) => entry.provider_mode === draft.provider_mode);
}

// An optional non-negative count field: empty leaves the value unset.
function optionalCount(value: string): number | null {
  return value.trim() ? Number.parseInt(value, 10) : null;
}

// A pin applies only to profiles Pumas launches; external profiles and an
// empty selection follow the runtime's active version.
function draftRuntimeVersion(draft: RuntimeProfileDraft): string | null {
  if (draft.management_mode !== 'managed') {
    return null;
  }
  return draft.runtime_version.trim() || null;
}

function parseLlamaCppGpuLayers(draft: RuntimeProfileDraft): number | null {
  if (draft.gpu_layers.trim()) {
    return Number.parseInt(draft.gpu_layers, 10);
  }
  return draft.device_mode === 'gpu' || draft.device_mode === 'specific_device' ? -1 : null;
}
