/**
 * Pure decisions for the run panel. Every rule here projects backend
 * discovery (provider descriptors, profiles, run options); none encodes
 * engine-specific knowledge.
 */
import type {
  ModelRuntimeRoute,
  PlacementEstimate,
  ProviderRunOption,
  RuntimeDeviceMode,
  RuntimeProfileConfig,
  RuntimeProfileStatus,
  RuntimeProviderInfo,
  ServingRequestControl,
} from '../../types/api-runtime-profiles';
import type { ModelServeError, ModelServingConfig } from '../../types/api-serving';

export interface RunControls {
  /** The request may choose the device mode per load. */
  deviceMode: boolean;
  deviceId: boolean;
  gpuLayers: boolean;
  tensorSplit: boolean;
  contextSize: boolean;
}

export interface RunDraft {
  deviceMode: RuntimeDeviceMode;
  deviceId: string;
  gpuLayers: string;
  tensorSplit: string;
  contextSize: string;
  keepLoaded: boolean;
  modelAlias: string;
}

const RUNNING = new Set(['running', 'external']);

/** The request fields the backend accepts per load for this profile's mode. */
export function requestControlsFor(
  descriptor: RuntimeProviderInfo | undefined,
  profile: RuntimeProfileConfig | undefined
): Set<ServingRequestControl> {
  if (!descriptor || !profile) {
    return new Set();
  }
  const entry = descriptor.request_controls.find((item) => item.provider_mode === profile.provider_mode);
  return new Set(entry?.controls ?? []);
}

export function runControls(
  allowed: ReadonlySet<ServingRequestControl>,
  deviceMode: RuntimeDeviceMode
): RunControls {
  const onGpu = deviceMode !== 'cpu';
  return {
    deviceMode: allowed.has('device_mode'),
    deviceId: allowed.has('device_id') && deviceMode === 'specific_device',
    gpuLayers: allowed.has('gpu_layers') && onGpu,
    tensorSplit:
      allowed.has('tensor_split') &&
      (deviceMode === 'gpu' || deviceMode === 'hybrid' || deviceMode === 'specific_device'),
    contextSize: allowed.has('context_size'),
  };
}

export function profileIsRunning(
  profile: RuntimeProfileConfig,
  statuses: readonly RuntimeProfileStatus[]
): boolean {
  const status = statuses.find((candidate) => candidate.profile_id === profile.profile_id);
  return Boolean(status && RUNNING.has(status.state));
}

export function profileLaunchesOnServe(
  profile: RuntimeProfileConfig,
  descriptor: RuntimeProviderInfo | undefined
): boolean {
  return Boolean(
    descriptor?.launch_on_serve_modes.includes(profile.provider_mode) && profile.management_mode === 'managed'
  );
}

/**
 * The preset a run on `provider` starts from: the model's saved route, then
 * a running preset, then one that starts itself on the first request, then
 * the default preset, then the first.
 */
export function initialProfileFor({
  provider,
  modelId,
  profiles,
  statuses,
  routes,
  defaultProfileId,
  descriptor,
  preferredProfileId,
}: {
  provider: string;
  modelId: string;
  profiles: readonly RuntimeProfileConfig[];
  statuses: readonly RuntimeProfileStatus[];
  routes: readonly ModelRuntimeRoute[];
  defaultProfileId: string | null;
  descriptor: RuntimeProviderInfo | undefined;
  preferredProfileId?: string | null;
}): RuntimeProfileConfig | undefined {
  const candidates = profiles.filter((profile) => profile.provider === provider);
  const byId = (id: string | null | undefined) => candidates.find((profile) => profile.profile_id === id);
  const routed = routes.find((route) => route.model_id === modelId && route.provider === provider);
  return (
    byId(preferredProfileId) ??
    byId(routed?.profile_id) ??
    candidates.find((profile) => profileIsRunning(profile, statuses)) ??
    candidates.find((profile) => profileLaunchesOnServe(profile, descriptor)) ??
    byId(defaultProfileId) ??
    candidates[0]
  );
}

export type BlockReason = string | null;

export function serveBlockReason({
  profileError,
  profilesLoading,
  profile,
  statuses,
  descriptor,
  runOption,
}: {
  profileError: string | null;
  profilesLoading: boolean;
  profile: RuntimeProfileConfig | undefined;
  statuses: readonly RuntimeProfileStatus[];
  descriptor: RuntimeProviderInfo | undefined;
  runOption: ProviderRunOption | undefined;
}): BlockReason {
  if (profileError) return profileError;
  if (profilesLoading && !profile) return 'Reading presets.';
  if (runOption && !runOption.runnable) {
    return runOption.refusal?.message ?? 'This engine cannot run this model.';
  }
  if (!profile) return 'This engine has no preset yet. Add one on its page.';
  if (!profileIsRunning(profile, statuses) && !profileLaunchesOnServe(profile, descriptor)) {
    return 'Start this engine on its page first; this preset does not start itself.';
  }
  return null;
}

export function buildServingConfig(
  profile: RuntimeProfileConfig | undefined,
  draft: RunDraft,
  controls: RunControls
): ModelServingConfig | null {
  if (!profile) {
    return null;
  }
  return {
    provider: profile.provider,
    profile_id: profile.profile_id,
    device_mode: controls.deviceMode ? draft.deviceMode : profile.device.mode,
    device_id: controls.deviceId && draft.deviceId.trim() ? draft.deviceId.trim() : null,
    gpu_layers: controls.gpuLayers && draft.gpuLayers.trim() ? Number(draft.gpuLayers) : null,
    tensor_split:
      controls.tensorSplit && draft.tensorSplit.trim()
        ? draft.tensorSplit.split(',').map((value) => Number(value.trim()))
        : null,
    context_size: controls.contextSize && draft.contextSize.trim() ? Number(draft.contextSize) : null,
    keep_loaded: draft.keepLoaded,
    model_alias: draft.modelAlias.trim() ? draft.modelAlias.trim() : null,
  };
}

/** Display order for placement choices; others follow in registry order. */
const PLACEMENT_ORDER: RuntimeDeviceMode[] = ['gpu', 'hybrid', 'cpu', 'auto', 'specific_device'];

export interface PlacementChoice {
  mode: RuntimeDeviceMode;
  /** Present when choosing this placement means switching to this preset. */
  profileId: string | null;
}

/**
 * Where a run may go. When the request may set the device per load, every
 * device mode the engine offers; otherwise one choice per placement the
 * engine's presets use, because the preset decides placement.
 */
export function placementChoices(
  descriptor: RuntimeProviderInfo | undefined,
  profiles: readonly RuntimeProfileConfig[],
  provider: string,
  perLoad: boolean
): PlacementChoice[] {
  const order = (mode: RuntimeDeviceMode) => {
    const index = PLACEMENT_ORDER.indexOf(mode);
    return index < 0 ? PLACEMENT_ORDER.length : index;
  };
  if (perLoad && descriptor) {
    return [...descriptor.device_modes]
      .sort((a, b) => order(a) - order(b))
      .map((mode) => ({ mode, profileId: null }));
  }
  const seen = new Map<RuntimeDeviceMode, string>();
  for (const profile of profiles) {
    if (profile.provider === provider && !seen.has(profile.device.mode)) {
      seen.set(profile.device.mode, profile.profile_id);
    }
  }
  return [...seen.entries()]
    .sort(([a], [b]) => order(a) - order(b))
    .map(([mode, profileId]) => ({ mode, profileId }));
}

export function placementEstimate(
  runOption: ProviderRunOption | undefined,
  mode: RuntimeDeviceMode
): PlacementEstimate | undefined {
  return runOption?.placements.find((placement) => placement.device_mode === mode);
}

export const DEVICE_MODE_LABELS: Record<RuntimeDeviceMode, string> = {
  gpu: 'GPU',
  hybrid: 'GPU and CPU',
  cpu: 'CPU',
  auto: 'Automatic',
  specific_device: 'One GPU',
};

export const DEVICE_MODE_HINTS: Record<RuntimeDeviceMode, string> = {
  gpu: 'All on the graphics card. Fastest.',
  hybrid: 'Part on the graphics card, the rest in system memory.',
  cpu: 'System memory and processor only. Slowest, always available.',
  auto: 'The engine decides.',
  specific_device: 'One graphics card you name.',
};

/** Context steps up to the model's trained context, when its header declares one. */
export function contextSteps(trained: number | null | undefined): number[] {
  const ceiling = trained && trained > 0 ? trained : 131072;
  const steps: number[] = [];
  for (let tokens = 2048; tokens <= ceiling; tokens *= 2) {
    steps.push(tokens);
  }
  if (trained && trained > 0 && steps.at(-1) !== trained) {
    steps.push(trained);
  }
  return steps;
}

export function formatServeError(error: ModelServeError | null): string | null {
  if (!error) {
    return null;
  }
  return error.message || error.code.replace(/_/g, ' ');
}
