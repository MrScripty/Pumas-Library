import { render, screen } from '@testing-library/react';
import { Download } from 'lucide-react';
import { describe, expect, it, vi } from 'vitest';
import { TitleBar } from './TitleBar';
import type { HeaderStatusInfo } from '../HeaderStatus';

function renderTitleBar(status: HeaderStatusInfo) {
  render(
    <TitleBar
      query="" onQueryChange={vi.fn()} searchPlaceholder="Search" status={status}
      gatewayUrl={null} onCopy={vi.fn()} downloadCount={1} onShowDownloads={vi.fn()}
      isCheckingLauncherUpdates={false} launcherUpdateAvailable={false} launcherLatestVersion={null}
      onCheckLauncherUpdates={vi.fn()} onDownloadLauncherUpdate={vi.fn()}
      themeLabel="Switch to dark" onToggleTheme={vi.fn()} onMinimize={vi.fn()} onClose={vi.fn()}
    />
  );
}

describe('TitleBar status', () => {
  it('shows the download speed beside the status without announcing each change', () => {
    renderTitleBar({ icon: Download, spinning: false, text: 'Downloading flux', detail: '42% · 18.3 MB/s' });
    // The live region carries the status itself; the changing figures sit
    // beside it, visible and readable, outside the region.
    const status = screen.getByRole('status');
    expect(status).toHaveTextContent(/^Downloading flux$/);
    const detail = screen.getByText('42% · 18.3 MB/s');
    expect(detail).toBeVisible();
    expect(status).not.toContainElement(detail);
    expect(screen.getByTitle('Downloading flux · 42% · 18.3 MB/s')).toBeInTheDocument();
  });

  it('shows the status alone when there are no figures', () => {
    renderTitleBar({ icon: Download, spinning: false, text: 'Downloading flux' });
    expect(screen.getByRole('status')).toHaveTextContent(/^Downloading flux$/);
    expect(screen.queryByText(/\/s/)).not.toBeInTheDocument();
    expect(screen.getByTitle('Downloading flux')).toBeInTheDocument();
  });
});
