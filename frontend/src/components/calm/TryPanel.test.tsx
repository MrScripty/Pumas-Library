import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { TryPanel } from './TryPanel';

const getCapabilities = vi.fn<(model: string, profile?: string | null) => Promise<unknown>>();
const runOperation = vi.fn<(request: Record<string, unknown>) => Promise<unknown>>();
const saveArtifact = vi.fn<(id: string, name?: string | null) => Promise<unknown>>();

vi.mock('../../api/adapter', () => ({
  isAPIAvailable: () => true,
  api: {
    get_model_capabilities: (model: string, profile?: string | null) => getCapabilities(model, profile),
    run_model_operation: (request: Record<string, unknown>) => runOperation(request),
    save_generated_artifact: (id: string, name?: string | null) => saveArtifact(id, name),
  },
}));

function descriptor(capability: string, patch: Record<string, unknown> = {}) {
  return {
    capability, semantic_task: capability, input_formats: ['text'], output_formats: ['text'],
    input_modalities: ['text'], output_modalities: ['text'], streaming: false,
    availability: { state: 'available' }, option_bounds: [], ...patch,
  };
}

function capabilities(...descriptors: unknown[]) {
  return { supported_contract_versions: [1], model: 'served', profile: 'torch-default', max_request_bytes: 33554432,
    max_response_bytes: 33554432, max_stream_event_bytes: 262144, modalities: { input: [], output: [] }, capabilities: descriptors };
}

beforeEach(() => {
  vi.resetAllMocks();
  URL.createObjectURL = vi.fn(() => 'blob:speech');
  URL.revokeObjectURL = vi.fn();
});

describe('TryPanel', () => {
  it('offers the declared voices and plays the returned speech', async () => {
    getCapabilities.mockResolvedValue(capabilities(
      descriptor('speech_generation', { output_formats: ['pcm_s16le', 'pcm_f32le'], voices: ['alba', 'bob'] }),
      descriptor('chat_generation'),
    ));
    runOperation.mockResolvedValue({ contract_version: 1, request_id: 'x', result: {
      kind: 'audio', encoding: 'pcm_s16le', sample_rate_hz: 16000, channels: 1, sample_count: 2, data_base64: 'AQACAA==' } });
    render(<TryPanel model="served" profile="torch-default" />);
    expect(getCapabilities).toHaveBeenCalledWith('served', 'torch-default');
    const voice = await screen.findByLabelText(/Voice/);
    expect(within(voice).getAllByRole('option').map((option) => option.textContent)).toEqual(['Default voice', 'alba', 'bob']);
    fireEvent.change(voice, { target: { value: 'bob' } });
    fireEvent.change(screen.getByLabelText('Text to speak'), { target: { value: 'Hello there' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    expect(await screen.findByLabelText('Generated speech')).toHaveAttribute('src', 'blob:speech');
    const request = runOperation.mock.calls[0]?.[0];
    expect(request).toMatchObject({ model: 'served', profile: 'torch-default', capability: 'speech_generation',
      output: 'pcm_s16le', options: { kind: 'speech', voice: 'bob' }, input: { kind: 'text', text: 'Hello there' } });
  });

  it('shows a cloud model’s answer, that it stopped early, and an image without a seed', async () => {
    getCapabilities.mockResolvedValue({ ...capabilities(
      descriptor('chat_generation', { input_formats: ['messages'] }),
      descriptor('image_generation', { output_formats: ['png_base64'], option_bounds: [
        { option: 'width', minimum: 1, maximum: 4096, default: 64 }, { option: 'height', minimum: 1, maximum: 4096, default: 64 }] }),
    ), execution_location: 'remote' });
    runOperation.mockResolvedValueOnce({ contract_version: 1, request_id: 'x', result: { kind: 'text', text: 'Hi.', finish_reason: 'length' } });
    render(<TryPanel model="openai:small" profile="openai" />);
    fireEvent.change(await screen.findByLabelText('Message'), { target: { value: 'hello' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    expect(await screen.findByLabelText('Answer')).toHaveTextContent('Hi.');
    expect(screen.getByText('The answer stopped at the output limit.')).toBeInTheDocument();

    runOperation.mockResolvedValueOnce({ contract_version: 1, request_id: 'y', result: { kind: 'image', png_base64: 'iVBORw0KGgoA' } });
    fireEvent.click(screen.getByRole('radio', { name: 'Image' }));
    fireEvent.change(await screen.findByLabelText('Prompt'), { target: { value: 'a red door' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    expect(await screen.findByAltText('Generated from the prompt')).toBeInTheDocument();
    expect(screen.queryByText(/seed/)).toBeNull();
  });

  it('says when the model runs somewhere else', async () => {
    getCapabilities.mockResolvedValue({ ...capabilities(descriptor('chat_generation')), execution_location: 'remote' });
    const { container, unmount } = render(<TryPanel model="served" profile="elsewhere" />);
    await waitFor(() => expect(container.querySelector('.remote-badge')).toHaveTextContent('another machine'));
    unmount();
    getCapabilities.mockResolvedValue({ ...capabilities(descriptor('chat_generation')), execution_location: 'local' });
    const local = render(<TryPanel model="served" profile="here" />);
    await waitFor(() => expect(local.container.querySelector('[role="status"]')).toBeNull());
    expect(local.container.querySelector('.remote-badge')).toBeNull();
  });

  it('shows the backend refusal with its reason and code', async () => {
    getCapabilities.mockResolvedValue(capabilities(descriptor('rerank', { input_formats: ['rerank'], output_formats: ['relevance_scores'] })));
    runOperation.mockResolvedValue({ contract_version: 1, request_id: 'x',
      error: { code: 'invalid_request', outcome: 'not_admitted', message: 'documents exceed the runtime batch of 64' } });
    render(<TryPanel model="served" profile="p" />);
    fireEvent.change(await screen.findByLabelText('Query'), { target: { value: 'cats' } });
    fireEvent.change(screen.getByLabelText(/Documents/), { target: { value: 'a\nb' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('documents exceed the runtime batch of 64');
    expect(alert).toHaveTextContent('invalid_request');
  });

  it('orders rerank results by the backend scores with their documents', async () => {
    getCapabilities.mockResolvedValue(capabilities(descriptor('rerank', { input_formats: ['rerank'], output_formats: ['relevance_scores'] })));
    runOperation.mockResolvedValue({ result: { kind: 'relevance_scores', results: [{ index: 1, relevance_score: 9.5 }, { index: 0, relevance_score: -2 }] } });
    render(<TryPanel model="served" profile="p" />);
    fireEvent.change(await screen.findByLabelText('Query'), { target: { value: 'dogs' } });
    fireEvent.change(screen.getByLabelText(/Documents/), { target: { value: 'a cat\na dog' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    const result = await screen.findByRole('status', { name: 'Result' });
    expect(within(result).getAllByRole('listitem').map((item) => item.textContent)).toEqual(['a dog9.5000', 'a cat-2.0000']);
  });

  it('lists unavailable capabilities with their reasons and needs an input before running', async () => {
    getCapabilities.mockResolvedValue(capabilities(
      descriptor('mesh_generation', { input_formats: ['png_base64'], output_formats: ['mesh_artifact'], input_modalities: ['image'],
        option_choices: [{ option: 'background_removal', values: ['auto', 'matting', 'threshold'], default: 'auto' }] }),
      descriptor('video_generation', { availability: { state: 'unavailable', reason: 'unsupported_adapter' } }),
      descriptor('rerank', { availability: { state: 'unavailable', reason: 'model_task_mismatch',
        detail: "the model's recorded task does not support this capability" } }),
    ));
    render(<TryPanel model="served" profile="p" />);
    const removal = await screen.findByLabelText(/Background removal/);
    expect(within(removal).getAllByRole('option').map((option) => option.textContent)).toEqual(['Default', 'auto', 'matting', 'threshold']);
    expect(screen.getByText('Not available for this model')).toBeInTheDocument();
    // Without the backend's words, the code is shown; with them, the words lead.
    expect(screen.getByText('unsupported_adapter')).toBeInTheDocument();
    expect(screen.getByText("The model's recorded task does not support this capability.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Image is needed.');
    expect(runOperation).not.toHaveBeenCalled();
  });

  it('saves a generated mesh through the native dialog and reports where', async () => {
    getCapabilities.mockResolvedValue(capabilities(descriptor('mesh_generation', { input_formats: ['png_base64'], output_formats: ['mesh_artifact'], input_modalities: ['image'] })));
    runOperation.mockResolvedValue({ result: { kind: 'mesh', artifact: { id: 'c'.repeat(32), media_type: 'model/gltf-binary', bytes: 2048, sha256: 'd'.repeat(64) }, vertices: 1200, faces: 2400, seed: 42 } });
    saveArtifact.mockResolvedValue({ status: 'saved', path: '/home/me/mesh.glb' });
    render(<TryPanel model="served" profile="p" />);
    const file = new File([new Uint8Array([137, 80, 78, 71])], 'cat.png', { type: 'image/png' });
    fireEvent.change(await screen.findByLabelText(/^Image/), { target: { files: [file] } });
    await waitFor(() => expect(screen.getByText(/cat\.png/)).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    expect(await screen.findByText(/1,200 vertices, 2,400 faces, seed 42/)).toBeInTheDocument();
    expect(runOperation.mock.calls[0]?.[0]).toMatchObject({ input: { kind: 'image', encoding: 'png', data_base64: 'iVBORw==' }, output: 'mesh_artifact' });
    fireEvent.click(screen.getByRole('button', { name: 'Save GLB' }));
    expect(await screen.findByText('Saved to /home/me/mesh.glb')).toBeInTheDocument();
    expect(saveArtifact).toHaveBeenCalledWith('c'.repeat(32), null);
  });

  it('offers a mask only where the model declares one, for the chosen image', async () => {
    const edit = { input_formats: ['text', 'prompt'], output_formats: ['png_base64'], input_modalities: ['text', 'image'] };
    const choose = async () => {
      const file = new File([new Uint8Array([137, 80, 78, 71])], 'cat.png', { type: 'image/png' });
      fireEvent.change(await screen.findByLabelText(/^Image to edit/), { target: { files: [file] } });
      await waitFor(() => expect(screen.getByText(/cat\.png/)).toBeInTheDocument());
    };
    getCapabilities.mockResolvedValue(capabilities(descriptor('image_generation', edit)));
    const { unmount } = render(<TryPanel model="served" profile="p" />);
    await choose();
    expect(screen.queryByRole('group', { name: 'Mask' })).not.toBeInTheDocument();
    unmount();

    const option_bounds = ['width', 'height'].map((option) => ({ option, minimum: 64, maximum: 4096, default: 64 }));
    getCapabilities.mockResolvedValue(capabilities(descriptor('image_generation', { ...edit, option_bounds, image_roles: ['mask'] })));
    render(<TryPanel model="served" profile="p" />);
    expect(await screen.findByLabelText(/^Image to edit/)).toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'Mask' })).not.toBeInTheDocument();
    await choose();
    expect(screen.getByRole('group', { name: 'Mask' })).toBeInTheDocument();

    // A mask belongs to its image: another image starts without one.
    const mask = new File([new Uint8Array([1])], 'door.png', { type: 'image/png' });
    fireEvent.change(screen.getByLabelText(/^Mask file/), { target: { files: [mask] } });
    expect(await screen.findByText(/door\.png is the mask/)).toBeInTheDocument();
    const next = new File([new Uint8Array([137, 80])], 'dog.png', { type: 'image/png' });
    fireEvent.change(screen.getByLabelText(/^Image to edit/), { target: { files: [next] } });
    expect(await screen.findByText(/No mask yet/)).toBeInTheDocument();
    const kept_area = { state: 'scaled', reason: 'the output has another size' };
    runOperation.mockResolvedValue({ result: { kind: 'image', png_base64: 'iVBORw0KGgoA', seed: 1, kept_area } });
    fireEvent.change(screen.getByLabelText('Prompt'), { target: { value: 'a red door' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    await waitFor(() => expect(runOperation).toHaveBeenCalled());
    const sent = JSON.stringify(runOperation.mock.calls.at(-1));
    expect(sent).toContain(btoa('\u0089P'));
    expect(sent).not.toContain('"role":"mask"');
    expect(await screen.findByText(/^Outside the mask: the output has another size$/)).toBeInTheDocument();
  });

  it('does not show a result under a form chosen after the run started', async () => {
    getCapabilities.mockResolvedValue(capabilities(
      descriptor('rerank', { input_formats: ['rerank'], output_formats: ['relevance_scores'] }),
      descriptor('text_embedding', { input_formats: ['text'], output_formats: ['embeddings_float32'] }),
    ));
    let answer: (value: unknown) => void = () => {};
    runOperation.mockReturnValue(new Promise((resolve) => { answer = resolve; }));
    render(<TryPanel model="served" profile="p" />);
    fireEvent.change(await screen.findByLabelText('Query'), { target: { value: 'cats' } });
    fireEvent.change(screen.getByLabelText(/Documents/), { target: { value: 'a cat' } });
    fireEvent.click(screen.getByRole('button', { name: 'Run' }));
    fireEvent.click(screen.getByRole('radio', { name: 'Embed' }));
    answer({ result: { kind: 'relevance_scores', results: [{ index: 0, relevance_score: 1 }] } });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Run' })).toBeEnabled());
    expect(screen.queryByRole('status', { name: 'Result' })).not.toBeInTheDocument();
  });

  it('shows a capability refusal from the backend', async () => {
    getCapabilities.mockResolvedValue({ contract_version: 1, request_id: null, error: { code: 'model_not_found', outcome: 'not_admitted', message: 'no served model matches' } });
    render(<TryPanel model="gone" profile="p" />);
    expect(await screen.findByRole('alert')).toHaveTextContent('no served model matches');
  });
});
