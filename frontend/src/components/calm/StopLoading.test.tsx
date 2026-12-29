import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, expect, it, vi } from 'vitest';
import { StopLoading } from './StopLoading';

const load = {
  model_id: 'llm/a', profile_id: 'router', can_be_stopped: true,
  started_at: new Date(Date.now() - 400_000).toISOString(),
};

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

it('shows how long the model has been loading, and stops it', async () => {
  const unserve_model = vi.fn()
    .mockResolvedValueOnce({ unloaded: false, error: 'the router does not answer' })
    .mockResolvedValue({ unloaded: true });
  (window as unknown as { electronAPI: unknown }).electronAPI = { unserve_model };
  const { rerender } = render(<StopLoading load={load} modelName="Model A" />);
  expect(screen.getByText(/^6 min \d+ s$/)).toBeInTheDocument();
  const stop = screen.getByRole('button', { name: 'Stop loading Model A' });
  await userEvent.click(stop);
  expect(unserve_model).toHaveBeenCalledWith({ model_id: 'llm/a', profile_id: 'router' });
  expect(await screen.findByText('the router does not answer')).toBeInTheDocument();
  await userEvent.click(stop);
  expect(screen.queryByText('the router does not answer')).not.toBeInTheDocument();

  rerender(<StopLoading load={{ ...load, can_be_stopped: false }} modelName="Model A" />);
  expect(screen.queryByRole('button')).not.toBeInTheDocument();
});
