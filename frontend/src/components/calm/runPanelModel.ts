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
import { formatTokenCount } from './format';

export interface RunControls {
  /** The request may choose the device mode per load. */
  deviceMode: boolean;
  deviceId: boolean;
  gpuLayers: boolean;
  tensorSplit: boolean;
  contextSize: boolean;
  /** The request may set how many requests the runtime serves at once. */
  parallelRequests: boolean;
}

export interface RunDraft {
  deviceMode: RuntimeDeviceMode;
  deviceId: string;
  gpuLayers: string;
  tensorSplit: string;
  contextSize: string;
  /** Requests served at once; empty lets the backend choose. */
  parallelRequests: string;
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
    parallelRequests: allowed.has('parallel_requests'),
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
  const context = controls.contextSize ? parseContextEntry(draft.contextSize) : ({ kind: 'default' } as const);
  const parallel = controls.parallelRequests
    ? parseParallelEntry(draft.parallelRequests)
    : ({ kind: 'default' } as const);
  // A refused entry is no request at all, never the default.
  if (context.kind === 'invalid' || parallel.kind === 'invalid') {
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
    context_size: requestedContextTokens(context),
    parallel_requests: parallel.kind === 'count' ? parallel.count : null,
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

/** Slider ceiling when the model header declares no trained context. */
const FALLBACK_CONTEXT_CEILING = 131072;
const FIRST_CONTEXT_STEP = 2048;

/**
 * Context steps doubling from 2K up to the model's trained context, ending on
 * it, when its header declares one. The ceiling is the model's own fact, not
 * a fixed limit; a model whose header is silent gets the fallback ceiling.
 */
export function contextSteps(trained: number | null | undefined): number[] {
  const ceiling = trained && trained > 0 ? trained : FALLBACK_CONTEXT_CEILING;
  const steps: number[] = [];
  for (let tokens = FIRST_CONTEXT_STEP; tokens <= ceiling; tokens *= 2) {
    steps.push(tokens);
  }
  if (trained && trained > 0 && steps.at(-1) !== trained) {
    steps.push(trained);
  }
  return steps;
}

/**
 * The slider position (1-based; 0 is the engine default) of the step nearest
 * to `tokens` on the doubling scale, so a typed count moves the slider to
 * the closest stop while the typed count itself is kept.
 */
export function nearestStepPosition(steps: readonly number[], tokens: number): number {
  let best = -1;
  let bestDistance = Infinity;
  steps.forEach((step, index) => {
    const distance = Math.abs(Math.log2(step / tokens));
    if (distance < bestDistance) {
      best = index;
      bestDistance = distance;
    }
  });
  return best + 1;
}

/**
 * Which slider positions (0 is the engine default, 1..stepCount the context
 * steps) carry a scale label: both ends and an even subset between them, so
 * a model trained on 1M tokens does not crowd eleven labels under the slider.
 * Five labels keep at least two stops between neighbours once thinned, which
 * stays legible on the narrowest drawer (a ~180px track at the 360px window).
 * A long end label (a ceiling shown as a full count, such as "200,000")
 * gets more than a stride of room before it so it does not run into the
 * label before it.
 */
export function contextScalePositions(stepCount: number, longEndLabel = false, maxLabels = 5): number[] {
  if (stepCount + 1 <= maxLabels) {
    return Array.from({ length: stepCount + 1 }, (_, position) => position);
  }
  const stride = Math.ceil(stepCount / (maxLabels - 1));
  const positions: number[] = [];
  for (let position = 0; position < stepCount; position += stride) {
    // Keep at least a full stride before the final label rather than crowding it.
    const room = stepCount - position;
    if (position === 0 || (longEndLabel ? room > stride : room >= stride)) {
      positions.push(position);
    }
  }
  positions.push(stepCount);
  return positions;
}

/**
 * The largest context a serving request can carry. This is the wire
 * representation, not a policy: `context_size` is a u32 in the backend
 * contract, and the generated desktop-contract schema declares
 * `maximum: 4294967295` for it (the serving-status decoder applies the same
 * bound). Checking it here turns an unrepresentable entry into a reason
 * instead of a failed request.
 */
const REQUEST_CONTEXT_MAX = 0xffff_ffff;

/**
 * Plain digits, or thousands groups with one consistent separator
 * ("1,048,576", "1_048_576", "1 048 576"). A misplaced separator, such as a
 * decimal comma in "1,5", does not match and is refused.
 */
const TOKEN_COUNT_PATTERN = /^(?:\d+|\d{1,3}([,_ \u00a0\u202f])\d{3}(?:\1\d{3})*)$/;

/** A grouped count still being typed: "1,", "1,04", "1,048,5". */
const PARTIAL_TOKEN_COUNT_PATTERN = /^\d{1,3}([,_ \u00a0\u202f])(?:\d{3}\1)*\d{0,2}$/;

export type ContextEntry =
  | { kind: 'default' }
  | { kind: 'tokens'; tokens: number }
  /**
   * Not a request. `incomplete` marks an entry that is a grouped count cut
   * short, which typing passes through; it is refused like any other, but
   * the panel need not interrupt the typing to say so. `summary` names the
   * refusal in a few words; `reason` says what to enter instead.
   */
  | { kind: 'invalid'; summary: string; reason: string; incomplete: boolean };

const NOT_A_COUNT = 'Enter a whole number of tokens, or leave it empty for the engine default.';

/**
 * Reads the typed context length. Empty means the engine default; digit
 * grouping such as "1,048,576" is accepted. Anything else is refused with
 * the reason, never coerced into a different request.
 */
export function parseContextEntry(text: string): ContextEntry {
  const trimmed = text.trim();
  if (!trimmed) {
    return { kind: 'default' };
  }
  if (!TOKEN_COUNT_PATTERN.test(trimmed)) {
    return {
      kind: 'invalid',
      summary: 'Not a token count',
      reason: NOT_A_COUNT,
      incomplete: PARTIAL_TOKEN_COUNT_PATTERN.test(trimmed),
    };
  }
  const tokens = Number(trimmed.replace(/\D/g, ''));
  if (tokens === 0) {
    return {
      kind: 'invalid',
      summary: 'Zero tokens',
      reason: 'Enter more than zero tokens, or leave it empty for the engine default.',
      incomplete: false,
    };
  }
  if (tokens > REQUEST_CONTEXT_MAX) {
    return {
      kind: 'invalid',
      summary: 'Too large to request',
      reason: `Enter at most ${formatTokenCount(REQUEST_CONTEXT_MAX)} tokens; a run request cannot carry more.`,
      incomplete: false,
    };
  }
  return { kind: 'tokens', tokens };
}

export function requestedContextTokens(entry: ContextEntry): number | null {
  return entry.kind === 'tokens' ? entry.tokens : null;
}

/**
 * Whether a requested context passes the trained context the backend read
 * from the model header. The panel states that fact beside the request; it
 * neither refuses nor clamps, since accepting the request is the engine's
 * and the serving validation's decision.
 */
export function exceedsTrainedContext(tokens: number | null, trained: number | null | undefined): boolean {
  return tokens !== null && Boolean(trained && trained > 0 && tokens > trained);
}

export type ParallelEntry =
  | { kind: 'default' }
  | { kind: 'count'; count: number }
  | { kind: 'invalid'; reason: string };

/**
 * Reads the typed number of requests served at once. Empty lets the backend
 * choose; anything but a whole number from one to the backend's `maximum`
 * for the runtime is refused with the reason. Whether the count fits in
 * memory is the backend's answer.
 */
export function parseParallelEntry(text: string, maximum?: number | null): ParallelEntry {
  const trimmed = text.trim();
  if (!trimmed) {
    return { kind: 'default' };
  }
  if (!/^\d+$/.test(trimmed) || Number(trimmed) < 1 || Number(trimmed) > REQUEST_CONTEXT_MAX) {
    return { kind: 'invalid', reason: 'Enter a whole number of requests, at least 1, or leave it empty.' };
  }
  if (maximum != null && Number(trimmed) > maximum) {
    return { kind: 'invalid', reason: `This engine serves at most ${maximum} requests at once.` };
  }
  return { kind: 'count', count: Number(trimmed) };
}

export function formatServeError(error: ModelServeError | null): string | null {
  if (!error) {
    return null;
  }
  return error.message || error.code.replace(/_/g, ' ');
}
