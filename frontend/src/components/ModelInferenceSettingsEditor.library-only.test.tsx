/**
 * Library-only variant (vitest.library-only.config.ts): the backend has no
 * runtime provider registry, so the editor names runtimes by their ids and
 * never asks for a registry the backend does not have.
 */
import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ModelInferenceSettingsEditor } from './ModelInferenceSettingsEditor';

const { getRuntimeProvidersMock } = vi.hoisted(() => ({ getRuntimeProvidersMock: vi.fn() }));

vi.mock('../api/adapter', () => {
  const bridge = { get_runtime_providers: getRuntimeProvidersMock };
  return { api: bridge, getElectronAPI: () => bridge, isAPIAvailable: () => true };
});

describe('ModelInferenceSettingsEditor (library-only)', () => {
  it('names runtimes by id without asking for the runtime provider registry', async () => {
    render(
      <ModelInferenceSettingsEditor
        addingParam={false}
        appliedByPumas={false}
        inferenceSettings={[
          {
            key: 'gpu_layers',
            label: 'GPU Layers',
            param_type: 'Integer',
            default: -1,
            runtimes: [
              { provider: 'llama_cpp', applied: false, refusal: 'not_accepted_by_runtime', note: 'Stored for other apps' },
            ],
          },
        ]}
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

    expect(await screen.findByText('Not sent to llama_cpp: Stored for other apps')).toBeInTheDocument();
    expect(getRuntimeProvidersMock).not.toHaveBeenCalled();
  });
});
