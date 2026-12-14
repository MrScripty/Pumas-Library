import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { InferenceParamSchema } from '../types/api';
import { ModelInferenceSettingsEditor } from './ModelInferenceSettingsEditor';

function renderEditor(settings: InferenceParamSchema[], appliedByPumas = true) {
  render(
    <ModelInferenceSettingsEditor
      addingParam={false}
      appliedByPumas={appliedByPumas}
      inferenceSettings={settings}
      newParam={{ key: '', label: '', param_type: 'Integer' }}
      saveError={null}
      saveSuccess={false}
      saving={false}
      onAddParam={vi.fn()}
      onNewParamChange={vi.fn()}
      onParamDefaultChange={vi.fn()}
      onRemoveParam={vi.fn()}
      onSave={vi.fn()}
      onSetAddingParam={vi.fn()}
    />,
  );
}

describe('ModelInferenceSettingsEditor', () => {
  it('shows each runtime the backend declares, with its reason when a setting is not sent', () => {
    renderEditor([
      {
        key: 'top_k',
        label: 'Top K',
        param_type: 'Integer',
        default: null,
        blank_means: 'Model default',
        runtimes: [
          { provider: 'llama_cpp', applied: true },
          {
            provider: 'ollama',
            applied: false,
            refusal: 'not_accepted_by_runtime',
            note: 'Ollama has no field for this setting',
          },
        ],
      },
      {
        key: 'reasoning_effort',
        label: 'Thinking Level',
        param_type: 'String',
        default: 'none',
        constraints: {
          allowed_values: [
            { value: 'none', label: 'Off' },
            { value: 'on', label: 'On' },
          ],
        },
        blank_means: 'Model default',
        runtimes: [
          { provider: 'llama_cpp', applied: true, note: 'Chat requests only' },
          { provider: 'ollama', applied: true, note: 'Chat requests only' },
        ],
      },
    ]);

    const topK = screen.getByRole('spinbutton', { name: /Top K/ });
    expect(topK).toHaveAttribute('placeholder', 'Model default');
    expect(screen.getByText('Sent to llama.cpp')).toBeInTheDocument();
    expect(screen.getByText('Not sent to Ollama: Ollama has no field for this setting')).toBeInTheDocument();
    // Runtimes sharing a note share one line.
    expect(screen.getByText('llama.cpp and Ollama: Chat requests only')).toBeInTheDocument();

    const thinking = screen.getByRole('combobox', { name: /Thinking Level/ });
    expect(thinking).toHaveDisplayValue('Off');
    // Exactly the backend's levels plus its blank meaning.
    expect([...thinking.querySelectorAll('option')].map((option) => option.textContent)).toEqual([
      'Model default',
      'Off',
      'On',
    ]);
    // Settings Pumas applies cannot be removed; others may be added.
    expect(screen.queryByTitle('Remove parameter')).toBeNull();
    expect(screen.getByRole('button', { name: /Add Parameter/ })).toBeInTheDocument();
  });

  it('lets a setting stored for other apps be removed beside applied ones', () => {
    renderEditor([
      {
        key: 'temperature',
        label: 'Temperature',
        param_type: 'Number',
        default: null,
        blank_means: 'Model default',
        runtimes: [{ provider: 'llama_cpp', applied: true }],
      },
      {
        key: 'gpu_layers',
        label: 'GPU Layers',
        param_type: 'Integer',
        default: -1,
        runtimes: [
          {
            provider: 'llama_cpp',
            applied: false,
            refusal: 'not_accepted_by_runtime',
            note: 'Stored for other apps; Pumas does not send it',
          },
        ],
      },
    ]);

    expect(screen.getByText('Not sent to llama.cpp: Stored for other apps; Pumas does not send it'))
      .toBeInTheDocument();
    expect(screen.getAllByTitle('Remove parameter')).toHaveLength(1);
  });

  it('offers no blank choice the backend does not declare', () => {
    renderEditor(
      [
        {
          key: 'voice',
          label: 'Voice',
          param_type: 'String',
          default: 'a',
          constraints: { allowed_values: ['a', 'b'] },
        },
      ],
      false,
    );
    const voice = screen.getByRole('combobox', { name: /Voice/ });
    expect([...voice.querySelectorAll('option')].map((option) => option.textContent)).toEqual(['a', 'b']);
    expect(screen.getByRole('button', { name: /Add Parameter/ })).toBeInTheDocument();
  });
});
