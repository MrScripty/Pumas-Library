import { useState } from 'react';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { RemoteModelInfo } from '../types/apps';
import type { DownloadStatus } from '../hooks/modelDownloadState';
import { FindModelRow, type FindModelRowProps } from './FindModelRow';

const GIB = 1024 ** 3;

function createModel(overrides: Partial<RemoteModelInfo> = {}): RemoteModelInfo {
  return {
    repoId: 'org/test-model',
    name: 'Test Model',
    developer: 'org',
    kind: 'text-generation',
    formats: ['gguf'],
    quants: ['Q4_K_M', 'Q8_0'],
    downloadOptions: [],
    url: 'https://huggingface.co/org/test-model',
    releaseDate: '2026-01-01T00:00:00Z',
    downloads: 1234,
    totalSizeBytes: null,
    compatibleEngines: ['llama.cpp', 'strata'],
    servingTask: {
      state: 'known',
      tasks: ['chat', 'completion'],
      category: 'llm',
      declared_task: 'text-generation',
      reason: 'llm models (text-generation) need an engine that serves chat or completion',
    },
    runtimeProviders: [
      { provider: 'strata', display_name: 'Strata', runnable: true, refusal: null },
      { provider: 'llama_cpp', display_name: 'llama.cpp', runnable: true, refusal: null },
      {
        provider: 'trellis_cpp',
        display_name: 'trellis.cpp',
        runnable: false,
        refusal: {
          code: 'unsupported_task',
          severity: 'non_critical',
          message: 'trellis.cpp serves 3D generation, not llm models (text-generation)',
        },
      },
    ],
    ...overrides,
  };
}

const exactOptions: NonNullable<RemoteModelInfo['downloadOptions']> = [
  { quant: 'Q4_K_M', sizeBytes: 2 * GIB, companionSizeBytes: 20 * 1024, fileGroup: null },
  { quant: 'Q8_0', sizeBytes: 4 * GIB, fileGroup: null },
];

type Callbacks = Pick<
  FindModelRowProps,
  | 'onHydrateModelDetails'
  | 'onStartDownload'
  | 'onCancelDownload'
  | 'onPauseDownload'
  | 'onResumeDownload'
  | 'onOpenUrl'
  | 'onSearchDeveloper'
  | 'onHfAuthClick'
>;

function callbacks(): Required<Callbacks> {
  return {
    onHydrateModelDetails: vi.fn().mockResolvedValue(undefined),
    onStartDownload: vi.fn().mockResolvedValue(undefined),
    onCancelDownload: vi.fn().mockResolvedValue(undefined),
    onPauseDownload: vi.fn().mockResolvedValue(undefined),
    onResumeDownload: vi.fn().mockResolvedValue(undefined),
    onOpenUrl: vi.fn(),
    onSearchDeveloper: vi.fn(),
    onHfAuthClick: vi.fn(),
  };
}

/** One row with the list's menu and selection state. */
function Row({
  props,
  ...overrides
}: Partial<FindModelRowProps> & { props: Required<Callbacks> }) {
  const [isMenuOpen, setIsMenuOpen] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  return (
    <ul>
      <FindModelRow
        model={createModel()}
        downloadKey="org/test-model"
        isHydratingDetails={false}
        isMenuOpen={isMenuOpen}
        selectedGroups={selected}
        onToggleMenu={() => setIsMenuOpen((open) => !open)}
        onCloseMenu={() => setIsMenuOpen(false)}
        onToggleGroup={(label) =>
          setSelected((current) => {
            const next = new Set(current);
            if (next.has(label)) next.delete(label);
            else next.add(label);
            return next;
          })
        }
        onClearSelection={() => setSelected(new Set())}
        {...props}
        {...overrides}
      />
    </ul>
  );
}

function status(overrides: Partial<DownloadStatus>): DownloadStatus {
  return { downloadId: 'dl-1', repoId: 'org/test-model', status: 'downloading', ...overrides };
}

afterEach(() => {
  vi.useRealTimers();
});

describe('FindModelRow', () => {
  it('shows the result metadata from the search', () => {
    render(<Row props={callbacks()} />);
    const row = screen.getByRole('listitem');
    expect(within(row).getByText('Test Model')).toBeInTheDocument();
    expect(within(row).getByRole('img', { name: 'text-generation' })).toBeInTheDocument();
    expect(within(row).getByText('GGUF')).toBeInTheDocument();
    expect(within(row).getByText('Q4_K_M, Q8_0')).toBeInTheDocument();
    expect(within(row).getByLabelText(`${(1234).toLocaleString()} downloads`)).toBeInTheDocument();
    expect(within(row).getByText(/^Updated /)).toBeInTheDocument();
  });

  it('names the engines the backend says run the result, not the deprecated format table', () => {
    render(<Row props={callbacks()} engineInfo={(provider) => ({ name: provider, iconSrc: `/${provider}.svg` })} />);
    const row = screen.getByRole('listitem');
    expect(within(row).getByText('Runs on Strata, llama.cpp')).toBeInTheDocument();
    expect(within(row).getByText('llama.cpp').closest('.engines-meta')).toHaveAttribute(
      'title',
      'llm models (text-generation) need an engine that serves chat or completion',
    );
    expect(within(row).queryByText('trellis.cpp')).not.toBeInTheDocument();
    expect(within(row).queryByText('llama.cpp, strata')).not.toBeInTheDocument();
  });

  it('labels engines matched on format only when the backend could not read the task', () => {
    const reason = 'the repository declares no task, so engines are matched on artifact format only';
    render(
      <Row
        props={callbacks()}
        model={createModel({
          kind: 'unknown',
          servingTask: { state: 'unknown', tasks: [], category: 'unknown', declared_task: null, reason },
        })}
      />,
    );
    expect(screen.getByText('Loads its format, task unknown: Strata, llama.cpp')).toBeInTheDocument();
    expect(screen.getByText('Loads its format:').closest('.engines-meta')).toHaveAttribute('title', reason);
    expect(screen.queryByText(/^Runs on/)).not.toBeInTheDocument();
  });

  it('shows no engines when the backend matched none', () => {
    render(<Row props={callbacks()} model={createModel({ runtimeProviders: [] })} />);
    expect(screen.queryByText(/^Runs on/)).not.toBeInTheDocument();
  });

  it('marks a choice the library already holds instead of offering it', () => {
    const props = callbacks();
    const options = exactOptions.map((option) =>
      option.quant === 'Q4_K_M' ? { ...option, libraryModelIds: ['llm/org/test-model-q4'] } : option,
    );
    render(<Row props={props} model={createModel({ downloadOptions: options })} hasHydratedDetails />);
    expect(screen.getByLabelText('Q4_K_M, already in your library')).toHaveClass('qbtn', 'have');
    expect(screen.queryByRole('button', { name: /^Download Q4_K_M/ })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Download Q8_0, 4.00 GB' })).toBeInTheDocument();
  });

  it('searches by developer and opens the model page', () => {
    const props = callbacks();
    render(<Row props={props} />);
    fireEvent.click(screen.getByRole('button', { name: 'Search models by org' }));
    expect(props.onSearchDeveloper).toHaveBeenCalledWith('org');
    fireEvent.click(screen.getByRole('button', { name: 'Open Test Model on Hugging Face' }));
    expect(props.onOpenUrl).toHaveBeenCalledWith('https://huggingface.co/org/test-model');
  });

  it('loads download details when the menu first opens, not before and not twice', () => {
    const props = callbacks();
    render(<Row props={props} />);
    expect(props.onHydrateModelDetails).not.toHaveBeenCalled();
    const trigger = screen.getByRole('button', { name: 'Download options' });
    expect(trigger).toHaveTextContent('Download');
    fireEvent.click(trigger);
    expect(props.onHydrateModelDetails).toHaveBeenCalledTimes(1);
    fireEvent.click(trigger);
    expect(props.onHydrateModelDetails).toHaveBeenCalledTimes(1);
    expect(props.onStartDownload).not.toHaveBeenCalled();
  });

  it('offers one button per choice, with its size, once details are exact', () => {
    const props = callbacks();
    render(<Row props={props} model={createModel({ downloadOptions: exactOptions, totalSizeBytes: 6 * GIB })} hasHydratedDetails />);
    const q4 = screen.getByRole('button', { name: 'Download Q4_K_M, 2.00 GB, with 20.0 KB of card, license and code' });
    expect(q4).toHaveTextContent('Q4_K_M2.00 GB');
    expect(screen.getByText('2.00-4.00 GB')).toBeInTheDocument();
    fireEvent.click(q4);
    expect(props.onStartDownload).toHaveBeenCalledWith(expect.objectContaining({ repoId: 'org/test-model' }), 'Q4_K_M');
    fireEvent.click(screen.getByRole('button', { name: 'Download Q8_0, 4.00 GB' }));
    expect(props.onStartDownload).toHaveBeenLastCalledWith(expect.anything(), 'Q8_0');
  });

  it('keeps every choice and All files in the menu beside the inline buttons', async () => {
    const props = callbacks();
    render(<Row props={props} model={createModel({ downloadOptions: exactOptions, totalSizeBytes: 6 * GIB })} hasHydratedDetails />);
    const trigger = screen.getByRole('button', { name: 'Download options' });
    expect(trigger).toHaveAttribute('aria-haspopup', 'dialog');
    trigger.focus();
    fireEvent.click(trigger);
    const menu = screen.getByRole('dialog', { name: 'Download options for Test Model' });
    expect(trigger).toHaveAttribute('aria-controls', menu.id);
    expect(within(menu).getByRole('button', { name: 'Q4_K_M (2.00 GB + 20.0 KB card, license & code)' })).toBeInTheDocument();
    await waitFor(() => expect(within(menu).getByRole('button', { name: /^Q4_K_M/ })).toHaveFocus());
    fireEvent.click(within(menu).getByRole('button', { name: 'All files (6.00 GB)' }));
    expect(props.onStartDownload).toHaveBeenCalledWith(expect.anything(), null);
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
  });

  it('dismisses the menu with Escape and returns focus to its trigger', async () => {
    render(<Row props={callbacks()} model={createModel({ downloadOptions: exactOptions })} hasHydratedDetails />);
    const trigger = screen.getByRole('button', { name: 'Download options' });
    trigger.focus();
    fireEvent.click(trigger);
    await waitFor(() => expect(screen.getByRole('button', { name: /^Q4_K_M \(/ })).toHaveFocus());
    fireEvent.keyDown(document, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(trigger).toHaveFocus();
  });

  it('chooses many choices only in the menu', () => {
    const many = ['Q2_K', 'Q3_K_M', 'Q4_K_M', 'Q8_0'].map((quant) => ({ quant, sizeBytes: GIB, fileGroup: null }));
    render(<Row props={callbacks()} model={createModel({ quants: many.map((o) => o.quant), downloadOptions: many })} hasHydratedDetails />);
    expect(screen.queryByRole('button', { name: /^Download Q/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Download options' }));
    expect(within(screen.getByRole('dialog')).getAllByRole('button', { name: /^Q/ })).toHaveLength(4);
  });

  it('picks file groups with shard counts, totals and the download of the selection', () => {
    const props = callbacks();
    const groups = [
      { quant: 'bf16', sizeBytes: 8 * GIB, fileGroup: { label: 'bf16', shardCount: 2, filenames: ['a-1.safetensors', 'a-2.safetensors'] } },
      { quant: 'fp8', sizeBytes: 4 * GIB, fileGroup: { label: 'fp8', shardCount: 1, filenames: ['b.safetensors'] } },
    ];
    render(<Row props={props} model={createModel({ formats: ['safetensors'], downloadOptions: groups, totalSizeBytes: 12 * GIB })} hasHydratedDetails />);
    expect(screen.queryByRole('button', { name: /^Download (bf16|fp8)/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Download options' }));
    const menu = screen.getByRole('dialog');
    expect(within(menu).getByText('bf16 (2 shards)')).toBeInTheDocument();
    const selectButton = within(menu).getByRole('button', { name: /^Download selected/ });
    expect(selectButton).toBeDisabled();
    fireEvent.click(within(menu).getByRole('checkbox', { name: /bf16/ }));
    fireEvent.click(within(menu).getByRole('checkbox', { name: /fp8/ }));
    expect(within(menu).getByRole('button', { name: 'Download selected (12.0 GB)' })).toBeEnabled();
    fireEvent.click(within(menu).getByRole('button', { name: 'Download selected (12.0 GB)' }));
    expect(props.onStartDownload).toHaveBeenCalledWith(expect.anything(), null, ['a-1.safetensors', 'a-2.safetensors', 'b.safetensors']);
  });

  it('shows a failed details lookup in the menu and retries only when asked', () => {
    const props = callbacks();
    render(<Row props={props} hydrationError="Details lookup unavailable" />);
    fireEvent.click(screen.getByRole('button', { name: 'Download options' }));
    expect(props.onHydrateModelDetails).not.toHaveBeenCalled();
    const menu = screen.getByRole('dialog');
    expect(within(menu).getByRole('alert')).toHaveTextContent('Details lookup unavailable');
    fireEvent.click(within(menu).getByRole('button', { name: 'Retry download details' }));
    expect(props.onHydrateModelDetails).toHaveBeenCalledTimes(1);
  });

  it('shows the progress of a known total with pause, queue another and hold to cancel', () => {
    vi.useFakeTimers();
    const props = callbacks();
    render(
      <Row
        props={props}
        model={createModel({ downloadOptions: exactOptions })}
        hasHydratedDetails
        downloadStatus={status({ progress: 0.42, totalBytes: 4 * GIB, downloadedBytes: 1.7 * GIB, speed: 18 * 1024 ** 2 })}
      />
    );
    const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
    expect(bar).toHaveAttribute('aria-valuenow', '42');
    expect(bar.getAttribute('aria-valuetext')).toMatch(/^Downloading, 42%, /);
    expect(screen.queryByRole('button', { name: /^Download Q/ })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Queue another download' })).toHaveAttribute('aria-haspopup', 'dialog');

    fireEvent.click(screen.getByRole('button', { name: 'Pause download' }));
    expect(props.onPauseDownload).toHaveBeenCalledWith('org/test-model');

    const cancel = screen.getByRole('button', { name: 'Hold to cancel the download' });
    fireEvent.pointerDown(cancel);
    act(() => { vi.advanceTimersByTime(2100); });
    expect(props.onCancelDownload).toHaveBeenCalledWith('org/test-model');
  });

  it('shows bytes and speed, not a percentage, while the total is unknown', () => {
    render(<Row props={callbacks()} downloadStatus={status({ downloadedBytes: 3 * 1024 ** 2, speed: 1024 ** 2 })} />);
    const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
    expect(bar).not.toHaveAttribute('aria-valuenow');
    expect(bar.getAttribute('aria-valuetext')).toMatch(/^Downloading · 3\.0 MB downloaded/);
  });

  it('waits while queued without a pause control', () => {
    render(<Row props={callbacks()} downloadStatus={status({ status: 'queued', progress: 0 })} />);
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuetext', 'Queued');
    expect(screen.queryByRole('button', { name: 'Pause download' })).not.toBeInTheDocument();
  });

  it('resumes a paused download and retries a failed one', () => {
    const props = callbacks();
    const { rerender } = render(<Row props={props} downloadStatus={status({ status: 'paused', progress: 0.5, totalBytes: GIB })} />);
    expect(screen.getByRole('progressbar').getAttribute('aria-valuetext')).toBe('Paused at 50%');
    fireEvent.click(screen.getByRole('button', { name: 'Resume download' }));
    expect(props.onResumeDownload).toHaveBeenCalledWith('org/test-model');
    expect(screen.getByRole('button', { name: 'Hold to cancel the download and delete its partial files' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Download options' })).not.toBeInTheDocument();

    rerender(<Row props={props} downloadStatus={status({ status: 'error', progress: 0.5, totalBytes: GIB })} />);
    fireEvent.click(screen.getByRole('button', { name: 'Retry download' }));
    expect(props.onResumeDownload).toHaveBeenCalledTimes(2);
  });

  it('says why a download waits for its drive', () => {
    render(
      <Row
        props={callbacks()}
        downloadStatus={status({ status: 'paused', waitingForVolume: 'Second drive is not connected' })}
      />,
    );
    expect(screen.getByRole('status')).toHaveTextContent(
      'Waiting for its drive: Second drive is not connected',
    );
  });

  it('names the artifacts downloading, the retry and the backend refusal with its way out', () => {
    const props = callbacks();
    render(
      <Row
        props={props}
        activeArtifactLabels={['Q4_K_M', 'Q8_0']}
        downloadStatus={status({ retrying: true, retryAttempt: 2, retryLimit: 5, nextRetryDelaySeconds: 3 })}
        modelError="Request failed: 401 Unauthorized"
      />
    );
    expect(screen.getByTitle('Active artifact Q4_K_M')).toBeInTheDocument();
    expect(screen.getByTitle('Active artifact Q8_0')).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('Retrying 2/5 in 3.0s');
    expect(screen.getByRole('alert')).toHaveTextContent('Request failed: 401 Unauthorized');
    fireEvent.click(screen.getByRole('button', { name: 'Sign in to Hugging Face' }));
    expect(props.onHfAuthClick).toHaveBeenCalledTimes(1);
  });

  it('offers sign-in only for an authorization refusal', () => {
    render(<Row props={callbacks()} modelError="Disk is full" />);
    expect(screen.getByRole('alert')).toHaveTextContent('Disk is full');
    expect(screen.queryByRole('button', { name: 'Sign in to Hugging Face' })).not.toBeInTheDocument();
  });

  it('shows a saved observation without download choices but keeps existing download controls', () => {
    const props = callbacks();
    const cachedDiscovery = {
      source: 'authenticated-hf-detail-cache' as const,
      seenWith: 'token' as const,
      visibilityObserved: 'gated' as const,
      freshness: 'stale' as const,
      sourceUrl: 'https://huggingface.co/api/models/org/test-model',
      observedAt: '2026-11-01T00:00:00Z',
      freshUntil: null,
      revisionObserved: null,
    };
    render(
      <Row
        props={props}
        isCached
        model={createModel({ cachedDiscovery, compatibleEngines: [] })}
        downloadStatus={status({ progress: 0.1, totalBytes: GIB })}
      />
    );
    const observation = screen.getByLabelText('Cached discovery observation');
    expect(observation).toHaveTextContent('Cached observation · stale');
    expect(observation).toHaveTextContent('Revision observed: Not recorded');
    expect(observation).toHaveTextContent('Seen: with your Hugging Face token');
    expect(observation).toHaveTextContent('Access when observed: gated');
    expect(screen.getByText('Switch to Hugging Face search for current download details.')).toBeInTheDocument();
    expect(screen.getByText('Download details require online check')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /download options|queue another/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Pause existing download' }));
    expect(props.onPauseDownload).toHaveBeenCalledWith('org/test-model');
    expect(screen.getByRole('button', { name: 'Hold to cancel the existing download' })).toBeInTheDocument();
  });

  it('marks a result Pumas saved earlier with when it was last seen, and only that one', () => {
    const observed = { observedAt: '2026-11-01T12:00:00Z' };
    const { rerender } = render(<Row props={callbacks()} model={createModel({ ...observed, cached: true })} />);
    expect(screen.getByText(/^Saved, last seen/).querySelector('time')).toHaveAttribute('datetime', observed.observedAt);
    expect(screen.queryByText('Seen with your Hugging Face token')).not.toBeInTheDocument();
    rerender(<Row props={callbacks()} model={createModel({ ...observed, cached: true, seenWith: 'token' })} />);
    expect(screen.getByText('Seen with your Hugging Face token')).toBeInTheDocument();
    rerender(<Row props={callbacks()} model={createModel({ ...observed, cached: false, seenWith: 'token' })} />);
    expect(screen.queryByText('Seen with your Hugging Face token')).not.toBeInTheDocument();
    expect(screen.queryByText(/^Saved, last seen/)).not.toBeInTheDocument();
  });

  it('reaches every control by keyboard, the reveal-on-hover one included', () => {
    render(<Row props={callbacks()} model={createModel({ downloadOptions: exactOptions })} hasHydratedDetails />);
    const row = screen.getByRole('listitem');
    const reachable = Array.from(row.querySelectorAll<HTMLButtonElement>('button'))
      .filter((button) => !button.disabled && button.tabIndex >= 0)
      .map((button) => button.getAttribute('aria-label'));
    expect(reachable).toEqual([
      'Search models by org',
      'Download Q4_K_M, 2.00 GB, with 20.0 KB of card, license and code',
      'Download Q8_0, 4.00 GB',
      'Download options',
      'Open Test Model on Hugging Face',
    ]);
  });
});
