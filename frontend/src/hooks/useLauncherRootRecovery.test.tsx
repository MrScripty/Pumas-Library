import { StrictMode } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { OpenedVolumeBanner } from '../components/OpenedVolumeBanner';
import { APIError } from '../errors';
import {
  LauncherRootRecoveryProvider,
  useLauncherRootRecovery,
} from './useLauncherRootRecovery';

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

let presentationTimeoutHandler: (() => void) | undefined;
let presentationTimeoutListeners = 0;
let maximumPresentationTimeoutListeners = 0;

function installElectronBridge(
  getRootState: () => Promise<unknown>,
  selectRoot: () => Promise<unknown> = async () => ({ status: 'cancelled' })
): NonNullable<typeof window.electronAPI> {
  const bridge = {
    get_launcher_root_bootstrap: vi.fn(() => ({ status: 'initializing' })),
    get_launcher_root_state: vi.fn(getRootState),
    select_launcher_root: vi.fn(selectRoot),
    upgrade_launcher_library: vi.fn(async () => ({ status: 'unavailable' })),
    release_stale_launcher_instance: vi.fn(async () => ({ status: 'unavailable' })),
    notify_launcher_root_presentation_committed: vi.fn().mockResolvedValue(undefined),
    onLauncherRootPresentationTimeout: vi.fn((callback: () => void) => {
      presentationTimeoutHandler = callback;
      presentationTimeoutListeners += 1;
      maximumPresentationTimeoutListeners = Math.max(
        maximumPresentationTimeoutListeners,
        presentationTimeoutListeners
      );
      return () => {
        if (presentationTimeoutHandler === callback) {
          presentationTimeoutHandler = undefined;
        }
        presentationTimeoutListeners -= 1;
      };
    }),
    minimizeWindow: vi.fn().mockResolvedValue(undefined),
    close_window: vi.fn().mockResolvedValue({ success: true }),
  } as unknown as NonNullable<typeof window.electronAPI>;
  window.electronAPI = bridge;
  return bridge;
}

function LibraryContent() {
  const { chooseLibraryRoot } = useLauncherRootRecovery();
  return (
    <button type="button" onClick={() => { void chooseLibraryRoot(); }}>
      Change Library
    </button>
  );
}

function DoubleChooseContent() {
  const { chooseLibraryRoot } = useLauncherRootRecovery();
  return (
    <button
      type="button"
      onClick={() => {
        void chooseLibraryRoot();
        void chooseLibraryRoot();
      }}
    >
      Change Library Twice
    </button>
  );
}

describe('LauncherRootRecoveryProvider', () => {
  it('says which volume is open by itself, and goes back to the own library', async () => {
    const ready = { status: 'ready', selectionAction: 'select-library', libraryScopeId: null };
    const bridge = installElectronBridge(async () => ({ ...ready, libraryVolume: '/media/travel' }));
    bridge.open_library_volume = vi.fn(async () => ({ status: 'unavailable' as const }));
    const view = render(<LauncherRootRecoveryProvider><OpenedVolumeBanner /></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Open my library' }));
    expect(screen.getByText('/media/travel')).toBeInTheDocument();
    expect(await screen.findByRole('alert')).toHaveTextContent('cannot restart now');
    expect(bridge.open_library_volume).toHaveBeenCalledExactlyOnceWith(null);
    view.unmount();

    installElectronBridge(async () => ({ ...ready, libraryVolumeRefused: 'another Pumas is using it' }));
    render(<LauncherRootRecoveryProvider><OpenedVolumeBanner /></LauncherRootRecoveryProvider>);
    const dismiss = await screen.findByRole('button', { name: 'Dismiss' });
    expect(screen.getByRole('status')).toHaveTextContent('another Pumas is using it');
    fireEvent.click(dismiss);
    expect(screen.queryByRole('status')).toBeNull();
  });

  const browserUserAgent = window.navigator.userAgent;

  beforeEach(() => {
    window.electronAPI = undefined;
    presentationTimeoutHandler = undefined;
    presentationTimeoutListeners = 0;
    maximumPresentationTimeoutListeners = 0;
    Object.defineProperty(window.navigator, 'userAgent', {
      configurable: true,
      value: browserUserAgent,
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it.each([
    ['migration-required', 'Library upgrade required', /older download database/],
    ['backend-unavailable', 'Library could not start', /Another app may already be using it/],
  ] as const)('keeps %s visible and permits choosing another library', async (reason, title, message) => {
    const bridge = installElectronBridge(async () => ({
      status: 'recovery-required', reason, authoritySource: 'persisted', action: 'select-library',
    }));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    expect(await screen.findByRole('heading', { name: title })).toBeVisible();
    expect(screen.getByText(message)).toBeVisible();
    expect(screen.queryByText('Library content')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Select Library' }));
    await waitFor(() => expect(bridge.select_launcher_root).toHaveBeenCalledTimes(1));
    expect(screen.getByRole('heading', { name: title })).toBeVisible();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledWith('recovery-required');
  });

  it('shows the backend explanation instead of guessing why the library could not start', async () => {
    installElectronBridge(async () => ({
      status: 'recovery-required', reason: 'backend-unavailable', authoritySource: 'persisted',
      action: 'select-library', detail: 'unknown field `hf_model_partition_version` in downloads.json',
    }));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    expect(await screen.findByRole('heading', { name: 'Library could not start' })).toBeVisible();
    expect(screen.getByText(/unknown field `hf_model_partition_version` in downloads\.json/)).toBeVisible();
    expect(screen.queryByText(/Another app may already be using it/)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Select Library' })).toBeVisible();
  });

  it.each([
    ['invalid', 'select-library', /saved Pumas library is not valid/],
    ['unavailable', 'select-library', /saved Pumas library is unavailable/],
    ['invalid', 'correct-launch-input', /launcher input controls this library/],
  ] as const)('names the resolver reason for an %s library (%s)', async (reason, action, guidance) => {
    installElectronBridge(async () => ({
      status: 'recovery-required', reason, action,
      authoritySource: action === 'select-library' ? 'persisted' : 'environment',
      detail: 'launcher root /missing/library does not exist',
    }));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    const text = await screen.findByText(guidance);
    expect(text).toHaveTextContent('Reason: launcher root /missing/library does not exist');
  });

  const staleState = (leaseChecked: boolean, survivingProcesses: Array<{ pid: number; record: string }> = []) => ({
    status: 'recovery-required', reason: 'stale-instance', authoritySource: 'persisted', action: 'select-library',
    detail: 'The library is registered as open by Pumas process 4242, which is no longer running.',
    staleInstance: { pid: 4242, startedAt: '2026-11-10T19:40:23Z', version: '0.8.0', leaseChecked, survivingProcesses },
  });

  it('releases a stale entry only after confirming that exact entry, then opens the library', async () => {
    const pending = deferred<Awaited<ReturnType<NonNullable<typeof window.electronAPI>['release_stale_launcher_instance']>>>();
    const bridge = installElectronBridge(async () => staleState(true));
    vi.mocked(bridge.release_stale_launcher_instance).mockReturnValue(pending.promise);
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    expect(await screen.findByRole('heading', { name: 'Library is still marked as open' })).toBeVisible();
    expect(screen.getByText(/process 4242, which is no longer running/)).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Release Entry' }));
    expect(screen.getByText('4242')).toBeVisible();
    expect(screen.getByText(/No process holds this library/)).toBeVisible();
    const submit = screen.getByRole('button', { name: 'Release Entry and Open Library' });
    expect(submit).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox', { name: /No Pumas window, backend, or other tool/ }));
    fireEvent.click(submit);
    expect(bridge.release_stale_launcher_instance).toHaveBeenCalledExactlyOnceWith({
      pid: 4242, startedAt: '2026-11-10T19:40:23Z', confirmed: true,
    });
    expect(screen.queryByText('Library content')).not.toBeInTheDocument();
    await act(async () => pending.resolve({ status: 'ready', state: { status: 'ready', selectionAction: 'select-library', libraryScopeId: null } }));
    expect(await screen.findByText('Library content')).toBeVisible();
  });

  it('names what to check and lists recorded processes that still run', async () => {
    installElectronBridge(async () => staleState(true, [
      { pid: 777, record: 'launcher-data/runtime-profiles/llama-cpp/default/runtime.pid' },
    ]));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Release Entry' }));
    expect(screen.getByText(/llama.cpp servers/)).toBeVisible();
    expect(screen.getByText(/Process 777 \(launcher-data\/runtime-profiles\/llama-cpp\/default\/runtime.pid\)/)).toBeVisible();
    expect(screen.getByText(/will not release the entry until they stop/)).toBeVisible();
  });

  it('shows why a release was refused and changes nothing else', async () => {
    const bridge = installElectronBridge(async () => staleState(false));
    vi.mocked(bridge.release_stale_launcher_instance).mockResolvedValue({
      status: 'failed', stage: 'release', message: 'process 4242 exists; close it',
    });
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Release Entry' }));
    expect(screen.getByText(/cannot check the library’s lock on this system/)).toBeVisible();
    fireEvent.click(screen.getByRole('checkbox'));
    fireEvent.click(screen.getByRole('button', { name: 'Release Entry and Open Library' }));
    expect(await screen.findByRole('heading', { name: 'The library entry was not released' })).toBeVisible();
    expect(screen.getByText(/process 4242 exists; close it/)).toBeVisible();
    expect(screen.queryByText('Library content')).not.toBeInTheDocument();
    expect(bridge.release_stale_launcher_instance).toHaveBeenCalledTimes(1);
  });

  it('offers an in-app metadata upgrade for a legacy library', async () => {
    installElectronBridge(async () => ({
      status: 'recovery-required', reason: 'migration-required', authoritySource: 'persisted', action: 'select-library',
    }));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Upgrade Library' }));
    expect(screen.getByText(/downloads.json/)).toBeVisible();
    expect(screen.getByText(/model files.*not.*copied/i)).toBeVisible();
  });

  it('requires both upgrade confirmations, stays pending, and opens the library only after readiness', async () => {
    const pending = deferred<Awaited<ReturnType<NonNullable<typeof window.electronAPI>['upgrade_launcher_library']>>>();
    const bridge = installElectronBridge(async () => ({
      status: 'recovery-required', reason: 'migration-required', authoritySource: 'environment', action: 'correct-launch-input',
    }));
    vi.mocked(bridge.upgrade_launcher_library).mockReturnValue(pending.promise);
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Upgrade Library' }));
    const submit = screen.getByRole('button', { name: 'Upgrade Metadata and Open Library' });
    expect(submit).toBeDisabled();
    const writersStopped = screen.getByRole('checkbox', { name: /I have closed every other app/ });
    const downgradeAccepted = screen.getByRole('checkbox', { name: /older app versions cannot use/ });
    fireEvent.click(writersStopped); expect(submit).toBeDisabled();
    expect(bridge.upgrade_launcher_library).not.toHaveBeenCalled();
    fireEvent.click(downgradeAccepted); expect(submit).toBeEnabled();
    fireEvent.click(submit);
    expect(await screen.findByRole('heading', { name: 'Upgrading library metadata' })).toBeVisible();
    expect(screen.queryByText('Library content')).not.toBeInTheDocument();
    expect(bridge.upgrade_launcher_library).toHaveBeenCalledExactlyOnceWith({ oldWritersStopped: true, noDowngradeAccepted: true });
    expect(bridge.select_launcher_root).not.toHaveBeenCalled();
    await act(async () => pending.resolve({ status: 'ready', state: { status: 'ready', selectionAction: 'correct-launch-input', libraryScopeId: null } }));
    expect(await screen.findByText('Library content')).toBeVisible();
  });

  it('cancelling confirmation leaves metadata unchanged and clears both acknowledgments', async () => {
    const bridge = installElectronBridge(async () => ({ status: 'recovery-required', reason: 'migration-required', authoritySource: 'persisted', action: 'select-library' }));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Upgrade Library' }));
    for (const box of screen.getAllByRole('checkbox')) fireEvent.click(box);
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(bridge.upgrade_launcher_library).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Upgrade Library' }));
    expect(screen.getByRole('button', { name: 'Upgrade Metadata and Open Library' })).toBeDisabled();
  });

  it.each(['upgrade', 'open'] as const)('preserves %s failure without retrying mutation or showing library content', async (stage) => {
    const bridge = installElectronBridge(async () => ({ status: 'recovery-required', reason: 'migration-required', authoritySource: 'persisted', action: 'select-library' }));
    vi.mocked(bridge.upgrade_launcher_library).mockResolvedValue({ status: 'failed', stage });
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    fireEvent.click(await screen.findByRole('button', { name: 'Upgrade Library' }));
    for (const box of screen.getAllByRole('checkbox')) fireEvent.click(box);
    fireEvent.click(screen.getByRole('button', { name: 'Upgrade Metadata and Open Library' }));
    expect(await screen.findByRole('heading', { name: stage === 'open' ? 'Library metadata upgraded' : 'Library upgrade needs attention' })).toBeVisible();
    if (stage === 'open') expect(screen.getByText(/library backend could not start/)).toBeVisible();
    expect(screen.queryByText('Library content')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Upgrade Library' })).not.toBeInTheDocument();
    expect(bridge.upgrade_launcher_library).toHaveBeenCalledTimes(1);
  });

  it.each(['environment', 'argument'] as const)('preserves %s authority after backend failure', async (authoritySource) => {
    const bridge = installElectronBridge(async () => ({
      status: 'recovery-required', reason: 'backend-unavailable', authoritySource, action: 'correct-launch-input',
    }));
    render(<LauncherRootRecoveryProvider><div>Library content</div></LauncherRootRecoveryProvider>);
    expect(await screen.findByRole('heading', { name: 'Library could not start' })).toBeVisible();
    expect(screen.getByRole('status')).toHaveTextContent(`correct the ${authoritySource} launch input`);
    expect(screen.queryByRole('button', { name: 'Select Library' })).not.toBeInTheDocument();
    expect(bridge.select_launcher_root).not.toHaveBeenCalled();
    expect(screen.queryByText('Library content')).not.toBeInTheDocument();
  });

  it('treats browser mode as not applicable and renders application content', () => {
    render(
      <LauncherRootRecoveryProvider>
        <div>Library content</div>
      </LauncherRootRecoveryProvider>
    );

    expect(screen.getByText('Library content')).toBeVisible();
    expect(screen.queryByText(/checking library/i)).not.toBeInTheDocument();
  });

  it('mounts library content in the first render when the synchronous bootstrap is ready', () => {
    const bridge = installElectronBridge(async () => ({ status: 'initializing' }));
    vi.mocked(bridge.get_launcher_root_bootstrap).mockReturnValue({
      status: 'ready', selectionAction: 'select-library', libraryScopeId: `display-v1:${'a'.repeat(64)}`,
    });
    render(<LauncherRootRecoveryProvider><div>First-frame library</div></LauncherRootRecoveryProvider>);
    expect(screen.getByText('First-frame library')).toBeVisible();
    expect(bridge.get_launcher_root_state).not.toHaveBeenCalled();
  });

  it('fails closed when an Electron renderer has no preload bridge', () => {
    Object.defineProperty(window.navigator, 'userAgent', {
      configurable: true,
      value: `${browserUserAgent} Electron/39.8.6`,
    });
    const windowCloseSpy = vi.spyOn(window, 'close').mockImplementation(() => undefined);

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(screen.getByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    expect(screen.queryByText('Backend-consuming application')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Minimize' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(windowCloseSpy).toHaveBeenCalledTimes(1);
  });

  it('waits for the immediate Electron root-state result and atomically replaces checking', async () => {
    const rootState = deferred<unknown>();
    const bridge = installElectronBridge(() => rootState.promise);
    let contentWasCommittedAtNotification = false;
    vi.mocked(bridge.notify_launcher_root_presentation_committed).mockImplementation(
      async () => {
        contentWasCommittedAtNotification = screen.queryByText(
          'Backend-consuming application'
        ) !== null;
      }
    );

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(screen.getByRole('status')).toHaveTextContent('Checking library');
    expect(screen.queryByText('Backend-consuming application')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Minimize' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Close' })).toBeVisible();
    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(1);
    expect(bridge.notify_launcher_root_presentation_committed).not.toHaveBeenCalled();

    await act(async () => {
      rootState.resolve({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null });
      await rootState.promise;
    });

    expect(await screen.findByText('Backend-consuming application')).toBeVisible();
    expect(screen.queryByText(/checking library/i)).not.toBeInTheDocument();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledWith('ready');
    expect(contentWasCommittedAtNotification).toBe(true);
  });

  it('offers persisted startup recovery and restores it when selection is cancelled', async () => {
    const bridge = installElectronBridge(async () => ({
      status: 'recovery-required',
      reason: 'invalid',
      authoritySource: 'persisted',
      action: 'select-library',
    }));

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Select Library' }));

    await waitFor(() => {
      expect(bridge.select_launcher_root).toHaveBeenCalledTimes(1);
    });
    expect(await screen.findByRole('button', { name: 'Select Library' })).toBeVisible();
    expect(screen.queryByText('Backend-consuming application')).not.toBeInTheDocument();
    await waitFor(() => {
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledWith(
        'recovery-required'
      );
    });
  });

  it('explains explicit startup recovery without offering or invoking selection', async () => {
    const bridge = installElectronBridge(async () => ({
      status: 'recovery-required',
      reason: 'unavailable',
      authoritySource: 'environment',
      action: 'correct-launch-input',
    }));

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(await screen.findByRole('heading', { name: 'Correct launcher input' })).toBeVisible();
    expect(screen.getByRole('status')).toHaveTextContent('environment');
    expect(screen.queryByRole('button', { name: 'Select Library' })).not.toBeInTheDocument();
    expect(bridge.select_launcher_root).not.toHaveBeenCalled();
    expect(screen.queryByText('Backend-consuming application')).not.toBeInTheDocument();
  });

  it('turns a ready explicit-authority change request into dismissible guidance', async () => {
    const bridge = installElectronBridge(async () => ({
      status: 'ready',
      libraryScopeId: null,
      selectionAction: 'correct-launch-input',
    }));

    render(
      <LauncherRootRecoveryProvider>
        <LibraryContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Change Library' }));

    expect(await screen.findByRole('heading', { name: 'Correct launcher input' })).toBeVisible();
    expect(bridge.select_launcher_root).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Back to Library' }));
    expect(await screen.findByRole('button', { name: 'Change Library' })).toBeVisible();
    await waitFor(() => {
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    });
  });

  it('shares the immediate root-state read across the StrictMode effect replay', async () => {
    const rootState = deferred<unknown>();
    const bridge = installElectronBridge(() => rootState.promise);

    render(
      <StrictMode>
        <LauncherRootRecoveryProvider>
          <div>Backend-consuming application</div>
        </LauncherRootRecoveryProvider>
      </StrictMode>
    );

    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(1);

    await act(async () => {
      rootState.resolve({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null });
      await rootState.promise;
    });

    expect(await screen.findByText('Backend-consuming application')).toBeVisible();
    await waitFor(() => {
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    });
    expect(maximumPresentationTimeoutListeners).toBe(1);
  });

  it('polls one initializing startup lifecycle sequentially until it becomes ready', async () => {
    vi.useFakeTimers();
    const states = [
      { status: 'initializing' },
      { status: 'initializing' },
      { status: 'ready', selectionAction: 'select-library', libraryScopeId: null },
    ];
    const bridge = installElectronBridge(async () => states.shift());

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    await act(async () => undefined);
    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(1);
    expect(bridge.notify_launcher_root_presentation_committed).not.toHaveBeenCalled();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });

    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(3);
    expect(screen.getByText('Backend-consuming application')).toBeVisible();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledWith('ready');
  });

  it('keeps initializing hidden from the main-process visibility owner', async () => {
    vi.useFakeTimers();
    const bridge = installElectronBridge(async () => ({ status: 'initializing' }));

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1_000);
    });

    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(11);
    expect(bridge.notify_launcher_root_presentation_committed).not.toHaveBeenCalled();
    expect(screen.getByRole('heading', { name: 'Checking library' })).toBeVisible();
    expect(screen.queryByText('Backend-consuming application')).not.toBeInTheDocument();
  });

  it('latches the main-process timeout before ignoring a late ready result', async () => {
    const rootState = deferred<unknown>();
    const bridge = installElectronBridge(() => rootState.promise);

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(presentationTimeoutHandler).toBeTypeOf('function');
    act(() => {
      presentationTimeoutHandler?.();
    });

    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(1);
    expect(screen.getByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    await waitFor(() => {
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledWith(
        'bridge-unavailable'
      );
    });

    await act(async () => {
      rootState.resolve({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null });
      await rootState.promise;
    });

    expect(screen.getByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    expect(screen.queryByText('Backend-consuming application')).not.toBeInTheDocument();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
  });

  it('supersedes a committed ready presentation when the main timeout wins', async () => {
    const bridge = installElectronBridge(async () => ({
      status: 'ready',
      libraryScopeId: null,
      selectionAction: 'select-library',
    }));

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(await screen.findByText('Backend-consuming application')).toBeVisible();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenLastCalledWith('ready');

    act(() => {
      presentationTimeoutHandler?.();
    });
    expect(screen.getByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(2);
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenLastCalledWith(
      'bridge-unavailable'
    );
  });

  it('supersedes an in-flight ready acknowledgement when the main timeout wins', async () => {
    const readyAcknowledgement = deferred<undefined>();
    const bridge = installElectronBridge(async () => ({
      status: 'ready',
      libraryScopeId: null,
      selectionAction: 'select-library',
    }));
    vi.mocked(bridge.notify_launcher_root_presentation_committed)
      .mockImplementationOnce(() => readyAcknowledgement.promise)
      .mockResolvedValueOnce(undefined);

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(await screen.findByText('Backend-consuming application')).toBeVisible();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenLastCalledWith('ready');

    act(() => {
      presentationTimeoutHandler?.();
    });
    expect(screen.getByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();

    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(2);
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenLastCalledWith(
      'bridge-unavailable'
    );
    await act(async () => {
      readyAcknowledgement.resolve(undefined);
      await readyAcknowledgement.promise;
    });
    expect(screen.getByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(2);
  });

  it('suppresses a late presentation result after the provider unmounts', async () => {
    const rootState = deferred<unknown>();
    const bridge = installElectronBridge(() => rootState.promise);
    const rendered = render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(screen.getByRole('heading', { name: 'Checking library' })).toBeVisible();
    rendered.unmount();
    await act(async () => {
      rootState.resolve({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null });
      await rootState.promise;
    });

    expect(bridge.notify_launcher_root_presentation_committed).not.toHaveBeenCalled();
  });

  it('turns a rejected root-state invocation into path-free terminal UI', async () => {
    const bridge = installElectronBridge(async () => {
      throw new APIError('/private/library/root leaked from the bridge', 'get_launcher_root_state');
    });

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(await screen.findByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    expect(screen.queryByText(/private\/library/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /retry/i })).not.toBeInTheDocument();
    await waitFor(() => {
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledWith(
        'bridge-unavailable'
      );
    });
  });

  it('leaves the committed state stable when the visibility acknowledgement rejects', async () => {
    const bridge = installElectronBridge(async () => ({
      status: 'ready',
      libraryScopeId: null,
      selectionAction: 'select-library',
    }));
    vi.mocked(bridge.notify_launcher_root_presentation_committed).mockRejectedValueOnce(
      new Error('main visibility owner unavailable')
    );

    render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    expect(await screen.findByText('Backend-consuming application')).toBeVisible();
    await waitFor(() => {
      expect(bridge.notify_launcher_root_presentation_committed).toHaveBeenCalledTimes(1);
    });
    expect(screen.queryByRole('heading', { name: 'Desktop bridge unavailable' }))
      .not.toBeInTheDocument();
  });

  it('cleans up initializing polling when its renderer owner unmounts', async () => {
    vi.useFakeTimers();
    const bridge = installElectronBridge(async () => ({ status: 'initializing' }));
    const rendered = render(
      <LauncherRootRecoveryProvider>
        <div>Backend-consuming application</div>
      </LauncherRootRecoveryProvider>
    );

    await act(async () => undefined);
    rendered.unmount();
    await vi.advanceTimersByTimeAsync(1_000);

    expect(bridge.get_launcher_root_state).toHaveBeenCalledTimes(1);
    expect(presentationTimeoutListeners).toBe(0);
  });

  it.each([
    [
      'invalid selection',
      {
        status: 'recovery-required',
        reason: 'invalid-selection',
        authorityState: 'unchanged',
      },
      'Selected library is not valid',
    ],
    [
      'unavailable chooser',
      {
        status: 'recovery-required',
        reason: 'chooser-unavailable',
        authorityState: 'unchanged',
      },
      'Library chooser unavailable',
    ],
    [
      'unchanged persistence',
      {
        status: 'recovery-required',
        reason: 'persistence-unavailable',
        authorityState: 'unchanged',
      },
      'Library change was not saved',
    ],
  ])('shows %s as retryable and lets a ready user return to content', async (
    _label,
    selectionResult,
    expectedTitle
  ) => {
    const bridge = installElectronBridge(
      async () => ({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null }),
      async () => selectionResult
    );

    render(
      <LauncherRootRecoveryProvider>
        <LibraryContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Change Library' }));

    expect(await screen.findByRole('heading', { name: expectedTitle })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Try Again' })).toBeVisible();
    fireEvent.click(screen.getByRole('button', { name: 'Back to Library' }));
    expect(await screen.findByRole('button', { name: 'Change Library' })).toBeVisible();
    expect(bridge.select_launcher_root).toHaveBeenCalledTimes(1);
  });

  it('keeps startup recovery blocking while allowing retry after an unchanged result', async () => {
    const results = [
      {
        status: 'recovery-required',
        reason: 'invalid-selection',
        authorityState: 'unchanged',
      },
      { status: 'cancelled' },
    ];
    const bridge = installElectronBridge(
      async () => ({
        status: 'recovery-required',
        reason: 'invalid',
        authoritySource: 'persisted',
        action: 'select-library',
      }),
      async () => results.shift()
    );

    render(
      <LauncherRootRecoveryProvider>
        <LibraryContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Select Library' }));
    expect(await screen.findByRole('heading', { name: 'Selected library is not valid' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Back to Library' })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Try Again' }));
    expect(await screen.findByRole('heading', { name: 'Selected library is not valid' })).toBeVisible();
    expect(bridge.select_launcher_root).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole('button', { name: 'Back to Library' })).not.toBeInTheDocument();
  });

  it.each([
    [
      'ambiguous replacement',
      {
        status: 'recovery-required',
        reason: 'persistence-unavailable',
        authorityState: 'replacement-visibility-unknown',
      },
      'Library change needs confirmation',
    ],
    [
      'published durability failure',
      {
        status: 'recovery-required',
        reason: 'persistence-unavailable',
        authorityState: 'published-durability-unavailable',
      },
      'Library save may be incomplete',
    ],
    [
      'published restart failure',
      {
        status: 'recovery-required',
        reason: 'restart-unavailable',
        authorityState: 'published',
      },
      'Restart required',
    ],
    ['accepted restart', { status: 'restarting' }, 'Restarting Pumas Library'],
  ])('blocks content and retry after %s', async (_label, selectionResult, expectedTitle) => {
    installElectronBridge(
      async () => ({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null }),
      async () => selectionResult
    );

    render(
      <LauncherRootRecoveryProvider>
        <LibraryContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Change Library' }));

    expect(await screen.findByRole('heading', { name: expectedTitle })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Try Again' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Back to Library' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Change Library' })).not.toBeInTheDocument();
  });

  it('turns a rejected selection invocation into path-free non-retryable UI', async () => {
    installElectronBridge(
      async () => ({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null }),
      async () => {
        throw new APIError('/private/library/root leaked from selection', 'select_launcher_root');
      }
    );

    render(
      <LauncherRootRecoveryProvider>
        <LibraryContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Change Library' }));

    expect(await screen.findByRole('heading', { name: 'Desktop bridge unavailable' })).toBeVisible();
    expect(screen.queryByText(/private\/library/)).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /try again|back to library/i })).not.toBeInTheDocument();
  });

  it('shares one renderer selection attempt across overlapping action calls', async () => {
    const selection = deferred<unknown>();
    const bridge = installElectronBridge(
      async () => ({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null }),
      () => selection.promise
    );

    render(
      <LauncherRootRecoveryProvider>
        <DoubleChooseContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Change Library Twice' }));
    expect(bridge.select_launcher_root).toHaveBeenCalledTimes(1);

    await act(async () => {
      selection.resolve({ status: 'cancelled' });
      await selection.promise;
    });

    expect(await screen.findByRole('button', { name: 'Change Library Twice' })).toBeVisible();
  });

  it('presents a producer not-selectable result as dismissible correction guidance', async () => {
    const bridge = installElectronBridge(
      async () => ({ status: 'ready', selectionAction: 'select-library', libraryScopeId: null }),
      async () => ({ status: 'not-selectable', action: 'correct-launch-input' })
    );

    render(
      <LauncherRootRecoveryProvider>
        <LibraryContent />
      </LauncherRootRecoveryProvider>
    );

    fireEvent.click(await screen.findByRole('button', { name: 'Change Library' }));
    expect(await screen.findByRole('heading', { name: 'Correct launcher input' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Try Again' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Back to Library' }));

    expect(await screen.findByRole('button', { name: 'Change Library' })).toBeVisible();
    expect(bridge.select_launcher_root).toHaveBeenCalledTimes(1);
  });
});
