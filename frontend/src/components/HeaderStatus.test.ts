import { describe, expect, it } from 'vitest';
import { getHeaderStatusInfo } from './HeaderStatus';
import type { ActiveModelDownload } from '../hooks/useActiveModelDownload';
import type { InstallationProgress } from '../types/versions';

const active: ActiveModelDownload = {
  downloadId: 'dl-1',
  repoId: 'org/flux',
  status: 'downloading',
  progress: 0,
  downloadedBytes: 3.83 * 1024 ** 3,
  totalBytes: null,
  speed: 183 * 1024,
  etaSeconds: null,
};

const header = (download: Partial<ActiveModelDownload>, count = 1) =>
  getHeaderStatusInfo({
    networkAvailable: true,
    modelLibraryLoaded: true,
    activeModelDownload: { ...active, ...download },
    activeModelDownloadCount: count,
  });

describe('getHeaderStatusInfo', () => {
  it('reports the bytes downloaded, not 0%, while the total is unknown', () => {
    const status = header({ totalBytes: null });
    expect(status.text).toBe('Downloading flux');
    expect(status.detail).toBe('3.83 GB downloaded · 183.0 KB/s');
  });

  it('names one download with a known total, its percentage and its speed', () => {
    const status = header({ totalBytes: 100, progress: 0.42, speed: 18.3 * 1024 ** 2 });
    expect(status.text).toBe('Downloading flux');
    expect(status.detail).toBe('42% · 18.3 MB/s');
  });

  it('names the download as the Library row does when it recorded a name', () => {
    const status = header({ modelName: 'FLUX.3 [dev]', totalBytes: 100, progress: 0.42 });
    expect(status.text).toBe('Downloading FLUX.3 [dev]');
  });

  it('shows no speed before the backend has measured one', () => {
    for (const speed of [null, 0]) {
      const status = header({ totalBytes: 100, progress: 0.42, speed });
      expect(status.text).toBe('Downloading flux');
      expect(status.detail).toBe('42%');
    }
  });

  it('counts several downloads with their summed speed, and no bytes', () => {
    const status = header({ totalBytes: null, speed: 20 * 1024 ** 2 }, 2);
    expect(status.text).toBe('Downloading 2 models');
    expect(status.detail).toBe('20.0 MB/s');
    expect(header({ totalBytes: null, speed: null }, 2).detail).toBeUndefined();
  });

  const installationProgress: InstallationProgress = {
    tag: 'v1.1.1+cuda-13', started_at: '2026-12-10T10:00:00Z', stage: 'download',
    stage_progress: 40, overall_progress: 20, current_item: null, download_active: true,
    download_speed: 2 * 1024 ** 2, eta_seconds: 30, total_size: 200_000_000,
    downloaded_bytes: 50_000_000, dependency_count: null, completed_dependencies: 0,
    completed_items: [], error: null,
  };

  it('keeps the summed speed of a model download and a runtime install out of the announced text', () => {
    const status = getHeaderStatusInfo({
      appId: 'llama-cpp',
      installingTag: 'v1.1.1+cuda-13',
      installationProgress,
      networkAvailable: true,
      modelLibraryLoaded: true,
      activeModelDownload: { ...active, totalBytes: 100, progress: 0.42, speed: 18 * 1024 ** 2 },
      activeModelDownloadCount: 1,
    });
    expect(status.text).toBe('Downloading 1 model & 1 runtime');
    expect(status.detail).toBe('20.0 MB/s');
  });

  it('keeps a Torch install rate beside a queued model download out of the announced text', () => {
    const status = getHeaderStatusInfo({
      appId: 'torch',
      installingTag: '2.11.0',
      installationProgress: { ...installationProgress, stage: 'dependencies' },
      networkAvailable: true,
      modelLibraryLoaded: true,
      activeModelDownload: { ...active, status: 'queued', speed: null },
      activeModelDownloadCount: 1,
    });
    expect(status.text).toMatch(/^Queued model download · flux · Torch runtime: /);
    expect(status.text).not.toMatch(/\/s/);
    expect(status.detail).toBe('Torch download 2.0 MB/s');
  });

  it('keeps the pausing wording and shows no figures', () => {
    const status = header({ totalBytes: 100, progress: 0.42, status: 'pausing' });
    expect(status.text).toBe('Pausing model download · flux');
    expect(status.detail).toBeUndefined();
  });
});
