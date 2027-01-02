import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ProgressDetailsView } from './ProgressDetailsView';
import type { InstallationProgress } from '../hooks/useVersions';

const dependencyProgress: InstallationProgress = {
  tag: 'v1.2.3',
  started_at: '2026-04-12T00:00:00Z',
  stage: 'dependencies',
  stage_progress: 45,
  overall_progress: 70,
  current_item: 'torch',
  download_speed: 1024 * 1024,
  eta_seconds: 45,
  total_size: 10 * 1024 * 1024,
  downloaded_bytes: 5 * 1024 * 1024,
  dependency_count: 4,
  completed_dependencies: 2,
  completed_items: [
    {
      name: 'wheel.whl',
      type: 'dependency',
      size: 2048,
      completed_at: '2026-04-12T00:02:00Z',
    },
  ],
  error: 'Dependency install failed',
  log_path: '/tmp/install.log',
};

describe('ProgressDetailsView', () => {
  it('shows Torch package resolution as indeterminate without a false completion percentage', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{ ...dependencyProgress, tag: 'v2.14.0', stage: 'resolving', stage_progress: 0, overall_progress: 0, current_item: 'Preparing managed Python and resolving Torch packages', error: null }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);
    expect(screen.getByText('Preparing Torch Packages')).toBeInTheDocument();
    expect(screen.getByText('Preparing managed Python and resolving Torch packages')).toBeInTheDocument();
    expect(screen.queryByText('0%')).not.toBeInTheDocument();
    expect(screen.getByRole('progressbar', { name: 'Overall installation progress' })).not.toHaveAttribute('aria-valuenow');
    expect(screen.getByRole('progressbar', { name: 'Preparing Torch Packages progress' })).not.toHaveAttribute('aria-valuenow');
  });

  it('shows how far a Torch install is while its current step cannot be measured', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{ ...dependencyProgress, tag: 'v2.14.0', stage: 'setup', stage_progress: 0, overall_progress: 95, current_item: 'Checking installed Torch', error: null }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);
    expect(screen.getByText('Checking installed Torch')).toBeInTheDocument();
    expect(screen.getByText('95%')).toBeInTheDocument();
    expect(screen.queryByText('0%')).not.toBeInTheDocument();
    expect(screen.getByRole('progressbar', { name: 'Overall installation progress' })).toHaveAttribute('aria-valuenow', '95');
    expect(screen.getByRole('progressbar', { name: 'Final Setup progress' })).not.toHaveAttribute('aria-valuenow');
  });

  it('shows the downloaded share, the total size and the time left of the Torch wheels', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{
        ...dependencyProgress,
        tag: 'v2.14.0',
        stage: 'dependencies',
        stage_progress: 41.9,
        overall_progress: 48.86,
        current_item: 'Downloading 111 verified Torch dependency wheels',
        download_active: true,
        download_speed: 2 * 1024 * 1024,
        downloaded_bytes: 1536 * 1024 * 1024,
        total_size: 3 * 1024 * 1024 * 1024,
        eta_seconds: 768,
        error: null,
      }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);
    expect(screen.getByText('48%')).toBeInTheDocument();
    expect(screen.getByText('41%')).toBeInTheDocument();
    expect(screen.getByText('2.0 MB/s')).toBeInTheDocument();
    expect(screen.getByText('1.50 GB of 3.00 GB · 12m 48s left')).toBeInTheDocument();
  });

  it('does not call an unmeasured step of another runtime 0 %', () => {
    render(<ProgressDetailsView
      appId="vllm"
      progress={{ ...dependencyProgress, stage_progress: 0, overall_progress: 75, current_item: 'Installing vLLM', error: null }}
      installingVersion="v1.2.3" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);
    expect(screen.getByText('75%')).toBeInTheDocument();
    expect(screen.getByText('In progress')).toBeInTheDocument();
    expect(screen.queryByText('0%')).not.toBeInTheDocument();
  });

  it('says that the total is unknown before the other Torch wheels are chosen', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{
        ...dependencyProgress,
        tag: 'v2.14.0',
        stage_progress: 30,
        overall_progress: 9.6,
        download_active: true,
        downloaded_bytes: 300 * 1024 * 1024,
        total_size: null,
        eta_seconds: null,
        error: null,
      }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);
    expect(screen.getByText('9%')).toBeInTheDocument();
    expect(screen.getByText('300.0 MB downloaded · total size unknown')).toBeInTheDocument();
  });

  it('shows measured Torch setup progress when the stage reports real movement', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{ ...dependencyProgress, tag: 'v2.14.0', stage: 'setup', stage_progress: 40, overall_progress: 95, current_item: 'Qualifying runtime', error: null }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);
    expect(screen.getByRole('progressbar', { name: 'Overall installation progress' })).toHaveAttribute('aria-valuenow', '95');
    expect(screen.getByRole('progressbar', { name: 'Final Setup progress' })).toHaveAttribute('aria-valuenow', '40');
  });

  it('shows measured network speed and copies the active wheel source', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    try {
      const { rerender } = render(<ProgressDetailsView
        appId="torch"
        progress={{
          ...dependencyProgress,
          tag: 'v2.14.0',
          stage: 'setup',
          download_speed: 12 * 1024 * 1024,
          download_source_url: 'https://download.pytorch.org/whl/cu134/torch-2.14.0.whl',
          download_active: true,
          error: null,
        }}
        installingVersion="v2.14.0" showCompletedItems={false}
        onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
      />);

      expect(screen.getByText('Network download')).toBeInTheDocument();
      expect(screen.getByText('12.0 MB/s')).toBeInTheDocument();
      expect(screen.getByText('Latest file source')).toBeInTheDocument();
      expect(screen.getByText('https://download.pytorch.org/whl/cu134/torch-2.14.0.whl')).toBeInTheDocument();
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: 'Copy file source' }));
        await Promise.resolve();
      });
      expect(writeText).toHaveBeenCalledWith('https://download.pytorch.org/whl/cu134/torch-2.14.0.whl');
      expect(screen.getByText('Copied')).toBeInTheDocument();

      rerender(<ProgressDetailsView
        progress={{
          ...dependencyProgress,
          tag: 'v2.14.0',
          stage: 'setup',
          download_speed: null,
          download_active: false,
          download_source_url: 'https://download.pytorch.org/whl/cu134/torch-2.14.0.whl',
          error: null,
        }}
        installingVersion="v2.14.0" showCompletedItems={false}
        onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
      />);
      expect(screen.getByText('No package transfer active')).toBeInTheDocument();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('keeps the network rate visible while an active transfer awaits its first sample', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{
        ...dependencyProgress,
        tag: 'v2.14.0',
        stage: 'dependencies',
        download_speed: null,
        download_active: true,
        download_source_url: null,
        error: null,
      }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);

    expect(screen.getByText('Network download')).toBeInTheDocument();
    expect(screen.getByText('Measuring speed…')).toBeInTheDocument();
  });

  it('explains that package resolution has not started an artifact transfer yet', () => {
    render(<ProgressDetailsView
      appId="torch"
      progress={{
        ...dependencyProgress,
        tag: 'v2.14.0',
        stage: 'resolving',
        current_item: 'Preparing Torch packages',
        download_speed: null,
        download_active: false,
        download_source_url: null,
        completed_at: undefined,
        error: null,
      }}
      installingVersion="v2.14.0" showCompletedItems={false}
      onToggleCompletedItems={vi.fn()} onBackToList={vi.fn()} onOpenLogPath={vi.fn()}
    />);

    expect(screen.getByText('Network download')).toBeInTheDocument();
    expect(screen.getByText('Waiting for package transfer…')).toBeInTheDocument();
  });

  it('renders dependency progress details and routes detail actions', () => {
    const onBackToList = vi.fn();
    const onToggleCompletedItems = vi.fn();
    const onOpenLogPath = vi.fn();

    render(
      <ProgressDetailsView
        progress={dependencyProgress}
        installingVersion="v1.2.3"
        showCompletedItems={true}
        onToggleCompletedItems={onToggleCompletedItems}
        onBackToList={onBackToList}
        onOpenLogPath={onOpenLogPath}
      />
    );

    expect(screen.getByText('Installing v1.2.3')).toBeInTheDocument();
    expect(screen.getByText('Overall Progress')).toBeInTheDocument();
    expect(screen.getByText('Installing Dependencies')).toBeInTheDocument();
    expect(screen.getByText('2 / 4')).toBeInTheDocument();
    expect(screen.getByText('wheel.whl')).toBeInTheDocument();
    expect(screen.getByText('Dependency install failed')).toBeInTheDocument();
    expect(screen.getByRole('progressbar', { name: 'Overall installation progress' })).toHaveAttribute(
      'aria-valuenow',
      '70'
    );
    expect(screen.getByRole('progressbar', { name: 'Installing Dependencies progress' })).toHaveAttribute(
      'aria-valuenow',
      '45'
    );
    expect(screen.getByRole('alert')).toHaveTextContent('Installation Failed');

    fireEvent.click(screen.getByRole('button', { name: 'Back' }));
    fireEvent.click(screen.getByText('Completed Items (1)'));
    fireEvent.click(screen.getByRole('button', { name: /open log/i }));

    expect(onBackToList).toHaveBeenCalledTimes(1);
    expect(onToggleCompletedItems).toHaveBeenCalledTimes(1);
    expect(onOpenLogPath).toHaveBeenCalledWith('/tmp/install.log');
  });

  it('renders cancellation and success summaries for completed installs', () => {
    const { rerender } = render(
      <ProgressDetailsView
        progress={{
          ...dependencyProgress,
          error: 'User cancelled installation',
          log_path: null,
        }}
        installingVersion="v1.2.3"
        showCompletedItems={false}
        onToggleCompletedItems={vi.fn()}
        onBackToList={vi.fn()}
        onOpenLogPath={vi.fn()}
      />
    );

    expect(screen.getByText('Installation Cancelled')).toBeInTheDocument();
    expect(
      screen.getByText('The installation was stopped and incomplete files have been removed')
    ).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveAttribute('aria-live', 'polite');
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();

    rerender(
      <ProgressDetailsView
        progress={{
          ...dependencyProgress,
          error: null,
          completed_at: '2026-04-12T00:05:00Z',
          success: true,
        }}
        installingVersion="v1.2.3"
        showCompletedItems={false}
        onToggleCompletedItems={vi.fn()}
        onBackToList={vi.fn()}
        onOpenLogPath={vi.fn()}
      />
    );

    expect(screen.getByText('Installation Complete!')).toBeInTheDocument();
    expect(screen.getByText('v1.2.3 has been successfully installed')).toBeInTheDocument();
    const successStatus = screen.getByRole('status');
    expect(successStatus).toHaveAttribute('aria-live', 'polite');
    expect(screen.getAllByRole('status')).toHaveLength(1);

    rerender(
      <ProgressDetailsView
        progress={{
          ...dependencyProgress,
          error: null,
          completed_at: '2026-04-12T00:05:00Z',
          success: true,
        }}
        installingVersion="v1.2.3"
        showCompletedItems={false}
        onToggleCompletedItems={vi.fn()}
        onBackToList={vi.fn()}
        onOpenLogPath={vi.fn()}
      />
    );

    expect(screen.getByRole('status')).toBe(successStatus);
    expect(screen.getAllByRole('status')).toHaveLength(1);
  });
});
