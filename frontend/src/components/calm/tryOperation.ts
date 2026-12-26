/**
 * Requests the "Try it" panel sends, built from what a served model's
 * capability descriptor declares. The backend owns every rule: the formats
 * and modalities offered here are the descriptor's, values are checked
 * against its declared bounds by the backend, and anything it refuses comes
 * back with its reason. This module only maps a filled form onto the
 * model-operation request grammar (`docs/contracts/model-operations-v1.md`).
 */
import type { CapabilityDescriptor, OptionBound, OptionChoices } from '../../api/modelOperations';

/** Capabilities this panel has a form and a result view for. */
export const TRY_CAPABILITIES = [
  'chat_generation',
  'image_generation',
  'audio_transcription',
  'speech_generation',
  'video_generation',
  'mesh_generation',
  'rerank',
  'text_embedding',
] as const;
export type TryCapability = (typeof TRY_CAPABILITIES)[number];

export function isTryCapability(capability: string): capability is TryCapability {
  return (TRY_CAPABILITIES as readonly string[]).includes(capability);
}

/** A file read for a request: its bytes as base64 and what it is. */
export interface FileInput {
  name: string;
  type: string;
  size: number;
  base64: string;
}

export interface TryDraft {
  text: string;
  /** Rerank documents or embedding inputs, one per line. */
  lines: string;
  audio: FileInput | null;
  image: FileInput | null;
  /** Where the image may change: white changes, black is kept. */
  mask: FileInput | null;
  voice: string;
  output: string;
  /** Numeric options as typed; empty means omitted. */
  numbers: Record<string, string>;
  /** Named-value options; empty means the runtime default. */
  choices: Record<string, string>;
}

/**
 * Options a model's saved inference settings fill when a request omits them,
 * so the panel leaves them empty instead of sending the runtime's default.
 */
const SAVED_SETTING_OPTIONS: readonly string[] = ['max_tokens', 'steps', 'guidance', 'seed', 'fps'];

/** Options only some requests can carry, so the panel sends them only when typed. */
const TYPED_ONLY_OPTIONS: readonly string[] = ['strength'];

export function emptyDraft(descriptor: CapabilityDescriptor): TryDraft {
  const numbers: Record<string, string> = {};
  for (const bound of descriptor.option_bounds) {
    if (bound.default !== undefined && ![...SAVED_SETTING_OPTIONS, ...TYPED_ONLY_OPTIONS].includes(bound.option)) {
      numbers[bound.option] = String(bound.default);
    }
  }
  return {
    text: '',
    lines: '',
    audio: null,
    image: null,
    mask: null,
    voice: '',
    output: descriptor.output_formats[0] ?? '',
    numbers,
    choices: {},
  };
}

/** Names the panel shows for capabilities and options (backend identifiers otherwise). */
export const CAPABILITY_LABELS: Record<TryCapability, string> = {
  chat_generation: 'Chat',
  image_generation: 'Image',
  audio_transcription: 'Speech to text',
  speech_generation: 'Text to speech',
  video_generation: 'Video',
  mesh_generation: '3D mesh',
  rerank: 'Rerank',
  text_embedding: 'Embed',
};

export function optionLabel(option: string): string {
  const words = option.replaceAll('_', ' ');
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** Options each request's grammar can carry; the descriptor declares their bounds. */
const REQUEST_OPTIONS: Partial<Record<TryCapability, readonly string[]>> = {
  chat_generation: ['max_tokens'],
  image_generation: ['width', 'height', 'steps', 'guidance', 'seed', 'strength'],
  video_generation: ['width', 'height', 'frames', 'fps', 'seed', 'steps', 'guidance'],
  mesh_generation: ['seed', 'resolution'],
  rerank: ['top_n'],
};

/** Video options the request grammar requires (no runtime default is sent for them). */
const REQUIRED_OPTIONS: Partial<Record<TryCapability, readonly string[]>> = {
  image_generation: ['width', 'height'],
  video_generation: ['width', 'height', 'frames'],
};

/**
 * The numeric options to show: those the request carries and the descriptor
 * bounds. A model that takes an image also lists that image's own `width` and
 * `height` limits, after the output's.
 */
export function numericOptions(descriptor: CapabilityDescriptor): OptionBound[] {
  if (!isTryCapability(descriptor.capability)) return [];
  const carried = REQUEST_OPTIONS[descriptor.capability] ?? [];
  return carried.flatMap((option) => descriptor.option_bounds.find((bound) => bound.option === option) ?? []);
}

export function isRequiredOption(capability: TryCapability, option: string): boolean {
  return (REQUIRED_OPTIONS[capability] ?? []).includes(option);
}

/**
 * The exact values a stepped bound allows, when there are few enough to pick
 * from (trellis.cpp resolutions, for example); otherwise null.
 */
export function boundValues(bound: OptionBound, limit = 12): number[] | null {
  const step = bound.multiple_of;
  if (!step || step <= 0) return null;
  const offset = bound.offset ?? 0;
  const first = Math.ceil((bound.minimum - offset) / step);
  const last = Math.floor((bound.maximum - offset) / step);
  if (last < first || last - first + 1 > limit) return null;
  return Array.from({ length: last - first + 1 }, (_, index) => offset + (first + index) * step);
}

/** Help text for a bound, in the descriptor's own terms. */
export function boundHint(bound: OptionBound): string {
  const parts: string[] = [];
  const huge = 4_000_000_000;
  if (bound.maximum >= huge) parts.push(`at least ${bound.minimum}`);
  else parts.push(`${bound.minimum} to ${bound.maximum}`);
  if (bound.multiple_of) {
    parts.push(bound.offset ? `${bound.offset} plus a multiple of ${bound.multiple_of}` : `a multiple of ${bound.multiple_of}`);
  }
  if (bound.default !== undefined) parts.push(`model default ${bound.default}`);
  return parts.join(', ');
}

/** What an optional number does when it is left empty. Only local models have saved settings. */
export function emptyOptionText(bound: OptionBound, remote = false): string {
  if (remote) return 'Provider default';
  const fallback = bound.default !== undefined ? String(bound.default) : null;
  if (TYPED_ONLY_OPTIONS.includes(bound.option)) return fallback ? `Model default ${fallback}` : 'Model default';
  return fallback ? `Saved setting, else ${fallback}` : 'Saved setting, else runtime default';
}

/** What an option does, where its name does not say. */
export function optionMeaning(option: string): string {
  return option === 'strength' ? 'How far the source image may change. ' : '';
}

/** The descriptor's choices for the named-value options its request carries. */
export function choiceOptions(descriptor: CapabilityDescriptor): OptionChoices[] {
  return descriptor.option_choices;
}

/** The named values chosen in the form; an empty choice means the runtime default. */
function chosenValues(draft: TryDraft): Record<string, string> {
  return Object.fromEntries(Object.entries(draft.choices).filter(([, value]) => value));
}

export function acceptsModality(descriptor: CapabilityDescriptor, modality: string): boolean {
  return descriptor.input_modalities.includes(modality);
}

export function takesMask(descriptor: CapabilityDescriptor): boolean {
  return descriptor.image_roles.includes('mask');
}

function imagePart(image: FileInput): { kind: 'image'; encoding: 'png' | 'jpeg'; data_base64: string } {
  return { kind: 'image', encoding: image.type === 'image/png' ? 'png' : 'jpeg', data_base64: image.base64 };
}

function lines(text: string): string[] {
  return text.split('\n').map((line) => line.trim()).filter(Boolean);
}

export type BuildOutcome = { ok: true; request: Record<string, unknown> } | { ok: false; missing: string };

function numbersFor(descriptor: CapabilityDescriptor, draft: TryDraft): Record<string, number> | string {
  const capability = descriptor.capability as TryCapability;
  const values: Record<string, number> = {};
  for (const bound of numericOptions(descriptor)) {
    const typed = (draft.numbers[bound.option] ?? '').trim();
    if (!typed) {
      if (isRequiredOption(capability, bound.option)) return optionLabel(bound.option);
      continue;
    }
    const value = Number(typed);
    // The backend checks bounds; only a non-number cannot be sent at all.
    if (!Number.isFinite(value)) return optionLabel(bound.option);
    values[bound.option] = value;
  }
  for (const option of REQUIRED_OPTIONS[capability] ?? []) {
    if (!(option in values)) return optionLabel(option);
  }
  return values;
}

/**
 * The model-operation request for a filled form, or the first missing input.
 * Inputs follow the descriptor: an image goes into a generation prompt only
 * when the capability declares image input.
 */
export function buildRequest(
  descriptor: CapabilityDescriptor,
  draft: TryDraft,
  target: { model: string; profile: string; requestId: string }
): BuildOutcome {
  const base = { contract_version: 1, request_id: target.requestId, model: target.model, profile: target.profile, capability: descriptor.capability, stream: false };
  const numbers = numbersFor(descriptor, draft);
  if (typeof numbers === 'string') return { ok: false, missing: numbers };
  switch (descriptor.capability as TryCapability) {
    case 'chat_generation': {
      const text = draft.text.trim();
      if (!text) return { ok: false, missing: 'Message' };
      const image = draft.image && acceptsModality(descriptor, 'image') ? draft.image : null;
      const content = image ? [{ kind: 'text', text }, imagePart(image)] : text;
      return {
        ok: true,
        request: { ...base, input: { kind: 'messages', messages: [{ role: 'user', content }] }, output: 'text', options: { kind: 'text_generation', ...numbers } },
      };
    }
    case 'audio_transcription':
      if (!draft.audio) return { ok: false, missing: 'Audio file' };
      return { ok: true, request: { ...base, input: { kind: 'audio', encoding: 'file', data_base64: draft.audio.base64 }, output: 'text', options: { kind: 'audio' } } };
    case 'speech_generation':
      if (!draft.text.trim()) return { ok: false, missing: 'Text' };
      return {
        ok: true,
        request: { ...base, input: { kind: 'text', text: draft.text }, output: draft.output, options: { kind: 'speech', ...(draft.voice ? { voice: draft.voice } : {}) } },
      };
    case 'text_embedding': {
      const inputs = lines(draft.lines);
      if (inputs.length === 0) return { ok: false, missing: 'Text' };
      const input = inputs.length === 1 || !descriptor.input_formats.includes('text_batch')
        ? { kind: 'text', text: inputs.join('\n') }
        : { kind: 'text_batch', texts: inputs };
      return { ok: true, request: { ...base, input, output: 'embeddings_float32', options: { kind: 'embeddings' } } };
    }
    case 'rerank': {
      const documents = lines(draft.lines);
      if (!draft.text.trim()) return { ok: false, missing: 'Query' };
      if (documents.length === 0) return { ok: false, missing: 'Documents' };
      return { ok: true, request: { ...base, input: { kind: 'rerank', query: draft.text.trim(), documents }, output: 'relevance_scores', options: { kind: 'rerank', ...numbers } } };
    }
    case 'image_generation': {
      if (!draft.text.trim()) return { ok: false, missing: 'Prompt' };
      // A reference image makes it an edit, when the model declares image input.
      const image = draft.image && acceptsModality(descriptor, 'image') ? draft.image : null;
      const mask = image && draft.mask && takesMask(descriptor) ? [{ ...imagePart(draft.mask), role: 'mask' }] : [];
      const input = image
        ? { kind: 'prompt', parts: [{ kind: 'text', text: draft.text.trim() }, imagePart(image), ...mask] }
        : { kind: 'text', text: draft.text.trim() };
      return { ok: true, request: { ...base, input, output: 'png_base64', options: { kind: 'image_generation', ...numbers, ...chosenValues(draft) } } };
    }
    case 'video_generation': {
      const image = draft.image && acceptsModality(descriptor, 'image') ? draft.image : null;
      if (!draft.text.trim() && !image) return { ok: false, missing: 'Prompt' };
      const parts = [
        ...(draft.text.trim() ? [{ kind: 'text', text: draft.text.trim() }] : []),
        ...(image ? [imagePart(image)] : []),
      ];
      const input = image ? { kind: 'prompt', parts } : { kind: 'text', text: draft.text.trim() };
      return { ok: true, request: { ...base, input, output: 'video_artifact', options: { kind: 'video_generation', ...numbers, ...chosenValues(draft) } } };
    }
    case 'mesh_generation': {
      const text = acceptsModality(descriptor, 'text') ? draft.text.trim() : '';
      if (!draft.image && !text) return { ok: false, missing: 'Image' };
      const parts = [...(text ? [{ kind: 'text', text }] : []), ...(draft.image ? [imagePart(draft.image)] : [])];
      const input = draft.image && !text ? imagePart(draft.image) : { kind: 'prompt', parts };
      return { ok: true, request: { ...base, input, output: 'mesh_artifact', options: { kind: 'mesh_generation', ...numbers, ...chosenValues(draft) } } };
    }
  }
}

/** A WAV file around PCM samples the backend returned, for playback. */
export function pcmToWav(
  pcm: Uint8Array,
  format: { encoding: 'pcm_s16le' | 'pcm_f32le'; sampleRate: number; channels: number }
): Uint8Array<ArrayBuffer> {
  const bytesPerSample = format.encoding === 'pcm_f32le' ? 4 : 2;
  const header = new ArrayBuffer(44);
  const view = new DataView(header);
  const ascii = (offset: number, text: string) => {
    for (let index = 0; index < text.length; index += 1) view.setUint8(offset + index, text.charCodeAt(index));
  };
  ascii(0, 'RIFF');
  view.setUint32(4, 36 + pcm.byteLength, true);
  ascii(8, 'WAVE');
  ascii(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, format.encoding === 'pcm_f32le' ? 3 : 1, true);
  view.setUint16(22, format.channels, true);
  view.setUint32(24, format.sampleRate, true);
  view.setUint32(28, format.sampleRate * format.channels * bytesPerSample, true);
  view.setUint16(32, format.channels * bytesPerSample, true);
  view.setUint16(34, bytesPerSample * 8, true);
  ascii(36, 'data');
  view.setUint32(40, pcm.byteLength, true);
  const wav = new Uint8Array(44 + pcm.byteLength);
  wav.set(new Uint8Array(header), 0);
  wav.set(pcm, 44);
  return wav;
}

export function base64ToBytes(base64: string): Uint8Array {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

export function bytesToBase64(bytes: Uint8Array): string {
  let binary = '';
  const chunk = 0x8000;
  for (let index = 0; index < bytes.length; index += chunk) {
    binary += String.fromCharCode(...bytes.subarray(index, index + chunk));
  }
  return btoa(binary);
}

/** A PNG or JPEG without its Exif data, which holds the orientation; every other byte is kept. */
export function withoutExif(image: Uint8Array): Uint8Array<ArrayBuffer> {
  const kept = image[0] === 0x89 ? pngWithoutExif(image) : jpegWithoutExif(image);
  const out = new Uint8Array(kept.reduce((length, piece) => length + piece.length, 0));
  let at = 0;
  for (const piece of kept) {
    out.set(piece, at);
    at += piece.length;
  }
  return out;
}

function ascii(bytes: Uint8Array, start: number): string {
  return String.fromCharCode(...bytes.subarray(start, start + 4));
}

/** After the signature, chunks: a length of the data, a name, the data and a checksum. */
function pngWithoutExif(png: Uint8Array): Uint8Array[] {
  const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
  const kept = [png.subarray(0, 8)];
  let offset = 8;
  while (offset + 12 <= png.length) {
    const end = offset + 12 + view.getUint32(offset);
    if (ascii(png, offset + 4) !== 'eXIf') kept.push(png.subarray(offset, end));
    offset = end;
  }
  kept.push(png.subarray(offset));
  return kept;
}

function jpegWithoutExif(jpeg: Uint8Array): Uint8Array[] {
  const kept: Uint8Array[] = [jpeg.subarray(0, 2)];
  let offset = 2;
  // Segments before the first scan: a marker, then a length that counts itself.
  while (jpeg[offset] === 0xff && jpeg[offset + 1] !== 0xda && offset + 4 <= jpeg.length) {
    const end = offset + 2 + (((jpeg[offset + 2] ?? 0) << 8) | (jpeg[offset + 3] ?? 0));
    const exif = jpeg[offset + 1] === 0xe1 && ascii(jpeg, offset + 4) === 'Exif';
    if (!exif) kept.push(jpeg.subarray(offset, end));
    offset = end;
  }
  kept.push(jpeg.subarray(offset));
  return kept;
}
