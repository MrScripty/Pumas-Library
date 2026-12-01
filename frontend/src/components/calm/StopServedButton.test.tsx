import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

const { unloadModel, actionState } = vi.hoisted(() => ({
  unloadModel: vi.fn(),
  actionState: { phase: 'idle', message: null as string | null },
}));

vi.mock('../model-serve/useModelServingActions', () => ({
  useModelServingActions: () => ({
    actionPhase: actionState.phase,
    message: actionState.message,
    serveError: null,
    unloadModel,
  }),
}));

import { StopServedButton } from './StopServedButton';

const row = {
  model_id: 'llm/a',
  provider: 'llama_cpp' as const,
  profile_id: 'gpu',
  load_state: 'loaded' as const,
  device_mode: 'gpu' as const,
  keep_loaded: true,
};

function mount(onSettled = vi.fn()) {
  render(
    <StopServedButton
      modelName="Model A"
      served={row}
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
});
