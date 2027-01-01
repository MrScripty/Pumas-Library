import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';
import { UnloadProgress } from './ForceStop';

const unload = {
  model_id: 'llm/a', profile_id: 'router', started_at: new Date().toISOString(), waits_for: 1, forced: false,
};

function api(unserve_model: ReturnType<typeof vi.fn>) {
  (window as unknown as { electronAPI: unknown }).electronAPI = { unserve_model };
  return unserve_model;
}

const show = (change: object = {}) => (
  <UnloadProgress unload={{ ...unload, ...change }} modelName="Model A" nameOf={(id) => `Model ${id}`} />
);

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

it('says what an unload waits for, and stops waiting when asked to', async () => {
  const unserve = api(vi.fn()
    .mockResolvedValueOnce({ unloaded: false, error: 'the engine does not react' })
    .mockResolvedValue({ unloaded: true }));
  const { rerender } = render(show());
  expect(screen.getByRole('status')).toHaveTextContent('Unloading, waiting for 1 response');
  const force = screen.getByRole('button', { name: 'Force stop Model A' });
  await userEvent.click(force);
  expect(unserve).toHaveBeenCalledWith({ model_id: 'llm/a', profile_id: 'router', force: true });
  expect(await screen.findByText('the engine does not react')).toBeInTheDocument();

  rerender(show({ waits_for: 3 }));
  expect(screen.getByText('Unloading, waiting for 3 responses')).toBeInTheDocument();
  rerender(show({ waits_for: 0 }));
  expect(screen.getByText('Unloading')).toBeInTheDocument();
  rerender(show({ forced: true }));
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
});

it('names the models that can stop too before it stops them', async () => {
  const unserve = api(vi.fn().mockResolvedValue({ unloaded: true }));
  render(show({ also_stops: ['b', 'c'] }));
  await userEvent.click(screen.getByRole('button', { name: 'Force stop Model A' }));
  expect(screen.getByText('Model b, Model c run in the same engine and can stop too.')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Keep waiting' })).toHaveFocus();
  await userEvent.click(screen.getByRole('button', { name: 'Keep waiting' }));
  expect(unserve).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole('button', { name: 'Force stop Model A' }));
  await userEvent.click(screen.getByRole('button', { name: 'Force stop anyway' }));
  expect(unserve).toHaveBeenCalledTimes(1);
});
