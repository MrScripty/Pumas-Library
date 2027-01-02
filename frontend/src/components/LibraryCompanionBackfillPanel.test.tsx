import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { LibraryCompanionBackfillPanel } from './LibraryCompanionBackfillPanel';

const backfill = vi.fn<(dryRun: boolean) => Promise<unknown>>();

vi.mock('../api/adapter', () => ({ isAPIAvailable: () => true }));
vi.mock('../api/models', () => ({
  modelsAPI: { backfillLibraryCompanionFiles: (dryRun: boolean) => backfill(dryRun) },
}));
vi.mock('./CardMediaSettings', () => ({ CardMediaSettings: () => null }));

const report = {
  dry_run: true,
  file_count: 0,
  total_bytes: 0,
  card_media_files: 0,
  card_media_bytes: 0,
  card_media_skipped: 0,
  card_media_unknown_size_files: 0,
  models: [],
};

async function check() {
  render(<LibraryCompanionBackfillPanel />);
  fireEvent.click(screen.getByRole('button', { name: /Model Cards/ }));
  fireEvent.click(screen.getByRole('button', { name: 'Check library' }));
  return screen.findByRole('status');
}

describe('LibraryCompanionBackfillPanel', () => {
  it('fetches only after a check that found something', async () => {
    backfill.mockResolvedValue({ ...report, card_media_files: 2, card_media_bytes: 10, card_media_skipped: 1 });
    const status = await check();
    expect(status).toHaveTextContent('Would save 2 image or media file(s)');
    expect(status).toHaveTextContent('1 cannot be saved');
    expect(backfill.mock.calls).toEqual([[true]]);
    fireEvent.click(screen.getByRole('button', { name: 'Fetch 2 file(s)' }));
    expect(backfill).toHaveBeenLastCalledWith(false);
  });

  it('says why the media of a card is not saved', async () => {
    const model = { outcome: 'complete', card_media: { message: 'Saving card media is turned off' } };
    backfill.mockResolvedValue({ ...report, models: [model, model] });
    const status = await check();
    expect(status).toHaveTextContent(
      'Media of 2 model card(s) would not be saved: Saving card media is turned off',
    );
    expect(screen.queryByRole('button', { name: /^Fetch/ })).not.toBeInTheDocument();
  });
});
