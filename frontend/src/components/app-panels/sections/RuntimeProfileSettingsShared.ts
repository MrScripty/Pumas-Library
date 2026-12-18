import type {
  RuntimeDeviceMode,
  RuntimeManagementMode,
  RuntimeProfileStatus,
  RuntimeProviderId,
  RuntimeProviderMode,
} from '../../../types/api-runtime-profiles';
import { deviceModeLabel, modeLabel } from '../../../utils/runtimeProviderDescriptors';

export type RuntimeProfileDraft = {
  profile_id: string;
  provider: RuntimeProviderId;
  provider_mode: RuntimeProviderMode;
  management_mode: RuntimeManagementMode;
  name: string;
  enabled: boolean;
  endpoint_url: string;
  port: string;
  device_mode: RuntimeDeviceMode;
  device_id: string;
  gpu_layers: string;
  /** Layers whose MoE experts stay in system memory; empty lets Pumas choose. */
  cpu_moe_layers: string;
  /** llama.cpp `--fit-target` MiB per GPU; empty uses the build's default. */
  fit_target_mib: string;
  /** llama.cpp `--fit-ctx`; empty uses the build's default. */
  fit_min_context: string;
  /** llama.cpp `--ubatch-size`; empty uses the build's default. */
  ubatch_size: string;
  /** Installed runtime version to launch; empty follows the active version. */
  runtime_version: string;
  /** Requests the preset's runtime serves at once; empty keeps the backend default. */
  parallel_requests: string;
  /**
   * Values of the launch options the runtime's plugin declares for presets
   * (`preset_options`), keyed by option id; an absent key takes the default.
   */
  options: Record<string, boolean | string>;
};

export { deviceModeLabel, modeLabel };

export type RuntimeProfileDraftUpdater = <Key extends keyof RuntimeProfileDraft>(
  key: Key,
  value: RuntimeProfileDraft[Key]
) => void;

/** Lifecycle state, with the version a running instance launched from when known. */
export function runtimeStatusLabel(status: RuntimeProfileStatus | null | undefined): string {
  if (!status) {
    return 'unknown';
  }
  return status.runtime_version ? `${status.state} ${status.runtime_version}` : status.state;
}
