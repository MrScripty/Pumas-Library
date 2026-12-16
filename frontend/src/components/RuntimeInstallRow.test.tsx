import { fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { InstallationProgress } from '../types/versions';
import { LocalModelsList } from './LocalModelsList';
import { runtimeInstallStatus, type RuntimeInstallView } from './RuntimeInstallRow';
import { selectHeaderInstall, getHeaderStatusInfo } from './HeaderStatus';

const downloading: InstallationProgress = {
  tag: 'v1.1.1+cuda-13',
  started_at: '2026-12-10T10:00:00Z',
  stage: 'download',
  stage_progress: 40,
  overall_progress: 20,
  current_item: null,
  download_active: true,
  download_speed: 2_000_000,
  eta_seconds: 30,
  total_size: 200_000_000,
  downloaded_bytes: 50_000_000,
  dependency_count: null,
  completed_dependencies: 0,
  completed_items: [],
  error: null,
};

const install: RuntimeInstallView = {
  appId: 'llama-cpp',
  tag: 'v1.1.1+cuda-13',
  progress: downloading,
  name: 'llama.cpp',
  provider: 'llama_cpp',
};

function renderDownloads(runtimeInstalls: readonly RuntimeInstallView[], onOpen = vi.fn()) {
  render(
    <LocalModelsList
      modelGroups={[]}
      filter="downloads"
      starredModels={new Set()}
      excludedModels={new Set()}
      selectedAppId={null}
      totalModels={0}
      hasFilters={true}
      relatedModelsById={{}}
      expandedRelated={new Set()}
      onToggleStar={vi.fn()}
      onToggleLink={vi.fn()}
      onToggleRelated={vi.fn()}
      onOpenRelatedUrl={vi.fn()}
      runtimeInstalls={runtimeInstalls}
      onOpenRuntimeInstall={onOpen}
    />
  );
  return onOpen;
}

describe('runtimeInstallStatus', () => {
  it('says how far a download with a known size is, with the whole install on the bar', () => {
    expect(runtimeInstallStatus('llama-cpp', downloading)).toEqual({
      percent: 20,
      text: '25%',
      label: 'Downloading, 25% of the download; 20% overall',
    });
  });

  it('never moves the bar back between stages', () => {
    const extracting = runtimeInstallStatus('llama-cpp', { ...downloading, stage: 'extract', overall_progress: 55 });
    expect(runtimeInstallStatus('llama-cpp', downloading).percent).toBeLessThanOrEqual(extracting.percent ?? 0);
  });

  it('says how much arrived while the size is unknown', () => {
    const status = runtimeInstallStatus('llama-cpp', { ...downloading, total_size: null });
    expect(status.percent).toBe(20);
    expect(status.label).toMatch(/^Downloading · /);
  });

  it('names the phase after the download and before the first step', () => {
    expect(runtimeInstallStatus('onnx-runtime', null)).toMatchObject({ percent: null, text: 'Starting' });
    expect(runtimeInstallStatus('onnx-runtime', {
      ...downloading,
      stage: 'extract',
      overall_progress: 0,
      current_item: null,
    })).toMatchObject({ percent: null, text: 'Extracting' });
  });
});

describe('runtime installs in the Downloads list', () => {
  it('lists each install with its progress and opens it', () => {
    const onOpen = renderDownloads([install]);
    const group = screen.getByRole('region', { name: /Runtimes/ });
    expect(within(group).getByText('llama.cpp v1.1.1+cuda-13')).toBeVisible();
    expect(within(group).getByRole('progressbar', { name: 'llama.cpp v1.1.1+cuda-13 install' }))
      .toHaveAttribute('aria-valuenow', '20');
    expect(within(group).getAllByRole('button')).toHaveLength(1);
    fireEvent.click(within(group).getByRole('button', { name: 'Open the progress of llama.cpp v1.1.1+cuda-13' }));
    expect(onOpen).toHaveBeenCalledWith('llama-cpp');
    expect(screen.queryByText('No downloads in progress.')).not.toBeInTheDocument();
  });

  it('says a cancelled or failing install is stopping while it unwinds', () => {
    expect(runtimeInstallStatus('llama-cpp', { ...downloading, error: 'Installation cancelled by user' }))
      .toEqual({ percent: null, text: 'Stopping', label: 'Stopping: Installation cancelled by user' });
  });

  it('marks rows the list could not refresh', () => {
    render(
      <LocalModelsList
        modelGroups={[]}
        filter="downloads"
        starredModels={new Set()}
        excludedModels={new Set()}
        selectedAppId={null}
        totalModels={0}
        hasFilters={true}
        relatedModelsById={{}}
        expandedRelated={new Set()}
        onToggleStar={vi.fn()}
        onToggleLink={vi.fn()}
        onToggleRelated={vi.fn()}
        onOpenRelatedUrl={vi.fn()}
        runtimeInstalls={[install]}
        runtimeInstallsError="backend restarting"
      />
    );
    expect(screen.getByText('Runtime install · not refreshed: backend restarting')).toBeVisible();
  });

  it('offers no open control when no engine opens the install', () => {
    renderDownloads([{ ...install, provider: null }]);
    const group = screen.getByRole('region', { name: /Runtimes/ });
    expect(within(group).queryByRole('button')).not.toBeInTheDocument();
  });

  it('says nothing downloads only when no runtime installs either', () => {
    renderDownloads([]);
    expect(screen.getByText('No downloads in progress.')).toBeVisible();
    expect(screen.queryByRole('region', { name: /Runtimes/ })).not.toBeInTheDocument();
  });
});

describe('selectHeaderInstall', () => {
  const idle = { appId: 'torch', installingTag: null, installationProgress: null };

  it('describes a listed install when the open engine has none', () => {
    const selected = selectHeaderInstall(idle, [install]);
    expect(selected).toEqual({ appId: 'llama-cpp', installingTag: 'v1.1.1+cuda-13', installationProgress: downloading });
    const status = getHeaderStatusInfo({
      ...selected,
      activeModelDownloadCount: 0,
      networkAvailable: true,
      modelLibraryLoaded: true,
    });
    expect(status.text).toMatch(/^Downloading 1 runtime/);
  });

  it('counts every listed runtime install in the text', () => {
    const selected = selectHeaderInstall({ appId: 'torch', installingTag: null, installationProgress: null }, [install]);
    const status = getHeaderStatusInfo({
      ...selected,
      activeModelDownloadCount: 0,
      networkAvailable: true,
      modelLibraryLoaded: true,
      runtimeInstallCount: 2,
    });
    expect(status.text).toMatch(/^Downloading 2 runtimes/);
  });

  it('keeps the open engine install while it runs', () => {
    const own = { appId: 'torch', installingTag: '2.11.0', installationProgress: null };
    expect(selectHeaderInstall(own, [install])).toBe(own);
    expect(selectHeaderInstall(idle, [])).toBe(idle);
  });
});
