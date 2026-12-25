import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ModelPart, ModelParts, RuntimeParts } from '../types/api-runtime-profiles';

const { getParts, setComponents, clearComponents } = vi.hoisted(() => ({
  getParts: vi.fn(),
  setComponents: vi.fn(),
  clearComponents: vi.fn(),
}));

vi.mock('../api/adapter', () => ({ getElectronAPI: () => ({ get_model_parts: getParts }) }));
vi.mock('../api/models', () => ({
  modelsAPI: { setModelComponents: setComponents, clearModelComponents: clearComponents },
}));

import { ModelPartsPanel } from './ModelPartsPanel';

const MODEL = 'diffusion/flux/klein';
const ENCODER = 'vlm/qwen/encoder';
const VAE = 'diffusion/flux2/vae';

function part(slot: string, label: string, patch: Partial<ModelPart>): ModelPart {
  return {
    slot,
    label,
    need: 'required',
    alternatives: [],
    note: null,
    connected: null,
    candidates: [],
    proposed: null,
    missing: null,
    ...patch,
  };
}

function runtime(patch: Partial<RuntimeParts> = {}): RuntimeParts {
  return {
    runtime: 'sd-cpp',
    provider: 'sd_cpp',
    label: 'stable-diffusion.cpp',
    state: 'incomplete',
    reason: 'stable-diffusion.cpp loads this model from several files. To connect: VAE.',
    has_recipes: true,
    recipes: [
      { id: 'klein', name: 'Klein', description: 'Edits images.', confirmed: true, reason: 'This model names it.' },
      { id: 'other', name: 'Other', description: null, confirmed: false, reason: 'Nothing names it.' },
    ],
    recipe: 'klein',
    parts: [
      part('diffusion_model', 'Diffusion model', {
        proposed: 0,
        candidates: [{ file: 0, fit: 'confirmed', reason: 'This model’s own weights.' }],
      }),
      part('llm', 'Text encoder', {
        proposed: 1,
        candidates: [
          { file: 1, fit: 'confirmed', reason: 'It says it is the encoder.' },
          { file: 2, fit: 'mismatch', reason: 'This is a VAE.' },
        ],
      }),
      part('vae', 'VAE', {
        need: 'one_of',
        alternatives: ['tae'],
        candidates: [{ file: 2, fit: 'likely', reason: 'Its channels match.' }],
      }),
      part('tae', 'TAE', { need: 'one_of', alternatives: ['vae'], missing: 'No file in the library is a preview VAE.' }),
    ],
    connected: null,
    replaces: null,
    ...patch,
  };
}

function answer(runtimes: RuntimeParts[], reason: string | null = null): { success: true; parts: ModelParts } {
  return {
    success: true,
    parts: {
      model_id: MODEL,
      runtimes,
      reason,
      files: [
        { model_id: null, model_name: 'Klein', file: 'klein.gguf', bytes: 6e9 },
        { model_id: ENCODER, model_name: 'Encoder', file: 'encoder.gguf', bytes: 4e9 },
        { model_id: VAE, model_name: 'Decoder', file: 'split/vae.safetensors', bytes: 3e8 },
      ],
    },
  };
}

describe('ModelPartsPanel', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    setComponents.mockResolvedValue({ success: true, components: null });
    clearComponents.mockResolvedValue({ success: true, cleared: true });
  });

  it('starts from the suggestions and saves what the person confirmed', async () => {
    getParts.mockResolvedValue(answer([runtime()]));
    const onChanged = vi.fn();
    render(<ModelPartsPanel modelId={MODEL} onChanged={onChanged} />);
    const encoder = await screen.findByLabelText(/Text encoder/);
    expect(encoder).toHaveValue(`${ENCODER}\nencoder.gguf`);
    expect(encoder).toHaveAccessibleDescription('Suggested. It says it is the encoder.');
    // Only a likely file: it is offered with its reason, not chosen.
    const vae = screen.getByLabelText(/^VAE/);
    expect(vae).toHaveValue('');
    expect(vae).toHaveAccessibleDescription('1 file in the library fits or likely fits. Choose one.');
    expect(within(vae).getByRole('group', { name: 'Likely fits' })).toBeInTheDocument();
    expect(screen.getByLabelText(/^TAE/)).toHaveAccessibleDescription('No file in the library is a preview VAE.');

    fireEvent.change(vae, { target: { value: `${VAE}\nsplit/vae.safetensors` } });
    expect(vae).toHaveAccessibleDescription('Its channels match.');
    // The other of the two is no longer asked for.
    expect(screen.getByLabelText(/^TAE/)).not.toHaveAccessibleDescription();
    fireEvent.click(screen.getByRole('button', { name: 'Connect parts' }));
    await waitFor(() => expect(onChanged).toHaveBeenCalledOnce());
    expect(setComponents).toHaveBeenCalledWith(MODEL, {
      runtime: 'sd-cpp',
      recipe: 'klein',
      slots: [
        { slot: 'diffusion_model', file: 'klein.gguf' },
        { slot: 'llm', file: 'encoder.gguf', model_id: ENCODER },
        { slot: 'vae', file: 'split/vae.safetensors', model_id: VAE },
      ],
    });
    expect(await screen.findByText('Parts connected.')).toBeInTheDocument();
    expect(getParts).toHaveBeenCalledTimes(2);
  });

  it('keeps the picks when the answer after saving cannot be read', async () => {
    getParts.mockResolvedValueOnce(answer([runtime()])).mockRejectedValueOnce(new Error('the library is busy'));
    render(<ModelPartsPanel modelId={MODEL} />);
    const vae = await screen.findByLabelText(/^VAE/);
    fireEvent.change(vae, { target: { value: `${VAE}\nsplit/vae.safetensors` } });
    fireEvent.click(screen.getByRole('button', { name: 'Connect parts' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('the library is busy');
    expect(screen.getByLabelText(/^VAE/)).toHaveValue(`${VAE}\nsplit/vae.safetensors`);
  });

  it('says which connected file is gone and keeps a refused choice', async () => {
    getParts.mockResolvedValue(
      answer([
        runtime({
          state: 'invalid',
          parts: [
            part('llm', 'Text encoder', {
              connected: { model_id: ENCODER, file: 'old.gguf', valid: false, fit: null, reason: 'old.gguf is missing.' },
              candidates: [{ file: 1, fit: 'unconfirmed', reason: 'Nothing says it is the one.' }],
              missing: 'No file is known to be the encoder.',
            }),
          ],
          connected: { runtime: 'sd-cpp', recipe: 'klein', slots: [{ slot: 'llm', model_id: ENCODER, file: 'old.gguf' }] },
        }),
      ])
    );
    setComponents.mockRejectedValue(new Error('slot llm: encoder.gguf is not a file'));
    render(<ModelPartsPanel modelId={MODEL} />);
    expect(await screen.findByText(/The connected file no longer works: old.gguf is missing./)).toBeInTheDocument();
    const encoder = screen.getByLabelText(/Text encoder/);
    // The connection that no longer works is kept until the person changes it.
    expect(encoder).toHaveValue(`${ENCODER}\nold.gguf`);
    expect(screen.getByText('No file is known to be the encoder.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Connect parts' })).toBeDisabled();
    fireEvent.change(encoder, { target: { value: `${ENCODER}\nencoder.gguf` } });
    fireEvent.click(screen.getByRole('button', { name: 'Connect parts' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('slot llm: encoder.gguf is not a file');
    expect(encoder).toHaveValue(`${ENCODER}\nencoder.gguf`);

    fireEvent.click(screen.getByRole('button', { name: 'Disconnect all' }));
    await waitFor(() => expect(clearComponents).toHaveBeenCalledWith(MODEL));
  });

  it('asks again for another recipe', async () => {
    getParts.mockResolvedValue(answer([runtime()]));
    render(<ModelPartsPanel modelId={MODEL} />);
    fireEvent.change(await screen.findByLabelText(/Recipe/), { target: { value: 'other' } });
    expect(getParts).toHaveBeenLastCalledWith(MODEL, { candidates: true, recipe: 'other' });
    await waitFor(() => expect(screen.getByLabelText(/Recipe/)).toBeEnabled());
  });

  it('passes on why a model has no parts, and why they could not be read', async () => {
    getParts.mockResolvedValueOnce(answer([], 'This is a VAE. Other models use it as a part.'));
    const { unmount } = render(<ModelPartsPanel modelId={VAE} />);
    expect(await screen.findByText('This is a VAE. Other models use it as a part.')).toBeInTheDocument();
    unmount();
    getParts.mockRejectedValueOnce(new Error('the library is busy'));
    render(<ModelPartsPanel modelId={MODEL} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('the library is busy');
  });
});
