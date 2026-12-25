import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { CardMediaSettings } from './CardMediaSettings';

const read = vi.fn<() => Promise<unknown>>();
const write = vi.fn<(maxBytes: number, maxFiles: number) => Promise<unknown>>();

vi.mock('../api/adapter', () => ({
  api: {
    get_card_media_settings: () => read(),
    set_card_media_settings: (maxBytes: number, maxFiles: number) => write(maxBytes, maxFiles),
  },
}));

const settings = {
  max_bytes: 50_000_000,
  max_files: 20,
  default_max_bytes: 200_000_000,
  default_max_files: 200,
};

beforeEach(() => {
  vi.resetAllMocks();
  read.mockResolvedValue({ success: true, settings });
});

describe('CardMediaSettings', () => {
  it('shows the limits and sends new ones in bytes', async () => {
    write.mockResolvedValue({ success: true, settings: { ...settings, max_bytes: 0 } });
    render(<CardMediaSettings />);
    const size = await screen.findByLabelText('Size per model (MB)');
    expect(size).toHaveValue(50);
    expect(screen.getByLabelText('Files per model')).toHaveValue(20);
    fireEvent.change(size, { target: { value: '0' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('status')).toHaveTextContent('Saved.');
    expect(write).toHaveBeenCalledWith(0, 20);
  });

  it('restores the default and refuses an empty or negative limit', async () => {
    write.mockResolvedValue({ success: true, settings });
    render(<CardMediaSettings />);
    const files = await screen.findByLabelText('Files per model');
    for (const value of ['', '-1', '1.5']) {
      fireEvent.change(files, { target: { value } });
      expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    }
    fireEvent.click(screen.getByRole('button', { name: /Use default/ }));
    expect(await screen.findByRole('status')).toBeInTheDocument();
    expect(write).toHaveBeenCalledWith(200_000_000, 200);
  });

  it('shows the reason the backend gives', async () => {
    read.mockResolvedValue({ success: false, error: 'The setting file is damaged' });
    render(<CardMediaSettings />);
    expect(await screen.findByRole('alert')).toHaveTextContent('The setting file is damaged');

    // New limits replace the damaged ones.
    write.mockResolvedValue({ success: true, settings });
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Size per model (MB)'), { target: { value: '5' } });
    fireEvent.change(screen.getByLabelText('Files per model'), { target: { value: '3' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('status')).toHaveTextContent('Saved.');
    expect(write).toHaveBeenCalledWith(5_000_000, 3);
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });
});
