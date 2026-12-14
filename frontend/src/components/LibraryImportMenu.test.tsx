import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { LibraryImportMenu } from './LibraryImportMenu';

describe('LibraryImportMenu', () => {
  it('offers files and S3 from one Import control and runs the chosen one once', async () => {
    const onImportFiles = vi.fn();
    const onImportFromS3 = vi.fn();
    render(<LibraryImportMenu onImportFiles={onImportFiles} onImportFromS3={onImportFromS3} isChoosingFiles={false} />);
    const trigger = screen.getByRole('button', { name: 'Import models' });
    expect(trigger).toHaveAttribute('aria-haspopup', 'dialog');

    await userEvent.click(trigger);
    const menu = await screen.findByRole('dialog', { name: 'Import models' });
    expect(within(menu).getAllByRole('button').map((button) => button.textContent)).toEqual(['From files…', 'From S3…']);
    await waitFor(() => expect(within(menu).getByRole('button', { name: 'From files…' })).toHaveFocus());
    await userEvent.keyboard('{Enter}');
    expect(onImportFiles).toHaveBeenCalledTimes(1);
    expect(onImportFromS3).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Import models' })).not.toBeInTheDocument());

    await userEvent.click(trigger);
    await userEvent.click(await screen.findByRole('button', { name: 'From S3…' }));
    expect(onImportFromS3).toHaveBeenCalledTimes(1);
    expect(onImportFiles).toHaveBeenCalledTimes(1);
  });

  it('disables only the file choice while the file chooser is open', async () => {
    render(<LibraryImportMenu onImportFiles={vi.fn()} onImportFromS3={vi.fn()} isChoosingFiles={true} />);
    await userEvent.click(screen.getByRole('button', { name: 'Import models' }));
    const menu = await screen.findByRole('dialog', { name: 'Import models' });
    expect(within(menu).getByRole('button', { name: 'From files…' })).toBeDisabled();
    expect(within(menu).getByRole('button', { name: 'From S3…' })).toBeEnabled();
  });
});
