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
      activeModelDownloadCount: 1,
    });
    expect(status.text).toBe('Downloading 1 model at 183.0 KB/s · 3.83 GB downloaded');
  });

  it('reports no bytes for several downloads or a known total', () => {
    for (const [count, totalBytes] of [[2, null], [1, 4096]] as const) {
      const status = getHeaderStatusInfo({
        networkAvailable: true,
        modelLibraryLoaded: true,
        activeModelDownload: { ...active, totalBytes },
        activeModelDownloadCount: count,
      });
      expect(status.text).not.toContain('downloaded');
    }
  });

});
