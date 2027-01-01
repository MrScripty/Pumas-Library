import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { LocalModelsList } from './LocalModelsList';
import { buildDownloadingModels, mergeLocalModelGroups } from './ModelManagerUtils';
import type { ModelCategory, ModelInfo, RelatedModelsState } from '../types/apps';
import type { DownloadStatus } from '../hooks/modelDownloadState';

vi.mock('./ModelMetadataModal', () => ({
  ModelMetadataModal: ({
    modelId,
    modelName,
  }: {
    modelId: string;
    modelName: string;
  }) => (
    <div data-testid="metadata-modal">
      {modelId}:{modelName}
    </div>
  ),
}));

const modelGroups: ModelCategory[] = [
  {
    category: 'llm',
    models: [
      {
        id: 'llm/llama/test-model',
        name: 'Test Model',
        category: 'llm',
        modelDir: '/tmp/models/llm/llama/test-model',
        format: 'gguf',
        quant: 'Q4_K_M',
        size: 1024 ** 3,
        hasDependencies: true,
        dependencyCount: 1,
        primaryFormat: 'gguf',
      },
    ],
  },
];

describe('LocalModelsList', () => {
  it.each(['queued', 'downloading', 'pausing', 'paused', 'cancelling', 'error'] as const)(
    'does not report unavailable recovery for a managed catalog download (%s)', (status) => {
      const onPauseDownload = vi.fn();
      const onResumeDownload = vi.fn();
      const onRecoverPartialDownload = vi.fn();
      const catalog: ModelCategory[] = [{ category: 'llm', models: [{
        id: 'llm/llama/test-model', name: 'Test Model', category: 'llm',
        provenance: 'catalog', isPartialDownload: true,
      }] }];
      const groups = mergeLocalModelGroups(catalog, buildDownloadingModels({
        'dl-current': {
          downloadId: 'dl-current', libraryModelId: 'llm/llama/test-model',
          repoId: 'org/test-model', status, progress: 0.42,
        },
      }));
      render(<LocalModelsList
        modelGroups={groups}
        starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
        totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
        onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()} onPauseDownload={onPauseDownload}
        onResumeDownload={onResumeDownload} onRecoverPartialDownload={onRecoverPartialDownload}
      />);

      expect(screen.getByText('Test Model')).toBeVisible();
      expect(screen.queryByRole('button', { name: 'Hold to remove this partial download' }))
        .not.toBeInTheDocument();
      if (status === 'downloading' || status === 'queued') {
        fireEvent.click(screen.getByRole('button', { name: 'Pause download' }));
        expect(onPauseDownload).toHaveBeenCalledWith('dl-current');
        expect(onResumeDownload).not.toHaveBeenCalled();
      } else if (status === 'paused' || status === 'error') {
        fireEvent.click(screen.getByRole('button', { name: status === 'paused' ? 'Resume download' : 'Retry download' }));
        expect(onResumeDownload).toHaveBeenCalledWith('dl-current');
        expect(onPauseDownload).not.toHaveBeenCalled();
      } else {
        expect(screen.queryByRole('button', { name: 'Pause download' })).not.toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Resume download' })).not.toBeInTheDocument();
        expect(screen.queryByRole('button', { name: 'Retry download' })).not.toBeInTheDocument();
      }
      expect(onRecoverPartialDownload).not.toHaveBeenCalled();
    }
  );

  it('shows a refused resume as the backend\'s reason beside the paused download', () => {
    const reason = 'Could not resume FLUX.3: a library scan is still using the model library. Try again when it finishes.';
    const catalog: ModelCategory[] = [{ category: 'diffusion', models: [{
      id: 'diffusion/flux/flux', name: 'FLUX.3', category: 'diffusion', provenance: 'catalog',
    }] }];
    const groups = mergeLocalModelGroups(catalog, buildDownloadingModels({
      'dl-paused': {
        downloadId: 'dl-paused', libraryModelId: 'diffusion/flux/flux', repoId: 'org/flux',
        status: 'paused', progress: 0.25, downloadedBytes: 1024, totalBytes: 4096,
      },
    }));
    render(<LocalModelsList
      modelGroups={groups}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()} onResumeDownload={vi.fn()}
      downloadErrors={{ 'dl-paused': reason }}
    />);

    expect(screen.getByRole('alert')).toHaveTextContent(`Download action failed: ${reason}`);
    expect(screen.getByRole('button', { name: 'Resume download' })).toBeEnabled();
  });

  it('keeps a model without files listed: it can be deleted but not run', () => {
    const onDeleteModel = vi.fn();
    render(<LocalModelsList
      modelGroups={[{ category: 'llm', models: [{
        id: 'llm/llama/gone', name: 'Gone', category: 'llm', provenance: 'catalog',
        primaryFormat: 'gguf', filesMissing: 'Its folder is not there.',
      }] }]}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()} onServeModel={vi.fn()} onConvertModel={vi.fn()}
      onDeleteModel={onDeleteModel}
    />);

    expect(screen.getByText('Files missing')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Run Gone' })).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Convert to safetensors' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Hold to delete' })).toBeEnabled();
  });

  it('shows the bytes downloaded and the speed while the total is unknown', () => {
    const catalog: ModelCategory[] = [{ category: 'diffusion', models: [{
      id: 'diffusion/flux/flux', name: 'flux', category: 'diffusion', provenance: 'catalog',
    }] }];
    const groups = mergeLocalModelGroups(catalog, buildDownloadingModels({
      'dl-unknown-total': {
        downloadId: 'dl-unknown-total', libraryModelId: 'diffusion/flux/flux', repoId: 'org/flux',
        status: 'downloading',
        progress: 0, downloadedBytes: 3.83 * 1024 ** 3, speed: 183 * 1024,
      },
    }));
    render(<LocalModelsList
      modelGroups={groups}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()}
    />);

    expect(screen.getByText('3.83 GB downloaded · 183.0 KB/s')).toBeVisible();
    expect(screen.getByRole('progressbar', { name: 'flux download' })).toHaveAttribute(
      'aria-valuetext', 'Downloading · 3.83 GB downloaded · 183.0 KB/s'
    );
    expect(screen.queryByText('0%')).not.toBeInTheDocument();
  });

  describe('a download with a known total shows its percentage and the backend speed', () => {
    const renderKnownTotal = (status: DownloadStatus['status'], speed?: number) => {
      const catalog: ModelCategory[] = [{ category: 'diffusion', models: [{
        id: 'diffusion/flux/flux', name: 'flux', category: 'diffusion', provenance: 'catalog',
      }] }];
      const groups = mergeLocalModelGroups(catalog, buildDownloadingModels({
        'dl-known-total': {
          downloadId: 'dl-known-total', libraryModelId: 'diffusion/flux/flux', repoId: 'org/flux',
          status,
          progress: 0.42, downloadedBytes: 42 * 1024 ** 2, totalBytes: 100 * 1024 ** 2,
          ...(speed === undefined ? {} : { speed }),
        },
      }));
      render(<LocalModelsList
        modelGroups={groups}
        starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
        totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
        onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
      />);
      return screen.getByRole('progressbar', { name: 'flux download' });
    };

    it('shows the speed beside the percentage while bytes arrive', () => {
      const bar = renderKnownTotal('downloading', 18.3 * 1024 ** 2);
      expect(screen.getByText('42% · 18.3 MB/s')).toBeVisible();
      expect(bar).toHaveAttribute('aria-valuenow', '42');
      expect(bar).toHaveAttribute('aria-valuetext', 'Downloading, 42%, 18.3 MB/s');
    });

    it.each([
      ['before the first measurement', undefined],
      ['while the backend measures no bytes arriving', 0],
    ])('shows no speed %s', (_case, speed) => {
      const bar = renderKnownTotal('downloading', speed);
      expect(screen.getByText('42%')).toBeVisible();
      expect(bar).toHaveAttribute('aria-valuetext', 'Downloading, 42%');
      expect(screen.queryByText(/\/s/)).not.toBeInTheDocument();
    });

    it.each([
      ['paused', 'Paused at 42%'],
      ['error', 'Failed at 42%'],
    ] as const)('keeps the %s wording and shows no speed', (status, label) => {
      const bar = renderKnownTotal(status, 18.3 * 1024 ** 2);
      expect(bar).toHaveAttribute('aria-valuetext', label);
      expect(screen.getByText('42%')).toBeVisible();
      expect(screen.queryByText(/\/s/)).not.toBeInTheDocument();
    });

    it('keeps a queued download queued, with no speed', () => {
      const bar = renderKnownTotal('queued', 18.3 * 1024 ** 2);
      expect(bar).toHaveAttribute('aria-valuetext', 'Queued');
      expect(screen.getByText('Queued')).toBeVisible();
      expect(screen.queryByText(/\/s/)).not.toBeInTheDocument();
    });
  });

  it('shows a download notice in its row and details, never as a failure', () => {
    const notice = 'The 500000 bytes of model.gguf already on disk were not the start of the published file; they were discarded and the file is fetched whole';
    const catalog: ModelCategory[] = [{ category: 'llm', models: [{
      id: 'llm/acme/model', name: 'model', category: 'llm', provenance: 'catalog',
    }] }];
    const groups = mergeLocalModelGroups(catalog, buildDownloadingModels({
      'dl-notice': {
        downloadId: 'dl-notice', libraryModelId: 'llm/acme/model', repoId: 'acme/model',
        status: 'downloading', progress: 0.5, totalBytes: 4096, notices: [notice],
      },
    }));
    render(<LocalModelsList
      modelGroups={groups}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()}
    />);

    expect(screen.getByRole('list', { name: 'model download notices' })).toHaveTextContent(notice);
    expect(screen.getByLabelText('1 download notice(s)')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it.each([false, true])('uses current recovery authority for inactive partial models (ticket=%s)', (hasRecovery) => {
    const onRecoverPartialDownload = vi.fn();
    const onDeleteModel = vi.fn();
    const message = 'This download does not record the repository it came from, so it '
      + 'cannot be resumed. Remove it and download the model again.';
    const model = {
      id: 'llm/llama/test-model', name: 'Test Model', category: 'llm',
      provenance: 'catalog' as const, isPartialDownload: true, downloadProgress: 0.42,
      recovery: hasRecovery ? {
        recoveryToken: `v1:${'a'.repeat(64)}`, repoId: 'org/test-model',
        selectedArtifactFiles: ['weights.gguf'],
      } : undefined,
      recoveryUnavailable: hasRecovery ? undefined : {
        reasonCode: 'source_not_recorded' as const, message, actions: ['remove' as const],
      },
    };
    render(<LocalModelsList
      modelGroups={[{ category: 'llm', models: [model] }]}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()} onResumeDownload={vi.fn()}
      onRecoverPartialDownload={onRecoverPartialDownload} onDeleteModel={onDeleteModel}
    />);

    if (hasRecovery) {
      expect(screen.queryByText(message)).not.toBeInTheDocument();
      fireEvent.click(screen.getByRole('button', { name: 'Resume partial download (42%)' }));
      expect(onRecoverPartialDownload).toHaveBeenCalledWith(model);
      expect(screen.queryByRole('button', { name: 'Hold to remove this partial download' }))
        .not.toBeInTheDocument();
    } else {
      // The backend's reason is shown, not a frontend-invented dead end, and
      // the removal it offers stays in view instead of a disabled Resume.
      expect(screen.getAllByText(message).find((element) => element.closest('.row-extra'))).toBeVisible();
      expect(screen.queryByRole('button', { name: /Resume partial download/ })).not.toBeInTheDocument();
      const remove = screen.getByRole('button', { name: 'Hold to remove this partial download' });
      expect(remove).not.toHaveClass('reveal');
      expect(onRecoverPartialDownload).not.toHaveBeenCalled();
    }
  });

  describe('a partial download shows the paused progress bar', () => {
    const recovery = {
      recoveryToken: `v1:${'a'.repeat(64)}`, repoId: 'org/test-model',
      selectedArtifactFiles: ['weights.gguf'],
    };
    const renderPartial = (model: ModelInfo) => render(<LocalModelsList
      modelGroups={[{ category: 'llm', models: [model] }]}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()} onRecoverPartialDownload={vi.fn()} onDeleteModel={vi.fn()}
    />);
    // The pointer's tooltip over the bar, which shows the backend's reason.
    const tooltipOf = (bar: HTMLElement) => {
      const describedBy = bar.closest('.prog')?.getAttribute('aria-describedby');
      return describedBy ? document.getElementById(describedBy) : null;
    };
    const partial = (fields: Partial<ModelInfo>): ModelInfo => ({
      id: 'llm/llama/test-model', name: 'Test Model', category: 'llm',
      provenance: 'catalog', isPartialDownload: true, recovery, ...fields,
    });

    it('shows the percentage when the total is known', () => {
      renderPartial(partial({ downloadProgress: 0.42, downloadedBytes: 1720 }));

      const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
      expect(bar).toHaveAttribute('aria-valuenow', '42');
      expect(bar).toHaveAttribute('aria-valuetext', 'Partial download, 42%');
      expect(bar.closest('.prog')).toHaveClass('paused');
      expect(screen.getByText('42%')).toBeVisible();
      expect(screen.queryByText(/Partial download/)).not.toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Resume partial download (42%)' })).toBeEnabled();
      // The backend's reason is the bar's description and its tooltip.
      expect(bar).toHaveAccessibleDescription('Some expected files are missing.');
      expect(tooltipOf(bar)).toHaveTextContent('Some expected files are missing.');
    });

    it('says less than 1% rather than 0% when some bytes are there', () => {
      renderPartial(partial({ downloadProgress: 0.003 }));

      const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
      expect(bar).toHaveAttribute('aria-valuenow', '0');
      expect(bar).toHaveAttribute('aria-valuetext', 'Partial download, less than 1%');
      expect(screen.getByText('<1%')).toBeVisible();
      expect(screen.getByRole('button', { name: 'Resume partial download (<1%)' })).toBeInTheDocument();
    });

    it('shows the bytes on disk when the total is unknown', () => {
      renderPartial(partial({ downloadedBytes: 3.83 * 1024 ** 3 }));

      const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
      expect(bar).not.toHaveAttribute('aria-valuenow');
      expect(bar).toHaveAttribute('aria-valuetext', 'Partial download, 3.83 GB downloaded');
      expect(screen.getByText('3.83 GB downloaded')).toBeVisible();
      expect(screen.queryByText(/%/)).not.toBeInTheDocument();
      expect(screen.getByRole('button', { name: 'Resume partial download (3.83 GB downloaded)' }))
        .toBeInTheDocument();
    });

    it('shows a bar with no number when the backend reports neither', () => {
      const { container } = renderPartial(partial({}));

      const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
      expect(bar).not.toHaveAttribute('aria-valuenow');
      expect(bar).toHaveAttribute('aria-valuetext', 'Partial download, progress unknown');
      expect(container.querySelector('.prog .fill')).toBeNull();
      expect(container.querySelector('.prog > span:not([hidden])')).toBeNull();
      expect(screen.getByRole('button', { name: 'Resume partial download' })).toBeInTheDocument();
    });

    it('keeps a partial that cannot be resumed marked beside the bar', () => {
      const message = 'This download does not record the repository it came from, so it '
        + 'cannot be resumed. Remove it and download the model again.';
      const { container } = renderPartial(partial({
        downloadProgress: 0.42, recovery: undefined,
        recoveryUnavailable: { reasonCode: 'source_not_recorded', message, actions: ['remove'] },
      }));

      const bar = screen.getByRole('progressbar', { name: 'Test Model download' });
      expect(bar).toHaveAttribute('aria-valuetext', 'Partial download, 42%, cannot be resumed');
      expect(container.querySelector('.prog .warn svg')).not.toBeNull();
      expect(bar).toHaveAccessibleDescription(message);
      expect(tooltipOf(bar)).toHaveTextContent(message);
      expect(screen.getAllByText(message).find((element) => element.closest('.row-extra'))).toBeVisible();
    });
  });

  it('offers checking again when the backend names something the user can fix', () => {
    const onCheckRecoveryAgain = vi.fn();
    const message = 'The model folder is missing, is a link, or is not where the library '
      + 'expects it, so Pumas will not resume it. Put the folder back in its place in the '
      + 'library, then check again.';
    const model = {
      id: 'llm/llama/test-model', name: 'Test Model', category: 'llm',
      provenance: 'catalog' as const, isPartialDownload: true, downloadProgress: 0.42,
      recoveryUnavailable: {
        reasonCode: 'destination_not_managed' as const, message, actions: ['retry' as const],
      },
    };
    render(<LocalModelsList
      modelGroups={[{ category: 'llm', models: [model] }]}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()} onResumeDownload={vi.fn()} onRecoverPartialDownload={vi.fn()}
      onCheckRecoveryAgain={onCheckRecoveryAgain} onDeleteModel={vi.fn()}
    />);

    expect(screen.getAllByText(message).find((element) => element.closest('.row-extra'))).toBeVisible();
    expect(screen.queryByRole('button', { name: /Resume partial download/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Hold to remove this partial download' }))
      .not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Check again' }));
    expect(onCheckRecoveryAgain).toHaveBeenCalledExactlyOnceWith('llm/llama/test-model');
  });

  it('offers a running model to try beside its stop control', () => {
    const onServeModel = vi.fn();
    render(<LocalModelsList
      modelGroups={modelGroups}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()} onServeModel={onServeModel}
      servedModels={[{ model_id: 'llm/llama/test-model', provider: 'llama_cpp', profile_id: 'llama',
        load_state: 'loaded', device_mode: 'gpu', keep_loaded: true }]}
      engineInfo={() => ({ name: 'llama.cpp', iconSrc: '' })}
      renderStopControl={() => <button type="button">Stop Test Model</button>}
    />);
    expect(screen.getByRole('button', { name: 'Stop Test Model' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Try Test Model' }));
    expect(onServeModel).toHaveBeenCalledWith(expect.objectContaining({ id: 'llm/llama/test-model' }));
  });

  it('renders cached models as display-only without model action controls', () => {
    const callback = vi.fn();
    render(<LocalModelsList
      modelGroups={[{ category: 'llm', models: [{
        id: 'cached', name: 'Test Model', category: 'llm', format: 'gguf',
        provenance: 'cached', relatedAvailable: true,
      }] }]}
      starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
      totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={callback} onToggleLink={callback} onToggleRelated={callback}
      onOpenRelatedUrl={callback} onServeModel={callback} onDeleteModel={callback}
      onRecoverPartialDownload={callback} onConvertModel={callback}
    />);
    expect(screen.getByText('Test Model')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Test Model' })).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Star')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Convert model format' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /delete|link|serve|load/i })).not.toBeInTheDocument();
    fireEvent.click(screen.getByText('Test Model'), { ctrlKey: true });
    expect(screen.queryByTestId('metadata-modal')).not.toBeInTheDocument();
    expect(callback).not.toHaveBeenCalled();
  });
  it('renders format, quant, size, and dependency badge for local models', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
        onServeModel={vi.fn()}
      />
    );

    expect(screen.getByText('GGUF')).toBeInTheDocument();
    expect(screen.getByText('Q4_K_M')).toBeInTheDocument();
    expect(screen.getByText('1.0 GB')).toBeInTheDocument();
    expect(screen.getByText(/with dependencies/)).toBeInTheDocument();
    expect(screen.queryByText('Format')).not.toBeInTheDocument();
    expect(screen.queryByText('Quant')).not.toBeInTheDocument();
    expect(screen.queryByText('Size')).not.toBeInTheDocument();
  });

  it('renders backend-confirmed loaded state for served models', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        servedModels={[
          {
            model_id: 'llm/llama/test-model',
            model_alias: 'llm/llama/test-model',
            provider: 'llama_cpp',
            profile_id: 'llama-profile',
            load_state: 'loaded',
            device_mode: 'cpu',
            keep_loaded: true,
            endpoint_url: 'http://127.0.0.1:20617/',
          },
        ]}
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
        onServeModel={vi.fn()}
      />
    );

    expect(screen.getByText('Loaded')).toBeInTheDocument();
    expect(screen.getAllByText(/http:\/\/127.0.0.1:20617\//).length).toBeGreaterThan(0);
    expect(screen.getByRole('button', { name: /is running/i })).toBeEnabled();
  });

  it('retains an unavailable profile row as evidence without claiming it is loaded', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups}
        starredModels={new Set()} excludedModels={new Set()} selectedAppId="llama-cpp"
        servedModels={[{
          model_id: 'llm/llama/test-model', model_alias: 'test', provider: 'llama_cpp',
          profile_id: 'offline', load_state: 'loaded', device_mode: 'cpu', keep_loaded: true,
        }]}
        routerProfiles={[{
          profile_id: 'offline', generation: 4, observation_state: 'unavailable',
          catalog_state: 'uncertain', pending_model_ids: [], last_error: 'router unreachable',
        }]}
        totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
        onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()} onServeModel={vi.fn()}
      />
    );
    expect(screen.getByText('Unavailable')).toBeVisible();
    expect(screen.queryByText('Loaded')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: /^Run / })).toBeEnabled();
  });

  it('shows pending and unavailable profile state even without a retained served row', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups} starredModels={new Set()} excludedModels={new Set()}
        selectedAppId="llama-cpp" servedModels={[]}
        routerProfiles={[{
          profile_id: 'router-profile', generation: 8, observation_state: 'unavailable',
          catalog_state: 'pending', pending_model_ids: ['models/new'], last_error: null,
        }]}
        totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
        onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()} onServeModel={vi.fn()}
      />
    );
    expect(screen.getByText('Router status unavailable for profile router-profile.')).toBeVisible();
    expect(screen.getByText('Library changes pending profile restart for router-profile.')).toBeVisible();
  });

  it('withdraws loaded presentation when the serving observation is globally unavailable', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups} starredModels={new Set()} excludedModels={new Set()}
        selectedAppId="llama-cpp"
        servedModels={[{
          model_id: 'llm/llama/test-model', provider: 'llama_cpp', profile_id: 'router-profile',
          load_state: 'loaded', device_mode: 'cpu', keep_loaded: true,
        }]}
        servingControlObservation={{ kind: 'unavailable', message: 'transport failed' }}
        totalModels={1} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
        onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()} onServeModel={vi.fn()}
      />
    );
    expect(screen.getByText(/Serving status unavailable\. The last observed model state is retained/)).toBeVisible();
    expect(screen.queryByText('Loaded')).not.toBeInTheDocument();
    expect(screen.getByText('Unavailable')).toBeVisible();
  });

  it('renders backend-confirmed loading state for a local model', () => {
    const onServeModel = vi.fn();
    render(
      <LocalModelsList
        modelGroups={modelGroups}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        servedModels={[
          {
            model_id: 'llm/llama/test-model',
            model_alias: 'llm/llama/test-model',
            provider: 'llama_cpp',
            profile_id: 'llama-profile',
            load_state: 'loading',
            device_mode: 'cpu',
            keep_loaded: true,
            endpoint_url: null,
          },
        ]}
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
        onServeModel={onServeModel}
      />
    );

    expect(screen.getByText('Loading')).toBeInTheDocument();
    expect(screen.queryByText('Loaded')).not.toBeInTheDocument();
    const openDialog = screen.getByRole('button', { name: /is loading/i });
    expect(openDialog).toBeEnabled();
    fireEvent.click(openDialog);
    const [firstGroup] = modelGroups;
    const [firstModel] = firstGroup?.models ?? [];
    expect(firstModel).toBeDefined();
    if (!firstModel) return;
    expect(onServeModel).toHaveBeenCalledExactlyOnceWith(firstModel);
  });

  it('keeps the stop control, and not the removal, while a model is being unloaded', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        servedModels={[{
          model_id: 'llm/llama/test-model', provider: 'llama_cpp', profile_id: 'default',
          load_state: 'unloading', device_mode: 'cpu', keep_loaded: true,
        }]}
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
        onServeModel={vi.fn()}
        onDeleteModel={vi.fn()}
        renderStopControl={(_model, served) => <span>{served.load_state}</span>}
      />
    );
    expect(screen.getByText('unloading')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^(Run|Try|Delete)/ })).not.toBeInTheDocument();
  });

  it.each(['loaded-first', 'loading-first'] as const)(
    'keeps Loaded actionable and also shows Loading with concurrent instances (%s)',
    (order) => {
      const loaded: NonNullable<React.ComponentProps<typeof LocalModelsList>['servedModels']>[number] = {
        model_id: 'llm/llama/test-model',
        model_alias: 'loaded-instance',
        provider: 'llama_cpp',
        profile_id: 'loaded-profile',
        load_state: 'loaded',
        device_mode: 'cpu',
        keep_loaded: true,
      };
      const loading = {
        ...loaded,
        model_alias: 'loading-instance',
        profile_id: 'loading-profile',
        load_state: 'loading' as const,
      };

      render(
        <LocalModelsList
          modelGroups={modelGroups}
          starredModels={new Set()}
          excludedModels={new Set()}
          onToggleStar={vi.fn()}
          onToggleLink={vi.fn()}
          selectedAppId="llama-cpp"
          servedModels={order === 'loaded-first' ? [loaded, loading] : [loading, loaded]}
          totalModels={1}
          hasFilters={false}
          relatedModelsById={{}}
          expandedRelated={new Set()}
          onToggleRelated={vi.fn()}
          onOpenRelatedUrl={vi.fn()}
          onServeModel={vi.fn()}
        />
      );

      expect(screen.getByText('Loaded')).toBeInTheDocument();
      expect(screen.getByText('Loading')).toBeInTheDocument();
      expect(screen.getByRole('button', { name: /is running/i })).toBeEnabled();
      expect(screen.queryByRole('button', { name: /is loading/i })).not.toBeInTheDocument();
    }
  );

  it('does not render backend compatibility badges on local model rows', () => {
    const firstModel = modelGroups[0]?.models[0];
    if (firstModel === undefined) {
      throw new TypeError('Expected a model fixture');
    }

    render(
      <LocalModelsList
        modelGroups={[
          {
            category: 'llm',
            models: [
              {
                ...firstModel,
                compatibleEngines: ['mlx', 'vllm'],
              } as typeof firstModel,
            ],
          },
        ]}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
      />
    );

    expect(screen.queryByText('MLX')).not.toBeInTheDocument();
    expect(screen.queryByText('vLLM')).not.toBeInTheDocument();
  });

  it('opens the metadata modal from the details action', () => {
    render(
      <LocalModelsList
        modelGroups={modelGroups}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        totalModels={1}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'Details and notes' }));

    expect(screen.getByTestId('metadata-modal')).toHaveTextContent(
      'llm/llama/test-model:Test Model'
    );
  });

  it('renders expanded related models and opens the selected related URL', () => {
    const onOpenRelatedUrl = vi.fn();
    const relatedModelsById: Record<string, RelatedModelsState> = {
      'llm/llama/test-model': {
        status: 'loaded',
        models: [
          {
            repoId: 'org/related-model',
            name: 'Related Model',
            developer: 'org',
            kind: 'text-generation',
            formats: ['gguf'],
            quants: ['Q4_K_M'],
            url: 'https://huggingface.co/org/related-model',
          },
        ],
      },
    };
    const firstModel = modelGroups[0]?.models[0];
    if (firstModel === undefined) {
      throw new TypeError('Expected a model fixture');
    }

    render(
      <LocalModelsList
        modelGroups={[
          {
            category: 'llm',
            models: [
              {
                ...firstModel,
                relatedAvailable: true,
              },
            ],
          },
        ]}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        totalModels={1}
        hasFilters={false}
        relatedModelsById={relatedModelsById}
        expandedRelated={new Set(['llm/llama/test-model'])}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={onOpenRelatedUrl}
      />
    );

    expect(screen.getByText('Related models')).toBeInTheDocument();
    expect(screen.getByText('Related Model')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Open' }));

    expect(onOpenRelatedUrl).toHaveBeenCalledWith(
      'https://huggingface.co/org/related-model'
    );
  });

  it('renders a centered existing-library action when the local library is empty', () => {
    const onChooseExistingLibrary = vi.fn();

    render(
      <LocalModelsList
        modelGroups={[]}
        starredModels={new Set()}
        excludedModels={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        selectedAppId="llama-cpp"
        totalModels={0}
        hasFilters={false}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
        onChooseExistingLibrary={onChooseExistingLibrary}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: /use existing library/i }));

    expect(onChooseExistingLibrary).toHaveBeenCalledTimes(1);
  });
});

describe('LocalModelsList columns', () => {
  it('gives every row the same cells, in one shared grid', () => {
    const base = modelGroups[0]?.models[0];
    expect(base).toBeDefined();
    if (!base) return;
    const groups: ModelCategory[] = [{
      category: 'llm',
      models: [
        { ...base, id: 'llm/a/with-modalities', name: 'With modalities',
          inputModalities: ['text', 'image'], outputModalities: ['text'] },
        { ...base, id: 'llm/a/without', name: 'Without modalities' },
      ],
    }];
    const { container } = render(<LocalModelsList
      modelGroups={groups}
      starredModels={new Set(['llm/a/with-modalities'])} excludedModels={new Set()} selectedAppId={null}
      totalModels={2} hasFilters={false} relatedModelsById={{}} expandedRelated={new Set()}
      onToggleStar={vi.fn()} onToggleLink={vi.fn()} onToggleRelated={vi.fn()} onOpenRelatedUrl={vi.fn()}
    />);

    // Starred and kind groups share one grid, not one each.
    const lists = container.querySelectorAll('.lib-list');
    expect(lists).toHaveLength(1);
    const rows = Array.from(container.querySelectorAll('li.row'));
    expect(rows).toHaveLength(2);
    const cells = rows.map((row) => Array.from(row.children).map((cell) => cell.className.split(' ')[0]));
    // The modalities cell is the row's own grid item whether or not it has a
    // tooltip, so hiding that column hides the same cell in every row.
    expect(cells[0]).toEqual(cells[1]);
    expect(cells[0]?.[6]).toBe('mods');
  });
});
