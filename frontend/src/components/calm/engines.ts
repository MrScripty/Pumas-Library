import type {
  RuntimeProfileConfig,
  RuntimeProfileStatus,
  RuntimeProviderInfo,
} from '../../types/api-runtime-profiles';
import type { ServedModelStatus } from '../../types/api-serving';
import type { AppIconState } from '../../types/apps';
import type { EnginePip, EngineState } from './EngineGlyph';
// The same files ship in public/ with their attribution; these copies become the masks.
import ollamaMark from '../../../public/ollama-icon.svg?raw';
import llamaCppMark from '../../../public/llama-cpp-icon.svg?raw';
import onnxRuntimeMark from '../../../public/onnx-runtime-icon.svg?raw';

/** Display facts an engine's plugin manifest declares (`get_plugins`). */
export interface EnginePluginInfo {
  displayName: string;
  description: string | null;
}

/**
 * One engine as the calm shell presents it: a registered runtime provider
 * joined with its plugin manifest, profiles, loaded models and lifecycle.
 * Every field comes from backend discovery; nothing here is per-engine code.
 */
export interface Engine {
  provider: RuntimeProviderInfo['provider'];
  appId: string;
  name: string;
  description: string | null;
  iconSrc: string;
  descriptor: RuntimeProviderInfo;
  state: EngineState;
  /** Installed versions of a version-managed engine; null when not version managed. */
  installedVersions: readonly string[] | null;
  profiles: RuntimeProfileConfig[];
  statuses: RuntimeProfileStatus[];
  /** Rows that hold memory or are on their way to: requested, loading, loaded, unloading. */
  served: ServedModelStatus[];
  pip: EnginePip;
  /** The first running profile's endpoint, when one reports it. */
  endpointUrl: string | null;
  lastError: string | null;
}

const ACTIVE_LOAD_STATES = new Set(['requested', 'loading', 'loaded', 'unloading']);
const RUNNING_STATES = new Set(['running', 'external']);

const OLLAMA_ICON = './ollama-icon.svg';
const LLAMA_CPP_ICON = './llama-cpp-icon.svg';
const ONNX_RUNTIME_ICON = './onnx-runtime-icon.svg';

/** Shipped icons; another engine uses `./{appId}-icon.svg` and falls back to a monogram. */
const SHIPPED_ICONS: Record<string, string> = {
  ollama: OLLAMA_ICON,
  torch: './torch-icon.svg',
  'llama-cpp': LLAMA_CPP_ICON,
  'onnx-runtime': ONNX_RUNTIME_ICON,
};

/**
 * Shipped single-colour marks, keyed by their icon path. They are drawn in the
 * theme's text colour through a CSS mask, because an `<img>` cannot inherit
 * `currentColor` and a black mark would vanish on the dark theme. The mask is
 * a `data:` URL built into the bundle: Chromium fetches mask images in CORS
 * mode, which a `file://` page may refuse, while `data:` needs no fetch.
 */
const MONOCHROME_MARKS: ReadonlyMap<string, string> = new Map([
  [OLLAMA_ICON, svgDataUrl(ollamaMark)],
  [LLAMA_CPP_ICON, svgDataUrl(llamaCppMark)],
  [ONNX_RUNTIME_ICON, svgDataUrl(onnxRuntimeMark)],
]);

function svgDataUrl(svg: string): string {
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

export function engineIconSrc(appId: string): string {
  return SHIPPED_ICONS[appId] ?? `./${appId}-icon.svg`;
}

/** The mask for a shipped single-colour mark, or null for a full-colour icon. */
export function monochromeMarkUrl(src: string): string | null {
  return MONOCHROME_MARKS.get(src) ?? null;
}

/** Validates the subset of a `get_plugins` answer the shell reads. */
export function decodePluginInfo(response: unknown): Map<string, EnginePluginInfo> {
  const plugins = new Map<string, EnginePluginInfo>();
  if (typeof response !== 'object' || response === null) {
    return plugins;
  }
  const list = (response as { plugins?: unknown }).plugins;
  if (!Array.isArray(list)) {
    return plugins;
  }
  for (const entry of list) {
    if (typeof entry !== 'object' || entry === null) {
      continue;
    }
    const { id, displayName, description } = entry as Record<string, unknown>;
    if (typeof id === 'string' && typeof displayName === 'string' && displayName.trim()) {
      plugins.set(id, {
        displayName,
        description: typeof description === 'string' && description.trim() ? description : null,
      });
    }
  }
  return plugins;
}

export interface ProjectEnginesInput {
  providers: readonly RuntimeProviderInfo[];
  plugins: ReadonlyMap<string, EnginePluginInfo>;
  profiles: readonly RuntimeProfileConfig[];
  statuses: readonly RuntimeProfileStatus[];
  servedModels: readonly ServedModelStatus[];
  installedVersionsByAppId: Readonly<Record<string, readonly string[]>>;
  /** Lifecycle of engines the shell starts itself (Ollama, Torch), keyed by app id. */
  legacyIconStates: Readonly<Record<string, AppIconState>>;
}

function engineState(
  statuses: readonly RuntimeProfileStatus[],
  installed: readonly string[] | null,
  legacy: AppIconState | undefined,
  hasLoadedModel: boolean
): EngineState {
  if (statuses.some((status) => status.state === 'starting') || legacy === 'starting') {
    return 'starting';
  }
  // A loaded model proves the engine runs even when the preset snapshot lags
  // the serving feed (frontend remediation FE-I52).
  if (hasLoadedModel || statuses.some((status) => RUNNING_STATES.has(status.state)) || legacy === 'running') {
    return 'running';
  }
  if (statuses.some((status) => status.state === 'failed') || legacy === 'error') {
    return 'error';
  }
  if (installed !== null && installed.length === 0) {
    return 'missing';
  }
  return 'stopped';
}

export function projectEngines(input: ProjectEnginesInput): Engine[] {
  return input.providers.map((descriptor) => {
    const profiles = input.profiles.filter((profile) => profile.provider === descriptor.provider);
    const profileIds = new Set(profiles.map((profile) => profile.profile_id));
    const statuses = input.statuses.filter((status) => profileIds.has(status.profile_id));
    const installedVersions = descriptor.version_managed
      ? (input.installedVersionsByAppId[descriptor.app_id] ?? null)
      : null;
    const served = input.servedModels.filter(
      (row) => row.provider === descriptor.provider && ACTIVE_LOAD_STATES.has(row.load_state)
    );
    const state = engineState(
      statuses,
      installedVersions,
      input.legacyIconStates[descriptor.app_id],
      served.some((row) => row.load_state === 'loaded')
    );
    const plugin = input.plugins.get(descriptor.app_id);
    const running = statuses.find((status) => RUNNING_STATES.has(status.state) && status.endpoint_url);
    const failed = statuses.find((status) => status.last_error);
    return {
      provider: descriptor.provider,
      appId: descriptor.app_id,
      name: plugin?.displayName ?? descriptor.app_id,
      description: plugin?.description ?? null,
      iconSrc: engineIconSrc(descriptor.app_id),
      descriptor,
      state,
      installedVersions,
      profiles,
      statuses,
      served,
      pip: state === 'error' ? 'error' : served.some((row) => row.load_state === 'loaded') ? 'loaded' : 'none',
      endpointUrl: running?.endpoint_url ?? null,
      lastError: failed?.last_error ?? null,
    };
  });
}

export function engineStateText(engine: Engine): string {
  const loaded = engine.served.filter((row) => row.load_state === 'loaded').length;
  switch (engine.state) {
    case 'missing':
      return 'Not installed';
    case 'starting':
      return 'Starting';
    case 'error':
      return 'Stopped after an error';
    case 'stopped':
      return 'Stopped';
    case 'running':
      return loaded ? `Running, ${loaded} loaded` : 'Running, nothing loaded';
  }
}

export type MemoryPool = 'ram' | 'vram';

/**
 * Which memory a served model's reported `memory_bytes` sits in. Serving
 * reports one total (plan gap G4), so only single-device placements can be
 * attributed; split and automatic placements stay unattributed rather than
 * guessed, and the band counts them as part of the system's own sample.
 */
export function servedMemoryPool(row: ServedModelStatus): MemoryPool | null {
  if (!row.memory_bytes || row.load_state !== 'loaded') {
    return null;
  }
  if (row.device_mode === 'cpu') {
    return 'ram';
  }
  if (row.device_mode === 'gpu' || row.device_mode === 'specific_device') {
    return 'vram';
  }
  return null;
}

/** Memory one engine's loaded models report, where the placement says which pool. */
export function engineMemory(engine: Engine): { ramBytes: number; vramBytes: number } {
  let ramBytes = 0;
  let vramBytes = 0;
  for (const row of engine.served) {
    const pool = servedMemoryPool(row);
    if (pool === 'ram') {
      ramBytes += row.memory_bytes ?? 0;
    } else if (pool === 'vram') {
      vramBytes += row.memory_bytes ?? 0;
    }
  }
  return { ramBytes, vramBytes };
}
