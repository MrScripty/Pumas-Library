import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { VersionRepairNotices } from './VersionRepairNotices';

const { mockGetVersionRepair, mockRepairVersion, mockGetInstallationProgress } = vi.hoisted(() => ({
  mockGetVersionRepair: vi.fn(),
  mockRepairVersion: vi.fn(),
  mockGetInstallationProgress: vi.fn(),
}));

vi.mock('../../api/adapter', () => ({
  isAPIAvailable: () => true,
  api: {
    get_version_repair: mockGetVersionRepair,
    repair_version: mockRepairVersion,
    get_installation_progress: mockGetInstallationProgress,
  },
}));

const plan = {
  tag: 'b12099+cuda-12',
  reason: 'This CUDA build was installed without its own CUDA libraries.',
  download_bytes: 680 * 1024 * 1024,
  packages: [],
};

function progress(success: boolean | null, error: string | null = null) {
  return {
    tag: 'b12099+cuda-12',
    success,
    error,
    downloadedBytes: 1024 * 1024,
  };
}

describe('VersionRepairNotices', () => {
  beforeEach(() => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    mockGetVersionRepair.mockImplementation((tag: string) =>
      Promise.resolve({ success: true, repair: tag === 'b12099+cuda-12' ? plan : null })
    );
    // Nothing is running when the view opens.
    mockGetInstallationProgress.mockResolvedValueOnce(null);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.clearAllMocks();
  });

  it('offers the repair the backend reports, with its download size, and runs it', async () => {
    const onRepaired = vi.fn();
    mockRepairVersion.mockResolvedValue({ success: true, message: 'Repair of b12099+cuda-12 started' });
    mockGetInstallationProgress.mockResolvedValueOnce(progress(null)).mockResolvedValueOnce(progress(true));

    render(
      <VersionRepairNotices
        appId="llama-cpp"
        installedVersions={['b12099+cuda-12', 'b12969+cuda-12']}
        onRepaired={onRepaired}
      />
    );

    const button = await screen.findByRole('button', { name: /Repair \(680 MiB\)/ });
    expect(screen.getByText('b12099+cuda-12 needs a repair')).toBeInTheDocument();
    expect(screen.queryByText(/b12969\+cuda-12 needs a repair/)).not.toBeInTheDocument();
    expect(mockGetVersionRepair).toHaveBeenCalledWith('b12969+cuda-12', 'llama-cpp');

    // Once repaired, the backend no longer reports a repair.
    mockGetVersionRepair.mockResolvedValue({ success: true, repair: null });
    fireEvent.click(button);
    await waitFor(() => expect(mockRepairVersion).toHaveBeenCalledWith('b12099+cuda-12', 'llama-cpp'));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    await waitFor(() => expect(onRepaired).toHaveBeenCalledTimes(1));
    expect(screen.queryByText('b12099+cuda-12 needs a repair')).not.toBeInTheDocument();
  });

  it('shows why a repair failed and offers it again', async () => {
    mockRepairVersion.mockResolvedValue({ success: true, message: 'started' });
    mockGetInstallationProgress.mockResolvedValue(progress(false, 'The index did not answer'));

    render(<VersionRepairNotices appId="llama-cpp" installedVersions={['b12099+cuda-12']} />);

    fireEvent.click(await screen.findByRole('button', { name: /Repair \(680 MiB\)/ }));
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(await screen.findByText('The index did not answer')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Retry repair \(680 MiB\)/ })).toBeEnabled();
  });

  it('shows a repair that cannot start with its reason', async () => {
    mockRepairVersion.mockResolvedValue({
      success: false,
      error: 'A llama.cpp installation or repair is already active',
    });

    render(<VersionRepairNotices appId="llama-cpp" installedVersions={['b12099+cuda-12']} />);

    fireEvent.click(await screen.findByRole('button', { name: /Repair \(680 MiB\)/ }));
    expect(
      await screen.findByText('A llama.cpp installation or repair is already active')
    ).toBeInTheDocument();
    // Only the lookup read the progress; nothing was followed.
    expect(mockGetInstallationProgress).toHaveBeenCalledTimes(1);
  });

  it('follows a repair that was already running when the view opened', async () => {
    const onRepaired = vi.fn();
    mockGetInstallationProgress.mockReset();
    mockGetInstallationProgress
      .mockResolvedValueOnce(progress(null))
      .mockResolvedValueOnce(progress(null))
      .mockResolvedValueOnce(progress(true));

    render(
      <VersionRepairNotices appId="llama-cpp" installedVersions={['b12099+cuda-12']} onRepaired={onRepaired} />
    );

    // Shown as running, not offered again: a second start would only wait
    // for the first and then find nothing to repair.
    expect(await screen.findByText(/Repairing · 1 MiB of 680 MiB/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Repair \(680 MiB\)/ })).toBeDisabled();
    mockGetVersionRepair.mockResolvedValue({ success: true, repair: null });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    await waitFor(() => expect(onRepaired).toHaveBeenCalledTimes(1));
    expect(mockRepairVersion).not.toHaveBeenCalled();
  });

  it('shows nothing when no installed version needs a repair', async () => {
    const { container } = render(
      <VersionRepairNotices appId="llama-cpp" installedVersions={['b12969+cuda-12']} />
    );
    await waitFor(() => expect(mockGetVersionRepair).toHaveBeenCalledTimes(1));
    expect(container).toBeEmptyDOMElement();
  });
});
