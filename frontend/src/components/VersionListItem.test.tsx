import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { VersionListItem } from './VersionListItem';
import type { InstallationProgress, VersionRelease } from '../hooks/useVersions';

const release: VersionRelease = {
  tagName: 'v1.2.3',
  name: 'Version 1.2.3',
  publishedAt: '2026-04-12T00:00:00Z',
  prerelease: true,
  htmlUrl: 'https://github.com/example/app/releases/tag/v1.2.3',
  totalSize: 1024 ** 3,
};

const dependencyProgress: InstallationProgress = {
  tag: 'v1.2.3',
  started_at: '2026-04-12T00:00:00Z',
  stage: 'dependencies',
  stage_progress: 60,
  overall_progress: 75,
  current_item: 'torch',
  download_speed: 1024,
  eta_seconds: 30,
  total_size: 4096,
  downloaded_bytes: 2048,
  dependency_count: 4,
  completed_dependencies: 2,
  completed_items: [],
  error: null,
};

const downloadProgress: InstallationProgress = {
  ...dependencyProgress,
  stage: 'download',
  stage_progress: 50,
  overall_progress: 8,
  current_item: 'llama-b1-bin-ubuntu-x64.tar.gz',
  downloaded_bytes: 512,
  total_size: 1024,
  dependency_count: null,
  completed_dependencies: 0,
};

function getClosestButton(label: string): HTMLButtonElement {
  const button = screen.getByText(label).closest('button');
  if (!(button instanceof HTMLButtonElement)) {
    throw new TypeError(`Expected ${label} to have a button ancestor`);
  }

  return button;
}

function renderVersionListItem(overrides: Partial<React.ComponentProps<typeof VersionListItem>> = {}) {
  const props: React.ComponentProps<typeof VersionListItem> = {
    release,
    isInstalled: false,
    isInstalling: false,
    progress: null,
    hasError: false,
    errorMessage: null,
    isHovered: false,
    isCancelHovered: false,
    installNetworkStatus: 'idle',
    failedLogPath: null,
    onInstall: vi.fn(),
    onRemove: vi.fn(),
    onCancel: vi.fn(),
    onOpenUrl: vi.fn(),
    onOpenLogPath: vi.fn(),
    onHoverStart: vi.fn(),
    onHoverEnd: vi.fn(),
    onCancelMouseEnter: vi.fn(),
    onCancelMouseLeave: vi.fn(),
    ...overrides,
  };

  return {
    ...render(<VersionListItem {...props} />),
    props,
  };
}

describe('VersionListItem', () => {
  it('renders installable releases and routes release-link, hover, and install actions', () => {
    const { props, container } = renderVersionListItem();

    expect(screen.getByText('1.2.3')).toBeInTheDocument();
    expect(screen.getByText('Pre')).toBeInTheDocument();
    expect(screen.getByText('1.00 GB')).toBeInTheDocument();
    const installAction = screen.getByRole('button', { name: 'Install version' });
    expect(installAction).toHaveTextContent('Install');
    expect(installAction).toHaveClass('hover:bg-[hsl(var(--surface-interactive-hover))]', 'active:scale-[0.97]', 'focus-visible:outline-2');

    fireEvent.pointerEnter(container.firstChild as Element);
    fireEvent.pointerLeave(container.firstChild as Element);
    fireEvent.click(screen.getByRole('button', { name: 'Release notes' }));
    fireEvent.click(getClosestButton('1.00 GB'));

    expect(props.onHoverStart).toHaveBeenCalledTimes(1);
    expect(props.onHoverEnd).toHaveBeenCalledTimes(1);
    expect(props.onOpenUrl).toHaveBeenCalledWith(
      'https://github.com/example/app/releases/tag/v1.2.3'
    );
    expect(props.onInstall).toHaveBeenCalledTimes(1);
  });

  it('uses the runtime variant name for synthetic llama.cpp asset tags', () => {
    renderVersionListItem({
      release: {
        ...release,
        tagName: 'b9082+vulkan',
        name: 'b9082 (Vulkan)',
        archiveSize: 32 * 1024 ** 2,
        totalSize: null,
      },
    });

    expect(screen.getByText('b9082 (Vulkan)')).toBeInTheDocument();
    expect(screen.getByText('0.03 GB')).toBeInTheDocument();
  });

  it('renders uninstall and error states for hovered installed releases', () => {
    const { props } = renderVersionListItem({
      isInstalled: true,
      isHovered: true,
      hasError: true,
      errorMessage: 'Install failed',
      failedLogPath: '/tmp/install.log',
    });

    expect(screen.getByText('Uninstall')).toBeInTheDocument();
    expect(screen.getByText('Install failed')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'View log' }));
    fireEvent.click(getClosestButton('Uninstall'));

    expect(props.onOpenLogPath).toHaveBeenCalledWith('/tmp/install.log');
    expect(props.onRemove).toHaveBeenCalledTimes(1);
  });

  it('announces Uninstall on keyboard focus and removes the installed version with Enter or Space', async () => {
    const user = userEvent.setup();
    const { props } = renderVersionListItem({ isInstalled: true });
    expect(screen.getByRole('button', { name: 'Ready' })).toBeInTheDocument();
    await user.tab();
    await user.tab();
    const uninstall = screen.getByRole('button', { name: 'Uninstall version' });
    expect(uninstall).toHaveTextContent('Uninstall');
    expect(uninstall).toHaveClass('border-[hsl(var(--accent-error))]');
    await user.keyboard('{Enter}');
    await user.keyboard(' ');
    expect(props.onRemove).toHaveBeenCalledTimes(2);
    expect(screen.getByRole('button', { name: 'Uninstall version' })).toBeInTheDocument();

    await user.tab();
    expect(screen.getByRole('button', { name: 'Ready' })).toBeInTheDocument();
  });

  it('renders installing dependency progress and cancel affordances', () => {
    const { props, rerender } = renderVersionListItem({
      isInstalling: true,
      progress: dependencyProgress,
      installNetworkStatus: 'downloading',
    });

    expect(screen.getByText('2/4')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel current version installation' })).toBeInTheDocument();

    const progressButton = getClosestButton('2/4');
    fireEvent.pointerEnter(progressButton);
    fireEvent.pointerLeave(progressButton);
    fireEvent.click(progressButton);

    expect(props.onCancelMouseEnter).toHaveBeenCalledTimes(1);
    expect(props.onCancelMouseLeave).toHaveBeenCalledTimes(1);
    expect(props.onCancel).toHaveBeenCalledTimes(1);

    rerender(
      <VersionListItem
        {...props}
        isInstalling={true}
        progress={dependencyProgress}
        isCancelHovered={true}
      />
    );

    expect(screen.getByText('Cancel')).toBeInTheDocument();
  });

  it('shows download percent while an install archive is downloading', () => {
    renderVersionListItem({
      isInstalling: true,
      progress: downloadProgress,
      installNetworkStatus: 'downloading',
    });

    expect(screen.getByText('50%')).toBeInTheDocument();
  });

  it('shows the Torch step and overall ring, and keeps the row cancel action', () => {
    const { props, rerender } = renderVersionListItem({
      appId: 'torch', isInstalling: true,
      progress: { ...dependencyProgress, stage: 'resolving', stage_progress: 0, overall_progress: 0, current_item: 'Preparing managed Python', error: null },
    });
    const button = getClosestButton('Preparing managed Python');
    expect(button.querySelector('.download-progress-ring.is-waiting')).toBeInTheDocument();
    fireEvent.click(button);
    expect(props.onCancel).toHaveBeenCalledOnce();

    rerender(<VersionListItem {...props} progress={{
      ...dependencyProgress, stage_progress: 0, overall_progress: 75, dependency_count: null,
      downloaded_bytes: 4096, total_size: 4096, current_item: 'Installing locked Torch wheels', error: null,
    }} />);
    expect(document.querySelector('.download-progress-ring.is-waiting')).not.toBeInTheDocument();
    // Three quarters of the whole install, not the finished download.
    expect(screen.getByText('75% · Installing locked Torch wheels')).toBeInTheDocument();
  });

  it('shows Torch evidence only for a version with a verified record and no qualification label', () => {
    const record = {
      tag: 'v1.2.3', build: 'cu130', python: 'python3.12', extras: [],
      verifiedOn: '2026-09-23', scope: 'CUDA execution; no model loaded',
    };
    const { props, rerender } = renderVersionListItem({ appId: 'torch' });
    // A release with no verified record shows nothing in place of a label.
    expect(screen.queryByText(/Unverified release/)).not.toBeInTheDocument();
    expect(screen.queryByText(/Tested as working/)).not.toBeInTheDocument();

    rerender(<VersionListItem {...props} torchVerified={[{
      ...record, adapters: [], sourceCommit: '5d373bf8', packages: [],
    }]} />);
    expect(screen.getByText(/Tested as working: cu130 · python3.12 · general \(2026-09-23\)/)).toBeInTheDocument();

    const installed = {
      tag: 'v1.2.3', build: 'cu130', python: 'python3.12', adapter: 'none', extras: [],
      qualification: 'qualified' as const, capabilities: [],
    };
    rerender(<VersionListItem {...props} isInstalled torchInstalledConfig={installed} />);
    expect(screen.getByText('Installed cu130 · python3.12 · general · capabilities unchecked')).toBeInTheDocument();
    expect(screen.queryByText(/Matches the combination/)).not.toBeInTheDocument();

    rerender(<VersionListItem {...props} isInstalled torchInstalledConfig={{ ...installed, evidence: record }} />);
    expect(screen.getByText('Matches the combination tested as working on 2026-09-23')).toBeInTheDocument();
    expect(screen.queryByText(/qualified|unverified/i)).not.toBeInTheDocument();
  });

  it('labels a measured non-download phase instead of calling it a download', () => {
    const { container } = renderVersionListItem({
      isInstalling: true,
      progress: { ...dependencyProgress, stage: 'extract', stage_progress: 40, overall_progress: 35, current_item: 'Unpacking runtime' },
    });
    expect(screen.getByText('Unpacking runtime')).toBeInTheDocument();
    expect(screen.queryByText('Downloading...')).not.toBeInTheDocument();
    expect(container.querySelector('.download-progress-ring.is-waiting')).not.toBeInTheDocument();
  });

  it('shows the backend reason and offers no install for an unavailable build', () => {
    const reason =
      'ONNX Runtime 1.31.1 has no published CUDA 12 package metadata. Builds that install instead: v1.29.0+cuda12 installs';
    const { props } = renderVersionListItem({
      release: { ...release, tagName: 'v1.31.1+cuda12', installAvailability: 'unavailable', unavailableReason: reason },
    });

    expect(screen.getByText(reason)).toBeInTheDocument();
    const unavailable = screen.getByRole('button', { name: `Unavailable: ${reason}` });
    expect(unavailable).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Install version' })).not.toBeInTheDocument();
    fireEvent.click(unavailable);
    expect(props.onInstall).not.toHaveBeenCalled();
  });

  it('shows checking in place of install while the backend checks the build', () => {
    const { props } = renderVersionListItem({
      release: { ...release, tagName: 'v1.31.1+cuda12', installAvailability: 'checking' },
    });
    const checking = screen.getByRole('button', { name: 'Checking whether this version can be installed' });
    expect(checking).toBeDisabled();
    expect(checking).toHaveTextContent('Checking…');
    expect(screen.queryByRole('button', { name: 'Install version' })).not.toBeInTheDocument();
    fireEvent.click(checking);
    expect(props.onInstall).not.toHaveBeenCalled();
  });

  it('keeps install enabled when the backend could not tell', () => {
    const { props } = renderVersionListItem({
      release: { ...release, tagName: 'v1.31.1+cuda12', installAvailability: 'unknown' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Install version' }));
    expect(props.onInstall).toHaveBeenCalledTimes(1);
  });
});
