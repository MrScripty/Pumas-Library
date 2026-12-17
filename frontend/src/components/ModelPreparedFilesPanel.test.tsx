import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ModelPreparedFilesPanel } from './ModelPreparedFilesPanel';

const { getPreparedMock, removeMock } = vi.hoisted(() => ({
  getPreparedMock: vi.fn(),
  removeMock: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: {
    getModelPreparedFiles: getPreparedMock,
    removeModelPreparedFiles: removeMock,
  },
}));

const MODEL = 'llm/acme/qwen';
const GB = 1024 ** 3;

const SET = {
  set_id: '0123456789abcdef0123456789abcdef',
  provider: 'strata',
  runtime_name: 'Strata',
  device: '1',
  size_bytes: 23 * GB,
  finished: true,
  plan: { build: 'qwen4-q4', context_size: 16384 },
};

const listing = { model_id: MODEL, total_bytes: 23 * GB, sets: [SET] };

describe('ModelPreparedFilesPanel', () => {
  beforeEach(() => vi.resetAllMocks());

  it('renders nothing for a model without prepared files', async () => {
    getPreparedMock.mockResolvedValue({ model_id: MODEL, sets: [], total_bytes: 0 });
    const { container } = render(<ModelPreparedFilesPanel modelId={MODEL} />);
    await waitFor(() => expect(getPreparedMock).toHaveBeenCalledWith(MODEL));
    expect(container.textContent).toBe('');
  });

  it('shows each set from the backend and removes one after confirming', async () => {
    getPreparedMock.mockResolvedValueOnce(listing);
    getPreparedMock.mockResolvedValueOnce({ model_id: MODEL, sets: [], total_bytes: 0 });
    removeMock.mockResolvedValue({
      model_id: MODEL,
      set_id: SET.set_id,
      removed: true,
      freed_bytes: 23 * GB,
    });
    render(<ModelPreparedFilesPanel modelId={MODEL} />);
    expect(await screen.findByText('Prepared for Strata (GPU 1): 23.00 GB')).toBeTruthy();
    expect(screen.getByText(/qwen4-q4, 16,384 token context/)).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Remove prepared files' }));
    const dialog = await screen.findByRole('alertdialog');
    expect(dialog.textContent).toMatch(/next time it loads with Strata, Strata prepares these files again/);
    expect(removeMock).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Remove' }));

    expect(await screen.findByText(/Removed 23.00 GB of Strata prepared files/)).toBeTruthy();
    expect(removeMock).toHaveBeenCalledWith(MODEL, 'strata', SET.set_id);
    expect(getPreparedMock).toHaveBeenCalledTimes(2);
  });

  it('disables removal with the backend reason while the set is in use', async () => {
    const reason = 'the model is running from these files (profile strata-gpu); stop it first';
    getPreparedMock.mockResolvedValue({
      ...listing,
      sets: [{ ...SET, in_use_reason: reason }],
    });
    render(<ModelPreparedFilesPanel modelId={MODEL} />);
    const button = await screen.findByRole('button', { name: 'Remove prepared files' });
    expect((button as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByText(new RegExp(`Can’t remove now: ${reason.replace(/[()]/g, '\\$&')}`))).toBeTruthy();
  });

  it('shows the backend refusal when a removal is refused', async () => {
    getPreparedMock.mockResolvedValue(listing);
    removeMock.mockResolvedValue({
      model_id: MODEL,
      set_id: SET.set_id,
      removed: false,
      freed_bytes: 0,
      refusal: { code: 'preparing', message: 'Strata is preparing or loading these files now' },
    });
    render(<ModelPreparedFilesPanel modelId={MODEL} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Remove prepared files' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Remove' }));
    expect(
      await screen.findByText('Not removed: Strata is preparing or loading these files now')
    ).toBeTruthy();
  });
});
