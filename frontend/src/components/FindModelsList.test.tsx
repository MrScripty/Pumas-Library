import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { RemoteModelInfo } from '../types/apps';
import { FindModelsList } from './FindModelsList';

function createModel(overrides: Partial<RemoteModelInfo> = {}): RemoteModelInfo {
  return {
    repoId: 'test/model',
    name: 'Test Model',
    developer: 'test',
    kind: 'text-generation',
    formats: ['gguf'],
    quants: ['Q4_K_M'],
    downloadOptions: [],
    url: 'https://huggingface.co/test/model',
    compatibleEngines: ['llama.cpp'],
    ...overrides,
  };
}

const baseProps = {
  isLoading: false,
  error: null,
  searchQuery: 'test',
  downloadStatusByRepo: {},
  downloadErrors: {},
  hydratingRepoIds: new Set<string>(),
  onHydrateModelDetails: vi.fn().mockResolvedValue(undefined),
  onStartDownload: vi.fn().mockResolvedValue(undefined),
  onCancelDownload: vi.fn().mockResolvedValue(undefined),
  onPauseDownload: vi.fn().mockResolvedValue(undefined),
  onResumeDownload: vi.fn().mockResolvedValue(undefined),
  onOpenUrl: vi.fn(),
  onSearchDeveloper: vi.fn(),
  onClearFilters: vi.fn(),
  selectedKind: 'all',
  onHfAuthClick: vi.fn(),
};

describe('FindModelsList', () => {
  it('says what it is searching', () => {
    const { rerender } = render(<FindModelsList {...baseProps} models={[]} isLoading />);
    expect(screen.getByRole('status')).toHaveTextContent('Searching Hugging Face...');
    rerender(<FindModelsList {...baseProps} models={[]} isLoading isCachedSearch />);
    expect(screen.getByRole('status')).toHaveTextContent('Searching cached details...');
  });

  it('shows a failed search with its reason', () => {
    render(<FindModelsList {...baseProps} models={[]} error="Hugging Face search failed: rate limited" />);
    expect(screen.getByRole('alert')).toHaveTextContent('Hugging Face search failed: rate limited');
  });

  it('keeps known models in view while searching, below a failure or a notice', () => {
    const { rerender } = render(<FindModelsList {...baseProps} models={[createModel()]} isLoading />);
    expect(screen.getByRole('status')).toHaveTextContent('Searching Hugging Face...');
    expect(screen.getAllByRole('listitem')).toHaveLength(1);
    rerender(<FindModelsList {...baseProps} models={[createModel()]} error="Refused" />);
    expect(screen.getByRole('alert')).toHaveTextContent('Refused');
    expect(screen.getAllByRole('listitem')).toHaveLength(1);
    rerender(<FindModelsList {...baseProps} models={[createModel()]} notice="Hugging Face could not be reached." />);
    expect(screen.getByRole('status')).toHaveTextContent('Hugging Face could not be reached.');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getAllByRole('listitem')).toHaveLength(1);
    rerender(<FindModelsList {...baseProps} models={[]} notice="Hugging Face could not be reached." />);
    expect(screen.getByText('No saved models match your search.')).toBeInTheDocument();
  });

  it('distinguishes an empty search from no query and clears filters', () => {
    const onClearFilters = vi.fn();
    const { rerender } = render(<FindModelsList {...baseProps} models={[]} onClearFilters={onClearFilters} />);
    expect(screen.getByText('No Hugging Face models match your search.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Clear filters' }));
    expect(onClearFilters).toHaveBeenCalledTimes(1);
    rerender(<FindModelsList {...baseProps} models={[]} searchQuery="" />);
    expect(screen.getByText('Type to search Hugging Face models.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Clear filters' })).not.toBeInTheDocument();
    rerender(<FindModelsList {...baseProps} models={[]} isCachedSearch />);
    expect(screen.getByText('No retained public details match this search.')).toBeInTheDocument();
  });

  it('lists one calm row per result', () => {
    render(<FindModelsList {...baseProps} models={[createModel(), createModel({ repoId: 'test/other', name: 'Other' })]} />);
    const list = screen.getByRole('list', { name: 'Hugging Face models' });
    expect(within(list).getAllByRole('listitem')).toHaveLength(2);
  });

  it('opens one download menu at a time', async () => {
    render(<FindModelsList {...baseProps} models={[createModel(), createModel({ repoId: 'test/other', name: 'Other' })]} />);
    const [first, second] = screen.getAllByRole('button', { name: 'Download options' });
    if (!first || !second) throw new TypeError('Missing download menu triggers');
    fireEvent.click(first);
    expect(screen.getByRole('dialog', { name: 'Download options for Test Model' })).toBeInTheDocument();
    fireEvent.click(second);
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Download options for Test Model' })).not.toBeInTheDocument()
    );
    expect(screen.getByRole('dialog', { name: 'Download options for Other' })).toBeInTheDocument();
  });

  it('labels every active artifact of the repository and controls the first download', () => {
    const onPauseDownload = vi.fn().mockResolvedValue(undefined);
    render(
      <FindModelsList
        {...baseProps}
        onPauseDownload={onPauseDownload}
        models={[
          createModel({
            quants: ['Q4_K_M', 'Q5_K_M'],
            downloadOptions: [
              { quant: 'Q4_K_M', selectedArtifactId: 'test--model__q4_k_m', sizeBytes: 2 * 1024 ** 3, fileGroup: null },
              { quant: 'Q5_K_M', selectedArtifactId: 'test--model__q5_k_m', sizeBytes: 3 * 1024 ** 3, fileGroup: null },
            ],
          }),
        ]}
        downloadStatusByRepo={{
          'test--model__q4_k_m': {
            downloadId: 'download-q4', repoId: 'test/model', selectedArtifactId: 'test--model__q4_k_m',
            status: 'downloading', progress: 0.4, totalBytes: 2 * 1024 ** 3,
          },
          'test--model__q5_k_m': {
            downloadId: 'download-q5', repoId: 'test/model', selectedArtifactId: 'test--model__q5_k_m',
            status: 'queued', progress: 0,
          },
        }}
      />
    );
    expect(screen.getByTitle('Active artifact Q4_K_M')).toBeInTheDocument();
    expect(screen.getByTitle('Active artifact Q5_K_M')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Pause download' }));
    expect(onPauseDownload).toHaveBeenCalledWith('test--model__q4_k_m');
  });

  it('reports a download error recorded under the download key', () => {
    render(
      <FindModelsList
        {...baseProps}
        models={[createModel()]}
        downloadStatusByRepo={{ 'test/model': { downloadId: 'd', repoId: 'test/model', status: 'error' } }}
        downloadErrors={{ 'test/model': 'Not enough disk space' }}
      />
    );
    expect(screen.getByRole('alert')).toHaveTextContent('Not enough disk space');
  });
});
