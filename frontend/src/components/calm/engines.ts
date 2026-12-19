import type {
  RuntimeProfileConfig,
  RuntimeProfileStatus,
  RuntimeProviderInfo,
} from '../../types/api-runtime-profiles';
import type { ServedModelStatus } from '../../types/api-serving';
import type { AppIconState } from '../../types/apps';
import type { EnginePip, EngineState } from './EngineGlyph';
import type { ResolvedTheme } from './useThemePreference';
// The same files ship in public/ with their attribution; these copies become the masks.
import ollamaMark from '../../../public/ollama-icon.svg?raw';
import llamaCppMark from '../../../public/llama-cpp-icon.svg?raw';
import onnxRuntimeMark from '../../../public/onnx-runtime-icon.svg?raw';

/**
 * One engine as the calm shell presents it: a registered runtime provider
 * with its profiles, loaded models and lifecycle. Every field comes from
 * backend discovery; nothing here is per-engine code.
 */
export interface Engine {
  provider: RuntimeProviderInfo['provider'];
  appId: string;
  name: string;
  description: string | null;
  /** The engine image the backend names for the current theme; null draws a monogram. */
  iconSrc: string | null;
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

/**
 * A file the desktop ships in `public/`, named without any path. The backend
 * only names such files; anything else draws the monogram instead of reaching
 * outside the shipped images.
 */
const SHIPPED_IMAGE_NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;

/** Where the shell loads the engine image the backend names, or null for a monogram. */
export function engineIconSrc(engineImage: string | null | undefined): string | null {
  return engineImage && SHIPPED_IMAGE_NAME.test(engineImage) ? `./${engineImage}` : null;
}

/**
 * The image for the theme: a plugin whose mark suits only a light background
 * names a second image for the dark theme. Without one, or on the light
 * theme, the shell shows `engine_image`, and without that a monogram.
 */
export function themedEngineIconSrc(
  descriptor: Pick<RuntimeProviderInfo, 'engine_image' | 'engine_image_dark'>,
  theme: ResolvedTheme
): string | null {
  return themedImageSrc(descriptor.engine_image, descriptor.engine_image_dark, theme);
}

/** The same choice for any plugin's mark, such as a connector's `image` and `image_dark`. */
export function themedImageSrc(
  image: string | null | undefined,
  imageDark: string | null | undefined,
  theme: ResolvedTheme
): string | null {
  const dark = theme === 'dark' ? engineIconSrc(imageDark) : null;
  return dark ?? engineIconSrc(image);
}

/**
 * Shipped single-colour marks, keyed by the path the shell loads them from.
 * They are drawn in the theme's text colour through a CSS mask, because an
 * `<img>` cannot inherit `currentColor` and a black mark would vanish on the
 * dark theme. The mask is a `data:` URL built into the bundle: Chromium fetches
 * mask images in CORS mode, which a `file://` page may refuse, while `data:`
 * needs no fetch. This describes the image files, not engines: whichever
 * engine the backend gives one of these images is drawn with its mark.
 */
const MONOCHROME_MARKS: ReadonlyMap<string, string> = new Map(
  (
    [
      ['ollama-icon.svg', ollamaMark],
      ['llama-cpp-icon.svg', llamaCppMark],
      ['onnx-runtime-icon.svg', onnxRuntimeMark],
    ] as const
  ).map(([image, svg]): [string, string] => [`./${image}`, svgDataUrl(svg)])
);

function svgDataUrl(svg: string): string {
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

/** The mask for a shipped single-colour mark, or null for a full-colour icon. */
export function monochromeMarkUrl(src: string): string | null {
  return MONOCHROME_MARKS.get(src) ?? null;
}

export interface ProjectEnginesInput {
  providers: readonly RuntimeProviderInfo[];
  profiles: readonly RuntimeProfileConfig[];
  statuses: readonly RuntimeProfileStatus[];
  servedModels: readonly ServedModelStatus[];
  installedVersionsByAppId: Readonly<Record<string, readonly string[]>>;
  /** Lifecycle of engines the shell starts itself (Ollama, Torch), keyed by app id. */
  legacyIconStates: Readonly<Record<string, AppIconState>>;
  /** The theme the shell draws, which picks a plugin's dark engine image. */
  theme: ResolvedTheme;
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
    const running = statuses.find((status) => RUNNING_STATES.has(status.state) && status.endpoint_url);
    const failed = statuses.find((status) => status.last_error);
    return {
      provider: descriptor.provider,
      appId: descriptor.app_id,
      name: descriptor.display_name || descriptor.app_id,
      description: descriptor.description.trim() || null,
      iconSrc: themedEngineIconSrc(descriptor, input.theme),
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
