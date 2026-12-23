import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { HfCacheSizePanel } from './HfCacheSizePanel';

const getSettings = vi.fn<() => Promise<unknown>>();
const setSettings = vi.fn<(maxBytes: number) => Promise<unknown>>();

vi.mock('../api/adapter', () => ({
  isAPIAvailable: () => true,
  api: {
    get_hf_cache_settings: () => getSettings(),
    set_hf_cache_settings: (maxBytes: number) => setSettings(maxBytes),
  },
}));

const settings = {
  max_bytes: 2_000_000_000,
  default_max_bytes: 2_000_000_000,
  used_bytes: 1_500_000_000,
  search_cache_bytes: 900_000_000,
  repo_tree_bytes: 400_000_000,
  model_detail_bytes: 200_000_000,
  evicted_records: 0,
  max_bytes_settable: true,
};

beforeEach(() => {
  vi.resetAllMocks();
});

async function open() {
  render(<HfCacheSizePanel />);
  fireEvent.click(screen.getByRole('button', { name: /Hugging Face cache/ }));
  const use = await screen.findByRole('list', { name: 'Hugging Face cache use' });
  await waitFor(() => expect(screen.queryByLabelText('Loading')).not.toBeInTheDocument());
  return use;
}

describe('HfCacheSizePanel', () => {
  it('shows the backend bound and what each store holds', async () => {
    getSettings.mockResolvedValue({ success: true, settings });
    const use = await open();
    expect(use).toHaveTextContent('Saved searches: 900.0 MB');
    expect(use).toHaveTextContent('Repository file lists: 400.0 MB');
    expect(use).toHaveTextContent('Model details: 200.0 MB');
    expect(screen.getByText('1.50 GB of 2.00 GB')).toBeInTheDocument();
    expect(screen.getByLabelText('Cache size (GB)')).toHaveValue(2);
  });

  it('sends a new size in bytes and reports what the backend evicted', async () => {
    getSettings.mockResolvedValue({ success: true, settings });
    setSettings.mockResolvedValue({
      success: true,
      settings: { ...settings, max_bytes: 1_000_000_000, used_bytes: 990_000_000, evicted_records: 12 },
    });
    await open();
    fireEvent.change(screen.getByLabelText('Cache size (GB)'), { target: { value: '1' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('status')).toHaveTextContent('12 oldest records were removed to fit');
    expect(setSettings).toHaveBeenCalledWith(1_000_000_000);
    expect(screen.getByText('990.0 MB of 1.00 GB')).toBeInTheDocument();
  });

  it('saves a size with more than two decimals unchanged, again and again', async () => {
    const exact = { ...settings, max_bytes: 1_234_567_891 };
    getSettings.mockResolvedValue({ success: true, settings: exact });
    setSettings.mockResolvedValue({ success: true, settings: exact });
    await open();
    expect(screen.getByLabelText('Cache size (GB)')).toHaveValue(1.234567891);
    for (const _ of [1, 2]) {
      fireEvent.click(screen.getByRole('button', { name: 'Save' }));
      await waitFor(() => expect(setSettings).toHaveBeenLastCalledWith(1_234_567_891));
    }
    expect(setSettings).toHaveBeenCalledTimes(2);
  });

  it('shows the backend refusal reason unchanged', async () => {
    getSettings.mockResolvedValue({ success: true, settings });
    setSettings.mockResolvedValue({ success: false, error: 'The cache size must be at least 1 byte.' });
    await open();
    fireEvent.change(screen.getByLabelText('Cache size (GB)'), { target: { value: '0.5' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The cache size must be at least 1 byte.');
  });

  it('disables changes when the backend cannot save a size', async () => {
    getSettings.mockResolvedValue({ success: true, settings: {
      ...settings, max_bytes_settable: false, max_bytes_unsettable_reason: 'Backend reason: no settings store.',
    } });
    await open();
    expect(screen.getByLabelText('Cache size (GB)')).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    expect(screen.getByText('Backend reason: no settings store.')).toBeInTheDocument();
  });

  it('shows that a size was saved but not yet enforced, in the backend words', async () => {
    getSettings.mockResolvedValue({ success: true, settings });
    setSettings.mockResolvedValue({
      success: true,
      settings: { ...settings, max_bytes: 1_000_000_000, eviction_error: 'The new size was saved, but older records could not be removed yet: busy' },
    });
    await open();
    fireEvent.change(screen.getByLabelText('Cache size (GB)'), { target: { value: '1' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be removed yet: busy');
    expect(screen.getByRole('status')).toHaveTextContent('Saved.');
  });
});
