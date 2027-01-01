import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

const { unloadModel, actionState } = vi.hoisted(() => ({
  unloadModel: vi.fn(),
  actionState: {
    phase: 'idle', message: null as string | null,
    stopFailure: null as string | null,
  },
}));

vi.mock('../model-serve/useModelServingActions', () => ({
  useModelServingActions: () => ({
    actionPhase: actionState.phase,
    message: actionState.message,
    serveError: null,
    stopFailure: actionState.stopFailure,
    unloadModel,
  }),
}));

import type { FailedUnload } from '../../types/api-serving';
import { StopServedButton } from './StopServedButton';

const row = {
  model_id: 'llm/a',
  provider: 'llama_cpp' as const,
  profile_id: 'gpu',
  load_state: 'loaded' as const,
  device_mode: 'gpu' as const,
  keep_loaded: true,
};

function mount(onSettled = vi.fn(), failed?: FailedUnload) {
  render(
    <StopServedButton
      modelName="Model A"
      served={row}
      failed={failed}
      profiles={[]}
      servedModels={[row]}
      observation={{ kind: 'known', rows: [] }}
      onSettled={onSettled}
    />
  );
  return onSettled;
}

describe('StopServedButton', () => {
  it('stops through the serving hook and lets the feed report the outcome', async () => {
    unloadModel.mockResolvedValue(undefined);
    const onSettled = mount();
    fireEvent.click(screen.getByRole('button', { name: 'Stop Model A and free its memory' }));
    await waitFor(() => expect(onSettled).toHaveBeenCalledTimes(1));
    expect(unloadModel).toHaveBeenCalledTimes(1);
  });

  it('says why a stop was not confirmed', () => {
    actionState.phase = 'uncertain';
    actionState.message = 'The runtime did not answer';
    mount();
    expect(screen.getByRole('status')).toHaveTextContent('Could not stop Model A: The runtime did not answer');
  });

  it('offers to force a stop that the engine did not carry out', () => {
    // Another window, or this one before it was closed, asked for it.
    actionState.phase = 'idle';
    actionState.message = null;
    mount(undefined, {
      model_id: 'llm/a', profile_id: 'gpu', failed_at: '', reason: 'The engine kept it', force_also_stops: ['llm/b'],
    });
    expect(screen.getByText('Could not stop Model A: The engine kept it')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Force stop Model A' }));
    expect(screen.getByText('llm/b runs in the same engine and can stop too.')).toBeInTheDocument();
  });

  it('shows what an unload waits for', () => {
    render(
      <StopServedButton
        modelName="Model A"
        served={{ ...row, load_state: 'unloading' }}
        unload={{ model_id: 'llm/a', profile_id: 'gpu', started_at: '', waits_for: 2, forced: false }}
        profiles={[]}
        servedModels={[]}
        observation={{ kind: 'known', rows: [] }}
        onSettled={vi.fn()}
      />
    );
    expect(screen.getByRole('status')).toHaveTextContent('Unloading, waiting for 2 responses');
    expect(screen.getByRole('button', { name: 'Force stop Model A' })).toBeEnabled();
  });
});
