import { describe, expect, it } from 'vitest';
import { decodeArtifactListing, decodeModelCapabilities, decodeOperationReply, type CapabilityDescriptor } from '../../api/modelOperations';
import { base64ToBytes, boundValues, buildRequest, emptyDraft, emptyOptionText, numericOptions, pcmToWav, withoutExif, type TryDraft } from './tryOperation';

const target = { model: 'mms-tts', profile: 'torch-default', requestId: 'desktop-try-1' };

function descriptor(patch: Partial<CapabilityDescriptor>): CapabilityDescriptor {
  return {
    capability: 'speech_generation', semantic_task: 'text_to_speech', input_formats: ['text'],
    output_formats: ['pcm_s16le', 'pcm_f32le'], input_modalities: ['text'], output_modalities: ['audio'],
    availability: { state: 'available' }, option_bounds: [], voices: [], option_choices: [], image_roles: [],
    ...patch,
  };
}

function draft(base: CapabilityDescriptor, patch: Partial<TryDraft> = {}): TryDraft {
  return { ...emptyDraft(base), ...patch };
}

const png = { name: 'cat.png', type: 'image/png', size: 4, base64: 'iVBORw==' };

describe('buildRequest', () => {
  it('speaks with the declared output format and only a chosen voice', () => {
    const speech = descriptor({ voices: ['alba', 'bob'] });
    expect(buildRequest(speech, draft(speech, { text: 'Hello', output: 'pcm_f32le', voice: 'alba' }), target)).toEqual({
      ok: true,
      request: {
        contract_version: 1, request_id: 'desktop-try-1', model: 'mms-tts', profile: 'torch-default',
        capability: 'speech_generation', stream: false,
        input: { kind: 'text', text: 'Hello' }, output: 'pcm_f32le', options: { kind: 'speech', voice: 'alba' },
      },
    });
    const plain = buildRequest(speech, draft(speech, { text: 'Hello' }), target);
    expect(plain.ok && plain.request['options']).toEqual({ kind: 'speech' });
    expect(buildRequest(speech, draft(speech, {}), target)).toEqual({ ok: false, missing: 'Text' });
  });

  it('sends an audio file as encoding file for transcription', () => {
    const stt = descriptor({ capability: 'audio_transcription', input_formats: ['pcm_s16le', 'audio_file'], output_formats: ['text'] });
    const built = buildRequest(stt, draft(stt, { audio: { name: 'a.mp3', type: 'audio/mpeg', size: 3, base64: 'AAAA' } }), target);
    expect(built.ok && built.request['input']).toEqual({ kind: 'audio', encoding: 'file', data_base64: 'AAAA' });
    expect(built.ok && built.request['options']).toEqual({ kind: 'audio' });
    expect(buildRequest(stt, draft(stt, {}), target)).toEqual({ ok: false, missing: 'Audio file' });
  });

  it('edits an image only when the model declares image input', () => {
    const bounds = [
      { option: 'width', minimum: 64, maximum: 4096, multiple_of: 16, default: 1024 },
      { option: 'height', minimum: 64, maximum: 4096, multiple_of: 16, default: 1024 },
      { option: 'seed', minimum: 0, maximum: 4294967295 },
    ];
    const edit = descriptor({ capability: 'image_generation', input_formats: ['text', 'prompt'], output_formats: ['png_base64'],
      input_modalities: ['text', 'image'], output_modalities: ['image'], option_bounds: bounds });
    const built = buildRequest(edit, draft(edit, { text: 'make it orange', image: png }), target);
    expect(built.ok && built.request['input']).toEqual({
      kind: 'prompt', parts: [{ kind: 'text', text: 'make it orange' }, { kind: 'image', encoding: 'png', data_base64: 'iVBORw==' }],
    });
    expect(built.ok && built.request['options']).toEqual({ kind: 'image_generation', width: 1024, height: 1024 });
    expect(built.ok && built.request['output']).toEqual('png_base64');
    const textOnly = descriptor({ ...edit, input_modalities: ['text'] });
    const plain = buildRequest(textOnly, draft(textOnly, { text: 'a cat', image: png }), target);
    expect(plain.ok && plain.request['input']).toEqual({ kind: 'text', text: 'a cat' });
    expect(buildRequest(edit, draft(edit, { image: png }), target)).toEqual({ ok: false, missing: 'Prompt' });
  });

  it('sends a mask with its role only for a model that declares it, beside an image', () => {
    const edit = descriptor({ capability: 'image_generation', input_formats: ['text', 'prompt'], output_formats: ['png_base64'],
      input_modalities: ['text', 'image'], output_modalities: ['image'], image_roles: ['mask'],
      option_bounds: [
        { option: 'width', minimum: 64, maximum: 4096, multiple_of: 16, default: 1024 },
        { option: 'height', minimum: 64, maximum: 4096, multiple_of: 16, default: 1024 },
        { option: 'strength', minimum: 0, maximum: 1, default: 0.75 },
        // The limits of the image itself, which the form must not repeat.
        { option: 'width', minimum: 1, maximum: 4096 },
        { option: 'height', minimum: 1, maximum: 4096 },
      ] });
    expect(numericOptions(edit).map((bound) => bound.option)).toEqual(['width', 'height', 'strength']);
    const mask = { name: 'painted mask', type: 'image/png', size: 3, base64: 'AAAA' };
    const start = draft(edit, { text: 'a red door', image: png, mask });
    const source = { kind: 'image', encoding: 'png', data_base64: 'iVBORw==' };
    const built = buildRequest(edit, start, target);
    expect(built.ok && built.request['input']).toEqual({
      kind: 'prompt', parts: [{ kind: 'text', text: 'a red door' }, source, { kind: 'image', encoding: 'png', data_base64: 'AAAA', role: 'mask' }],
    });
    // Strength stays with the model unless it is typed.
    expect(built.ok && built.request['options']).toEqual({ kind: 'image_generation', width: 1024, height: 1024 });
    const strong = buildRequest(edit, { ...start, numbers: { ...start.numbers, strength: '0.9' } }, target);
    expect(strong.ok && strong.request['options']).toEqual({ kind: 'image_generation', width: 1024, height: 1024, strength: 0.9 });

    const undeclared = buildRequest({ ...edit, image_roles: [] }, start, target);
    expect(undeclared.ok && undeclared.request['input']).toEqual({ kind: 'prompt', parts: [{ kind: 'text', text: 'a red door' }, source] });
    const withoutImage = buildRequest(edit, { ...start, image: null }, target);
    expect(withoutImage.ok && withoutImage.request['input']).toEqual({ kind: 'text', text: 'a red door' });
  });

  it('says what an empty option does', () => {
    expect(emptyOptionText({ option: 'steps', minimum: 1, maximum: 9, default: 4 })).toBe('Saved setting, else 4');
    expect(emptyOptionText({ option: 'seed', minimum: 0, maximum: 9 })).toBe('Saved setting, else runtime default');
    expect(emptyOptionText({ option: 'strength', minimum: 0, maximum: 1, default: 0.75 })).toBe('Model default 0.75');
    expect(emptyOptionText({ option: 'max_tokens', minimum: 1, maximum: 9 }, true)).toBe('Provider default');
  });

  it('asks a chat model, with an image only where the model takes one', () => {
    const chat = descriptor({ capability: 'chat_generation', input_formats: ['messages'], input_modalities: ['text', 'image'],
      option_bounds: [{ option: 'max_tokens', minimum: 1, maximum: 4096 }] });
    expect(buildRequest(chat, draft(chat), target)).toEqual({ ok: false, missing: 'Message' });
    const plain = buildRequest(chat, draft(chat, { text: ' hello ', numbers: { max_tokens: '50' } }), target);
    expect(plain.ok && plain.request).toMatchObject({
      capability: 'chat_generation', output: 'text', stream: false, options: { kind: 'text_generation', max_tokens: 50 },
      input: { kind: 'messages', messages: [{ role: 'user', content: 'hello' }] },
    });
    const seen = buildRequest(chat, draft(chat, { text: 'what is this', image: png }), target);
    expect(seen.ok && seen.request['input']).toEqual({ kind: 'messages', messages: [{ role: 'user', content: [
      { kind: 'text', text: 'what is this' }, { kind: 'image', encoding: 'png', data_base64: 'iVBORw==' }] }] });
    const blind = descriptor({ ...chat, input_modalities: ['text'] });
    const text = buildRequest(blind, draft(blind, { text: 'hello', image: png }), target);
    expect(text.ok && text.request['input']).toEqual({ kind: 'messages', messages: [{ role: 'user', content: 'hello' }] });
  });

  it('reranks one document per line with a declared top_n', () => {
    const rerank = descriptor({ capability: 'rerank', input_formats: ['rerank'], output_formats: ['relevance_scores'],
      option_bounds: [{ option: 'top_n', minimum: 1, maximum: 100 }, { option: 'input_tokens', minimum: 1, maximum: 512 }] });
    expect(numericOptions(rerank).map((bound) => bound.option)).toEqual(['top_n']);
    const built = buildRequest(rerank, draft(rerank, { text: 'cats', lines: 'a cat\n\n a dog \n', numbers: { top_n: '1' } }), target);
    expect(built.ok && built.request['input']).toEqual({ kind: 'rerank', query: 'cats', documents: ['a cat', 'a dog'] });
    expect(built.ok && built.request['options']).toEqual({ kind: 'rerank', top_n: 1 });
  });

  it('embeds several lines as a batch only when the model takes one', () => {
    const embed = descriptor({ capability: 'text_embedding', input_formats: ['text', 'text_batch'], output_formats: ['embeddings_float32'] });
    const batch = buildRequest(embed, draft(embed, { lines: 'one\ntwo' }), target);
    expect(batch.ok && batch.request['input']).toEqual({ kind: 'text_batch', texts: ['one', 'two'] });
    const single = descriptor({ ...embed, input_formats: ['text'] });
    const joined = buildRequest(single, draft(single, { lines: 'one\ntwo' }), target);
    expect(joined.ok && joined.request['input']).toEqual({ kind: 'text', text: 'one\ntwo' });
  });

  it('prefills a video pipeline defaults and requires the sizes it does not declare', () => {
    const video = descriptor({
      capability: 'video_generation', input_formats: ['text', 'prompt'], output_formats: ['video_artifact'], input_modalities: ['text', 'image'],
      option_bounds: [
        { option: 'width', minimum: 32, maximum: 4294967295, multiple_of: 32, default: 768 },
        { option: 'height', minimum: 32, maximum: 4294967295, multiple_of: 32, default: 512 },
        { option: 'frames', minimum: 1, maximum: 4294967295, multiple_of: 8, offset: 1 },
        { option: 'seed', minimum: 0, maximum: 4294967295 },
      ],
    });
    const start = emptyDraft(video);
    expect(start.numbers).toEqual({ width: '768', height: '512' });
    expect(buildRequest(video, { ...start, text: 'a fox' }, target)).toEqual({ ok: false, missing: 'Frames' });
    const built = buildRequest(video, { ...start, text: 'a fox', image: png, numbers: { ...start.numbers, frames: '25' } }, target);
    expect(built.ok && built.request['input']).toEqual({ kind: 'prompt', parts: [{ kind: 'text', text: 'a fox' }, { kind: 'image', encoding: 'png', data_base64: 'iVBORw==' }] });
    expect(built.ok && built.request['options']).toEqual({ kind: 'video_generation', width: 768, height: 512, frames: 25 });
  });

  it('sends the chosen sampler and scheduler with steps and guidance for an image', () => {
    const image = descriptor({
      capability: 'image_generation', input_formats: ['text'], output_formats: ['png_base64'], output_modalities: ['image'],
      option_bounds: [
        { option: 'width', minimum: 64, maximum: 4096, multiple_of: 32, default: 1024 },
        { option: 'height', minimum: 64, maximum: 4096, multiple_of: 32, default: 1024 },
        { option: 'steps', minimum: 1, maximum: 1000, default: 6 },
        { option: 'guidance', minimum: 0, maximum: 1000, default: 1 },
      ],
      option_choices: [
        { option: 'sampling_method', values: ['euler', 'lcm'], default: 'euler' },
        { option: 'scheduler', values: ['discrete', 'karras'] },
      ],
    });
    expect(numericOptions(image).map((bound) => bound.option)).toEqual(['width', 'height', 'steps', 'guidance']);
    // Steps and guidance start empty so the model's saved settings apply.
    const omitted = buildRequest(image, draft(image, { text: 'a lake' }), target);
    expect(omitted.ok && omitted.request['options']).toEqual({ kind: 'image_generation', width: 1024, height: 1024 });
    const start = emptyDraft(image);
    const built = buildRequest(
      image,
      { ...start, text: 'a lake', numbers: { ...start.numbers, steps: '6', guidance: '1' }, choices: { sampling_method: 'lcm', scheduler: '' } },
      target,
    );
    expect(built.ok && built.request['options']).toEqual({
      kind: 'image_generation', width: 1024, height: 1024, steps: 6, guidance: 1, sampling_method: 'lcm',
    });
  });

  it('sends one image for an image-to-3D model with the chosen declared options', () => {
    const mesh = descriptor({
      capability: 'mesh_generation', input_formats: ['png_base64', 'jpeg_base64'], output_formats: ['mesh_artifact'], input_modalities: ['image'],
      option_bounds: [{ option: 'resolution', minimum: 512, maximum: 1536, multiple_of: 512 }],
      option_choices: [{ option: 'uv_unwrap', values: ['atlas', 'box'] }],
    });
    expect(buildRequest(mesh, draft(mesh, { text: 'ignored' }), target)).toEqual({ ok: false, missing: 'Image' });
    const built = buildRequest(mesh, draft(mesh, { image: png, numbers: { resolution: '1024' }, choices: { uv_unwrap: 'box', texture_format: '' } }), target);
    expect(built.ok && built.request['input']).toEqual({ kind: 'image', encoding: 'png', data_base64: 'iVBORw==' });
    expect(built.ok && built.request['options']).toEqual({ kind: 'mesh_generation', resolution: 1024, uv_unwrap: 'box' });
  });
});

describe('presentation helpers', () => {
  it('lists the exact values of a small stepped bound', () => {
    expect(boundValues({ option: 'resolution', minimum: 512, maximum: 1536, multiple_of: 512 })).toEqual([512, 1024, 1536]);
    expect(boundValues({ option: 'width', minimum: 32, maximum: 4294967295, multiple_of: 32 })).toBeNull();
    expect(boundValues({ option: 'seed', minimum: 0, maximum: 10 })).toBeNull();
  });

  it('wraps PCM in a playable WAV header', () => {
    const wav = pcmToWav(new Uint8Array([1, 0, 2, 0]), { encoding: 'pcm_s16le', sampleRate: 16000, channels: 1 });
    const view = new DataView(wav.buffer);
    expect(new TextDecoder().decode(wav.slice(0, 4))).toBe('RIFF');
    expect(view.getUint32(24, true)).toBe(16000);
    expect(view.getUint16(34, true)).toBe(16);
    expect(view.getUint32(40, true)).toBe(4);
    expect(Array.from(wav.slice(44))).toEqual([1, 0, 2, 0]);
    expect(Array.from(base64ToBytes('AQID'))).toEqual([1, 2, 3]);
  });
});

describe('model operation decoders', () => {
  it('keeps descriptor declarations and tolerates additive fields', () => {
    const decoded = decodeModelCapabilities({
      model: 'trellis', profile: 'trellis-default', max_request_bytes: 33554432, future_field: true,
      capabilities: [{ capability: 'mesh_generation', semantic_task: 'image_to_3d', input_formats: ['png_base64'], output_formats: ['mesh_artifact'],
        input_modalities: ['image'], output_modalities: ['mesh'], streaming: true, availability: { state: 'available' },
        option_bounds: [{ option: 'resolution', minimum: 512, maximum: 1536, multiple_of: 512 }],
        option_choices: [{ option: 'background_removal', values: ['auto', 'matting'], default: 'auto' }] }],
    });
    expect(decoded.ok).toBe(true);
    expect(decoded.ok === true && decoded.value.capabilities[0]?.option_choices[0]?.default).toBe('auto');
    expect(decodeModelCapabilities({ model: 'x', profile: 'y', max_request_bytes: 'big', capabilities: [] }).ok).toBe(false);
  });

  it('keeps a refusal reason verbatim and rejects an unknown result', () => {
    expect(decodeOperationReply({ contract_version: 1, request_id: null, error: { code: 'unsupported_modality', outcome: 'not_admitted', message: 'mesh_generation accepts image' } }))
      .toEqual({ ok: 'refused', failure: { code: 'unsupported_modality', message: 'mesh_generation accepts image' } });
    expect(decodeOperationReply({ result: { kind: 'hologram' } }).ok).toBe(false);
    const mesh = decodeOperationReply({ result: { kind: 'mesh', artifact: { id: 'a'.repeat(32), media_type: 'model/gltf-binary', bytes: 10, sha256: 'b'.repeat(64) }, vertices: 3, faces: 1, seed: 7 } });
    expect(mesh.ok === true && mesh.value.kind).toBe('mesh');
    expect(decodeOperationReply({ result: { kind: 'video', artifact: { id: '../x', media_type: 'video/webm', bytes: 1, sha256: '' }, width: 1, height: 1, frames: 1, fps: 1, seed: 1 } }).ok).toBe(false);
    const image = decodeOperationReply({ result: { kind: 'image', png_base64: 'iVBORw0KGgoAAAA', seed: 9 } });
    expect(image.ok === true && image.value).toEqual({ kind: 'image', png_base64: 'iVBORw0KGgoAAAA', seed: 9 });
    expect(decodeOperationReply({ result: { kind: 'image', png_base64: '/9j/4AAQ', seed: 9 } }).ok).toBe(false);
    const edit = (kept_area: unknown) => decodeOperationReply({ result: { kind: 'image', png_base64: 'iVBORw0KGgoAAAA', seed: 9, kept_area } });
    expect(edit({ state: 'exact' })).toEqual(image);
    expect(edit({ state: 'scaled', reason: 'another size' })).toMatchObject({ value: { kept_area_reason: 'another size' } });
  });

  it('reads the artifact store listing with a limit that is not in force', () => {
    const decoded = decodeArtifactListing({
      artifacts: [], total_bytes: 0, recent_evictions: [],
      retention: { max_bytes: null, max_bytes_source: null, max_bytes_unavailable_reason: 'PUMAS_GENERATED_ARTIFACTS_MAX_BYTES is not a number', max_age_seconds: 60, max_age_source: 'setting' },
    });
    expect(decoded.ok === true && decoded.value.retention.max_bytes_unavailable_reason).toContain('MAX_BYTES');
  });
});

describe('withoutExif', () => {
  it('drops the Exif segment and keeps every other byte', () => {
    const start = [0xff, 0xd8];
    const jfif = [0xff, 0xe0, 0, 4, 1, 2];
    const exif = [0xff, 0xe1, 0, 9, 0x45, 0x78, 0x69, 0x66, 0, 0, 6];
    const xmp = [0xff, 0xe1, 0, 6, 0x68, 0x74, 0x74, 0x70];
    const scan = [0xff, 0xda, 0, 2, 7, 0xff, 0xe1, 0xff, 0xd9];
    expect([...withoutExif(new Uint8Array([...start, ...jfif, ...exif, ...xmp, ...scan]))]).toEqual([...start, ...jfif, ...xmp, ...scan]);
    const plain = new Uint8Array([...start, ...jfif, ...scan]);
    expect(withoutExif(plain)).toEqual(plain);
  });

  it('drops the Exif chunk of a PNG and keeps every other byte', () => {
    const chunk = (name: string, data: number[]) => [0, 0, 0, data.length, ...Array.from(name, (letter) => letter.charCodeAt(0)), ...data, 1, 2, 3, 4];
    const signature = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    const before = chunk('IHDR', [5, 6]);
    const after = [...chunk('IDAT', [7]), ...chunk('IEND', [])];
    expect([...withoutExif(new Uint8Array([...signature, ...before, ...chunk('eXIf', [9, 9, 9]), ...after]))]).toEqual([...signature, ...before, ...after]);
  });
});
