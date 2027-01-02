import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { S3LeftoversOutcome } from '@pumas/desktop-contract';
import type { S3Leftover } from '../hooks/useS3Leftovers';
import { S3LeftoverFilesPanel } from './S3LeftoverFilesPanel';
import { S3LeftoverNotice } from './S3LeftoverNotice';

const { list, discard, status } = vi.hoisted(() => ({ list: vi.fn(), discard: vi.fn(), status: vi.fn() }));
vi.mock('../api/import', () => ({
  importAPI: { listS3ImportLeftovers: list, discardS3Import: discard, getS3ModelImport: status },
}));

const ID = 'c3f7d104-1234-4321-abcd-aaaaaaaaaaaa';
const leftover = (patch: Partial<S3Leftover> = {}): S3Leftover => ({
  operation_id: ID,
  state: 'incomplete',
  path: '/data/launcher-data/.s3-import-1',
  file_count: 3,
  bytes: String(2 * 1024 * 1024),
  largest_file: 'model.safetensors',
  model_id: null,
  refusal: null,
  ...patch,
});
const listed = (...leftovers: S3Leftover[]): S3LeftoversOutcome => ({ status: 'listed', leftovers, omitted: 0 });

describe('S3 leftover files', () => {
  beforeEach(() => vi.resetAllMocks());

  it('asks once with the space it frees, and reports what was freed', async () => {
    const onDiscarded = vi.fn();
    list.mockResolvedValueOnce(listed(leftover())).mockResolvedValue(listed());
    discard.mockResolvedValue({ status: 'discarded', operation_id: ID, freed_bytes: String(2 * 1024 * 1024) });
    render(<S3LeftoverFilesPanel onDiscarded={onDiscarded} />);
    expect(await screen.findByText(/model\.safetensors and 2 more files/)).toBeInTheDocument();
    expect(screen.getByText('The transfer did not finish.')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /^Discard model/ }));
    expect(discard).not.toHaveBeenCalled();
    const dialog = screen.getByRole('alertdialog');
    expect(dialog).toHaveTextContent('This frees 2.0 MB. The files cannot be brought back.');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Keep files' }));
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    expect(discard).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: /^Discard model/ }));
    fireEvent.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Discard files' }));
    expect(await screen.findByText('Files discarded. 2.0 MB freed.')).toBeInTheDocument();
    expect(discard).toHaveBeenCalledExactlyOnceWith(ID);
    expect(onDiscarded).toHaveBeenCalledOnce();
    expect(screen.queryByText(/model\.safetensors/)).not.toBeInTheDocument();
  });

  it('does not call a model that changed since a copy of the files', async () => {
    list.mockResolvedValue(listed(leftover({ state: 'unknown', model_id: 'llm/acme/demo' })));
    render(<S3LeftoverFilesPanel />);
    expect(await screen.findByText(/added to the library as llm\/acme\/demo, but that model has changed/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: /^Discard model/ }));
    expect(screen.getByRole('alertdialog')).toHaveTextContent('If the library has no complete copy of this model');
  });

  it('does not call a folder empty that could not be read', async () => {
    list.mockResolvedValue(
      listed(
        leftover({ bytes: '0', file_count: 0, largest_file: null, refusal: { reason: 'unreadable', message: 'Permission denied.' } })
      )
    );
    render(<S3LeftoverFilesPanel />);
    expect(await screen.findByText('Files that cannot be read')).toBeInTheDocument();
    expect(screen.getByText('Permission denied.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^Discard/ })).not.toBeInTheDocument();
  });

  it('shows where files are that Pumas cannot discard, with the reason and no button', async () => {
    list.mockResolvedValue(
      listed(
        leftover({ state: 'unknown', operation_id: null, refusal: { reason: 'no_record', message: 'No record of it.' } })
      )
    );
    render(<S3LeftoverFilesPanel />);
    expect(await screen.findByText('No record of it.')).toBeInTheDocument();
    expect(screen.getByText('/data/launcher-data/.s3-import-1')).toBeInTheDocument();
    expect(screen.queryByRole('button')).not.toBeInTheDocument();
  });

  it.each([
    [{ status: 'refused', operation_id: ID, refusal: { reason: 'running', message: 'Still running.' } }, 'Still running.'],
    [
      { status: 'failed', operation_id: ID, error: { code: -32603, class: 'internal', message: 'Permission denied' } },
      'The files could not all be removed: Permission denied',
    ],
  ])('keeps the row and says why nothing was freed', async (outcome, text) => {
    const onDiscarded = vi.fn();
    list.mockResolvedValue(listed(leftover()));
    discard.mockResolvedValue(outcome);
    render(<S3LeftoverFilesPanel onDiscarded={onDiscarded} />);
    fireEvent.click(await screen.findByRole('button', { name: /^Discard model/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Discard files' }));
    expect(await screen.findByText(text)).toHaveAttribute('role', 'alert');
    expect(screen.getByRole('button', { name: /^Discard model/ })).toBeInTheDocument();
    expect(onDiscarded).not.toHaveBeenCalled();
  });

  it('shows nothing without leftovers, and an unreadable list as an error', async () => {
    list.mockResolvedValue(listed());
    const view = render(<S3LeftoverFilesPanel refreshKey={1} />);
    await waitFor(() => expect(list).toHaveBeenCalledOnce());
    expect(view.container).toBeEmptyDOMElement();
    list.mockResolvedValue({ status: 'failed', error: { code: -32603, class: 'internal', message: 'Disk error' } });
    view.rerender(<S3LeftoverFilesPanel refreshKey={2} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Disk error');
  });

  it('tells the library how much space is taken', async () => {
    const onReview = vi.fn();
    list.mockResolvedValue(listed(leftover(), leftover({ path: '/b', bytes: String(1024 * 1024) })));
    render(<S3LeftoverNotice refreshKey="a" onReview={onReview} />);
    expect(await screen.findByRole('status')).toHaveTextContent('Unfinished S3 imports left 3.0 MB on this computer.');
    fireEvent.click(screen.getByRole('button', { name: 'Review files' }));
    expect(onReview).toHaveBeenCalledOnce();
  });

  it('tells the library about an import that fails after its dialog was closed', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      list.mockResolvedValueOnce(listed()).mockResolvedValue(listed(leftover()));
      status
        .mockResolvedValueOnce({ status: 'running' })
        .mockRejectedValueOnce(new Error('The backend did not answer'))
        .mockResolvedValue({ status: 'finished' });
      render(<S3LeftoverNotice refreshKey="a" onReview={vi.fn()} />);
      await waitFor(() => expect(status).toHaveBeenCalledOnce());
      expect(screen.queryByRole('status')).not.toBeInTheDocument();
      await vi.advanceTimersByTimeAsync(10_000);
      expect(await screen.findByRole('status')).toHaveTextContent('An unfinished S3 import left 2.0 MB');
      expect(list).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });
});
