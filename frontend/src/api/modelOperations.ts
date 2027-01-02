/**
 * Typed model operations and generated artifacts, as the desktop reads them.
 *
 * The backend (`pumas-rpc` `contract/model_operations.rs` and
 * `contract/generated_artifacts.rs`) declares these envelopes, and preload
 * decodes each JSON-RPC reply with the generated declaration. The decoders
 * here project a reply for the views and reject wrong types. An error
 * envelope keeps the backend's `code` and reason verbatim.
 */

export type Decoded<T> = { ok: true; value: T } | { ok: false; message: string };

/** A refusal or failure the backend reported, with its reason. */
export interface OperationFailure {
  code: string;
  message: string;
}

/** `detail` is the reason in words (absent from backends before it was added). */
export type Availability = { state: 'available' } | { state: 'unavailable'; reason: string; detail?: string };

export interface OptionBound {
  option: string;
  minimum: number;
  maximum: number;
  multiple_of?: number;
  offset?: number;
  default?: number;
}

export interface OptionChoices {
  option: string;
  values: string[];
  default?: string;
}

export interface CapabilityDescriptor {
  capability: string;
  semantic_task: string;
  input_formats: string[];
  output_formats: string[];
  input_modalities: string[];
  output_modalities: string[];
  availability: Availability;
  option_bounds: OptionBound[];
  voices: string[];
  option_choices: OptionChoices[];
  /** Roles an image part may have for this model (`mask`); empty when it takes none. */
  image_roles: string[];
}

export interface ModelCapabilities {
  model: string;
  profile: string;
  max_request_bytes: number;
  /** Who runs the model when this machine does not; null for a local one. */
  remote_provider: string | null;
  capabilities: CapabilityDescriptor[];
}

export interface ArtifactRef {
  id: string;
  media_type: string;
  bytes: number;
  sha256: string;
}

export type OperationResult =
  | { kind: 'text'; text: string; finish_reason: string }
  | { kind: 'embeddings'; vectors: number[][] }
  | { kind: 'relevance_scores'; results: { index: number; relevance_score: number }[] }
  | { kind: 'audio'; encoding: 'pcm_s16le' | 'pcm_f32le'; sample_rate_hz: number; channels: number; sample_count: number; data_base64: string }
  | { kind: 'video'; artifact: ArtifactRef; width: number; height: number; frames: number; fps: number; seed: number }
  | { kind: 'mesh'; artifact: ArtifactRef; vertices: number; faces: number; seed: number }
  | {
      kind: 'image';
      png_base64: string;
      /** Null for a cloud model. */
      seed: number | null;
      /** Why the area a mask keeps is not the source's own pixels; absent when it is, or without a mask. */
      kept_area_reason?: string;
    };

export interface ArtifactRecord {
  id: string;
  media_type: string;
  bytes: number;
  sha256: string;
  file: string;
  created_unix: number;
  facts: Record<string, unknown>;
}

export interface RetentionView {
  max_bytes: number | null;
  max_bytes_source: string | null;
  max_bytes_unavailable_reason?: string;
  max_age_seconds: number | null;
  max_age_source: string | null;
  max_age_unavailable_reason?: string;
}

export interface ArtifactEviction {
  id: string;
  media_type: string;
  bytes: number;
  created_unix: number;
  evicted_unix: number;
  reason: string;
}

export interface ArtifactListing {
  artifacts: ArtifactRecord[];
  total_bytes: number;
  retention: RetentionView;
  recent_evictions: ArtifactEviction[];
}

export type SaveArtifactOutcome =
  | { status: 'saved'; path: string }
  | { status: 'cancelled' }
  | { status: 'failed'; reason: string };

class Invalid extends Error {}

function fail(message: string): never {
  throw new Invalid(message);
}

/** Fields these envelopes carry; any other field is ignored. */
type Field =
  | 'state' | 'reason' | 'detail' | 'option' | 'minimum' | 'maximum' | 'multiple_of' | 'offset' | 'default' | 'values'
  | 'capability' | 'semantic_task' | 'input_formats' | 'output_formats' | 'input_modalities' | 'output_modalities'
  | 'availability' | 'option_bounds' | 'voices' | 'option_choices' | 'image_roles' | 'model' | 'profile' | 'max_request_bytes'
  | 'capabilities' | 'id' | 'media_type' | 'bytes' | 'sha256' | 'kind' | 'text' | 'finish_reason' | 'vectors'
  | 'results' | 'index' | 'relevance_score' | 'encoding' | 'sample_rate_hz' | 'channels' | 'sample_count'
  | 'data_base64' | 'artifact' | 'width' | 'height' | 'frames' | 'fps' | 'seed' | 'vertices' | 'faces' | 'result' | 'png_base64'
  | 'file' | 'created_unix' | 'facts' | 'max_bytes' | 'max_bytes_source' | 'max_bytes_unavailable_reason'
  | 'max_age_seconds' | 'max_age_source' | 'max_age_unavailable_reason' | 'artifacts' | 'total_bytes'
  | 'retention' | 'recent_evictions' | 'evicted_unix' | 'deleted' | 'status' | 'path'
  | 'execution_location' | 'remote' | 'provider_name' | 'kept_area';
type Fields = Partial<Record<Field, unknown>>;

function record(value: unknown, what: string): Fields {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail(`${what} is not an object`);
  return value;
}

function str(value: unknown, what: string): string {
  if (typeof value !== 'string') fail(`${what} is not text`);
  return value;
}

function num(value: unknown, what: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) fail(`${what} is not a number`);
  return value;
}

function optNum(value: unknown, what: string): number | undefined {
  return value === undefined || value === null ? undefined : num(value, what);
}

function strings(value: unknown, what: string): string[] {
  if (value === undefined) return [];
  if (!Array.isArray(value)) fail(`${what} is not a list`);
  return value.map((item, index) => str(item, `${what}[${index}]`));
}

function list<T>(value: unknown, what: string, item: (value: unknown, what: string) => T): T[] {
  if (!Array.isArray(value)) fail(`${what} is not a list`);
  return value.map((entry, index) => item(entry, `${what}[${index}]`));
}

function decode<T>(run: () => T): Decoded<T> {
  try {
    return { ok: true, value: run() };
  } catch (error) {
    if (error instanceof Invalid) return { ok: false, message: error.message };
    throw error;
  }
}

/** The backend's `{error: {code, message}}` envelope, when the reply is one. */
export function operationFailure(value: unknown): OperationFailure | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const error = (value as { error?: unknown }).error;
  if (!error || typeof error !== 'object') return null;
  const { code, message } = error as { code?: unknown; message?: unknown };
  if (typeof code !== 'string' || typeof message !== 'string') return null;
  return { code, message };
}

function availability(value: unknown, what: string): Availability {
  const raw = record(value, what);
  if (raw.state === 'available') return { state: 'available' };
  if (raw.state === 'unavailable') {
    const unavailable: Availability = { state: 'unavailable', reason: str(raw.reason, `${what}.reason`) };
    if (raw.detail !== undefined && raw.detail !== null) unavailable.detail = str(raw.detail, `${what}.detail`);
    return unavailable;
  }
  return fail(`${what}.state is not available or unavailable`);
}

function bound(value: unknown, what: string): OptionBound {
  const raw = record(value, what);
  const result: OptionBound = {
    option: str(raw.option, `${what}.option`),
    minimum: num(raw.minimum, `${what}.minimum`),
    maximum: num(raw.maximum, `${what}.maximum`),
  };
  const multiple = optNum(raw.multiple_of, `${what}.multiple_of`);
  const offset = optNum(raw.offset, `${what}.offset`);
  const fallback = optNum(raw.default, `${what}.default`);
  if (multiple !== undefined) result.multiple_of = multiple;
  if (offset !== undefined) result.offset = offset;
  if (fallback !== undefined) result.default = fallback;
  return result;
}

function choices(value: unknown, what: string): OptionChoices {
  const raw = record(value, what);
  const result: OptionChoices = { option: str(raw.option, `${what}.option`), values: strings(raw.values, `${what}.values`) };
  if (raw.default !== undefined && raw.default !== null) result.default = str(raw.default, `${what}.default`);
  return result;
}

function descriptor(value: unknown, what: string): CapabilityDescriptor {
  const raw = record(value, what);
  return {
    capability: str(raw.capability, `${what}.capability`),
    semantic_task: str(raw.semantic_task, `${what}.semantic_task`),
    input_formats: strings(raw.input_formats, `${what}.input_formats`),
    output_formats: strings(raw.output_formats, `${what}.output_formats`),
    input_modalities: strings(raw.input_modalities, `${what}.input_modalities`),
    output_modalities: strings(raw.output_modalities, `${what}.output_modalities`),
    availability: availability(raw.availability, `${what}.availability`),
    option_bounds: raw.option_bounds === undefined ? [] : list(raw.option_bounds, `${what}.option_bounds`, bound),
    voices: strings(raw.voices, `${what}.voices`),
    option_choices: raw.option_choices === undefined ? [] : list(raw.option_choices, `${what}.option_choices`, choices),
    image_roles: strings(raw.image_roles, `${what}.image_roles`),
  };
}

/** Who runs a model that does not run on this machine; null for one that does. */
function remoteProvider(raw: Fields): string | null {
  if (raw.execution_location !== 'remote') return null;
  if (raw.remote === undefined) return 'another machine';
  return str(record(raw.remote, 'remote').provider_name, 'remote.provider_name');
}

/** `get_model_capabilities`: the served model's descriptors, or the backend's refusal. */
export function decodeModelCapabilities(value: unknown): Decoded<ModelCapabilities> | { ok: 'refused'; failure: OperationFailure } {
  const failure = operationFailure(value);
  if (failure) return { ok: 'refused', failure };
  return decode(() => {
    const raw = record(value, 'capabilities reply');
    return {
      model: str(raw.model, 'model'),
      profile: str(raw.profile, 'profile'),
      max_request_bytes: num(raw.max_request_bytes, 'max_request_bytes'),
      remote_provider: remoteProvider(raw),
      capabilities: list(raw.capabilities, 'capabilities', descriptor),
    };
  });
}

function artifactRef(value: unknown, what: string): ArtifactRef {
  const raw = record(value, what);
  const id = str(raw.id, `${what}.id`);
  if (!/^[0-9a-f]{32}$/.test(id)) fail(`${what}.id is not an artifact id`);
  return {
    id,
    media_type: str(raw.media_type, `${what}.media_type`),
    bytes: num(raw.bytes, `${what}.bytes`),
    sha256: str(raw.sha256, `${what}.sha256`),
  };
}

function result(value: unknown): OperationResult {
  const raw = record(value, 'result');
  switch (raw.kind) {
    case 'text':
      return { kind: 'text', text: str(raw.text, 'result.text'), finish_reason: str(raw.finish_reason, 'result.finish_reason') };
    case 'embeddings':
      return {
        kind: 'embeddings',
        vectors: list(raw.vectors, 'result.vectors', (vector, what) => list(vector, what, (item, at) => num(item, at))),
      };
    case 'relevance_scores':
      return {
        kind: 'relevance_scores',
        results: list(raw.results, 'result.results', (entry, what) => {
          const score = record(entry, what);
          return { index: num(score.index, `${what}.index`), relevance_score: num(score.relevance_score, `${what}.relevance_score`) };
        }),
      };
    case 'audio': {
      const encoding = raw.encoding;
      if (encoding !== 'pcm_s16le' && encoding !== 'pcm_f32le') return fail('result.encoding is not a PCM encoding');
      return {
        kind: 'audio',
        encoding,
        sample_rate_hz: num(raw.sample_rate_hz, 'result.sample_rate_hz'),
        channels: num(raw.channels, 'result.channels'),
        sample_count: num(raw.sample_count, 'result.sample_count'),
        data_base64: str(raw.data_base64, 'result.data_base64'),
      };
    }
    case 'video':
      return {
        kind: 'video',
        artifact: artifactRef(raw.artifact, 'result.artifact'),
        width: num(raw.width, 'result.width'),
        height: num(raw.height, 'result.height'),
        frames: num(raw.frames, 'result.frames'),
        fps: num(raw.fps, 'result.fps'),
        seed: num(raw.seed, 'result.seed'),
      };
    case 'image': {
      const png = str(raw.png_base64, 'result.png_base64');
      // A PNG starts with 0x89 'P' 'N' 'G', which base64 encodes as "iVBORw0KGgo".
      if (!png.startsWith('iVBORw0KGgo')) return fail('result.png_base64 is not a PNG');
      const reason = raw.kept_area === undefined ? undefined : record(raw.kept_area, 'result.kept_area').reason;
      return {
        kind: 'image',
        png_base64: png,
        seed: raw.seed === undefined ? null : num(raw.seed, 'result.seed'),
        ...(reason === undefined ? {} : { kept_area_reason: str(reason, 'result.kept_area.reason') }),
      };
    }
    case 'mesh':
      return {
        kind: 'mesh',
        artifact: artifactRef(raw.artifact, 'result.artifact'),
        vertices: num(raw.vertices, 'result.vertices'),
        faces: num(raw.faces, 'result.faces'),
        seed: num(raw.seed, 'result.seed'),
      };
    default:
      return fail(`result.kind ${String(raw.kind)} is not one the desktop shows`);
  }
}

/** `run_model_operation`: the result, or the backend's refusal with its reason. */
export function decodeOperationReply(value: unknown): Decoded<OperationResult> | { ok: 'refused'; failure: OperationFailure } {
  const failure = operationFailure(value);
  if (failure) return { ok: 'refused', failure };
  return decode(() => result(record(value, 'operation reply').result));
}

function artifactRecord(value: unknown, what: string): ArtifactRecord {
  const raw = record(value, what);
  const ref = artifactRef(raw, what);
  return {
    ...ref,
    file: str(raw.file, `${what}.file`),
    created_unix: num(raw.created_unix, `${what}.created_unix`),
    facts: raw.facts && typeof raw.facts === 'object' && !Array.isArray(raw.facts) ? (raw.facts as Record<string, unknown>) : {},
  };
}

function nullableNum(value: unknown, what: string): number | null {
  return value === null || value === undefined ? null : num(value, what);
}

function nullableStr(value: unknown, what: string): string | null {
  return value === null || value === undefined ? null : str(value, what);
}

function retention(value: unknown): RetentionView {
  const raw = record(value, 'retention');
  const view: RetentionView = {
    max_bytes: nullableNum(raw.max_bytes, 'retention.max_bytes'),
    max_bytes_source: nullableStr(raw.max_bytes_source, 'retention.max_bytes_source'),
    max_age_seconds: nullableNum(raw.max_age_seconds, 'retention.max_age_seconds'),
    max_age_source: nullableStr(raw.max_age_source, 'retention.max_age_source'),
  };
  if (typeof raw.max_bytes_unavailable_reason === 'string') view.max_bytes_unavailable_reason = raw.max_bytes_unavailable_reason;
  if (typeof raw.max_age_unavailable_reason === 'string') view.max_age_unavailable_reason = raw.max_age_unavailable_reason;
  return view;
}

/** `list_generated_artifacts`: the store's artifacts, limits and recent evictions. */
export function decodeArtifactListing(value: unknown): Decoded<ArtifactListing> | { ok: 'refused'; failure: OperationFailure } {
  const failure = operationFailure(value);
  if (failure) return { ok: 'refused', failure };
  return decode(() => {
    const raw = record(value, 'artifact listing');
    return {
      artifacts: list(raw.artifacts, 'artifacts', artifactRecord),
      total_bytes: num(raw.total_bytes, 'total_bytes'),
      retention: retention(raw.retention),
      recent_evictions: list(raw.recent_evictions, 'recent_evictions', (entry, what) => {
        const eviction = record(entry, what);
        return {
          id: str(eviction.id, `${what}.id`),
          media_type: str(eviction.media_type, `${what}.media_type`),
          bytes: num(eviction.bytes, `${what}.bytes`),
          created_unix: num(eviction.created_unix, `${what}.created_unix`),
          evicted_unix: num(eviction.evicted_unix, `${what}.evicted_unix`),
          reason: str(eviction.reason, `${what}.reason`),
        };
      }),
    };
  });
}

/** `delete_generated_artifact`: true when deleted, or the refusal. */
export function decodeArtifactDeletion(value: unknown): Decoded<true> | { ok: 'refused'; failure: OperationFailure } {
  const failure = operationFailure(value);
  if (failure) return { ok: 'refused', failure };
  return decode(() => {
    if (record(value, 'deletion reply').deleted !== true) fail('deleted is not true');
    return true as const;
  });
}

/** The main process's save reply. */
export function decodeSaveArtifactOutcome(value: unknown): SaveArtifactOutcome {
  const raw: Fields = value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  if (raw.status === 'saved' && typeof raw.path === 'string') return { status: 'saved', path: raw.path };
  if (raw.status === 'cancelled') return { status: 'cancelled' };
  return { status: 'failed', reason: typeof raw.reason === 'string' ? raw.reason : 'the artifact could not be saved' };
}

/** Where the renderer reads an artifact's bytes (Electron's `pumas-artifact:` scheme). */
export function artifactUrl(id: string): string {
  return `pumas-artifact://${id}`;
}
