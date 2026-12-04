import { describe, expect, it } from 'vitest';
import { getHeaderStatusInfo } from './HeaderStatus';

const active = {
  downloadId: 'dl-1',
  repoId: 'org/flux',
  status: 'downloading' as const,
  progress: 0,
  downloadedBytes: 3.83 * 1024 ** 3,
  speed: 183 * 1024,
  etaSeconds: null,
};

describe('getHeaderStatusInfo', () => {
  it('reports the bytes downloaded, not 0%, while the total is unknown', () => {
    const status = getHeaderStatusInfo({
      networkAvailable: true,
      modelLibraryLoaded: true,
      activeModelDownload: { ...active, totalBytes: null },
      activeModelDownloadCount: 0,
    });
    expect(status.text).toBe('Downloading flux at 183.0 KB/s · 3.83 GB downloaded');
  });

  it('reports the percentage once the total is known', () => {
    const status = getHeaderStatusInfo({
      networkAvailable: true,
      modelLibraryLoaded: true,
      activeModelDownload: {
        ...active,
        progress: 0.5,
        downloadedBytes: 2048,
        totalBytes: 4096,
      },
      activeModelDownloadCount: 0,
    });
    expect(status.text).toContain('· 50%');
  });
});
