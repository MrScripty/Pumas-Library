import type {
  LauncherRootSelectionResult,
  LauncherRootStartupState,
} from './desktop-contract';
import {
  LauncherRootPersistenceError,
  LauncherRootSelectionError,
  type LauncherRootAuthorityState,
  type LauncherRootResolution,
} from './launcher-root';

type LauncherRootRecoveryRequired = Extract<
  LauncherRootStartupState,
  { status: 'recovery-required' }
>;

/** The volume that is open by itself, or why one that was asked for is not. */
export type OpenedVolume = Pick<
  Extract<LauncherRootStartupState, { status: 'ready' }>,
  'libraryVolume' | 'libraryVolumeRefused'
>;

export type LauncherRootSelectionChoice =
  | { status: 'cancelled' }
  | { status: 'unavailable' }
  | { status: 'selected'; selectedPath: string };

export interface LauncherRootSelectionAdapter {
  chooseLibraryRoot(): Promise<LauncherRootSelectionChoice>;
  persistLauncherRoot(selectedPath: string): void;
  requestRestart(): void;
}

export type LauncherRootSelectionHandler = (
  startupState: LauncherRootStartupState
) => Promise<LauncherRootSelectionResult>;

// Renderer-facing results are declared once in electron/contracts and generated.
export type { LauncherRootStartupState, LauncherRootSelectionResult };

export function projectLauncherRootStartupState(
  resolution: Extract<LauncherRootResolution, { status: 'recovery-required' }>
): LauncherRootRecoveryRequired;
export function projectLauncherRootStartupState(
  resolution: LauncherRootResolution,
  libraryScopeId?: string | null,
  volume?: OpenedVolume
): LauncherRootStartupState;
export function projectLauncherRootStartupState(
  resolution: LauncherRootResolution,
  libraryScopeId: string | null = null,
  volume: OpenedVolume = {}
): LauncherRootStartupState {
  if (resolution.status === 'resolved') {
    return {
      status: 'ready',
      libraryScopeId,
      selectionAction:
        resolution.source === 'environment' || resolution.source === 'argument'
          ? 'correct-launch-input'
          : 'select-library',
      ...volume,
    };
  }

  const reason = resolution.code === 'launcher_root_invalid' ? 'invalid' : 'unavailable';
  const detail = sanitizeRecoveryDetail(resolution.message);
  // A saved root can be replaced by selection; explicit launch input must be corrected.
  return resolution.authoritySource === 'persisted'
    ? {
        status: 'recovery-required', reason, authoritySource: 'persisted', action: 'select-library',
        ...(detail ? { detail } : {}),
      }
    : {
        status: 'recovery-required',
        reason,
        authoritySource: resolution.authoritySource,
        action: 'correct-launch-input',
        ...(detail ? { detail } : {}),
      };
}

/** The renderer contract bounds `detail` to 1..1024 characters. */
const MAX_RECOVERY_DETAIL_LENGTH = 1024;

/**
 * The resolver's reason, safe for the renderer: one line, bounded. Resolver
 * messages are fixed, path-free sentences; this keeps a future producer from
 * pushing control characters or unbounded text across the boundary.
 */
export function sanitizeRecoveryDetail(message: unknown): string | undefined {
  if (typeof message !== 'string') return undefined;
  // eslint-disable-next-line no-control-regex -- strip control characters by design
  const singleLine = message.replace(/[\u0000-\u001f\u007f]+/g, ' ').replace(/\s+/g, ' ').trim();
  if (singleLine.length === 0) return undefined;
  return singleLine.length > MAX_RECOVERY_DETAIL_LENGTH
    ? `${singleLine.slice(0, MAX_RECOVERY_DETAIL_LENGTH - 1)}…`
    : singleLine;
}

export function launcherRootSelectionInvalid(): LauncherRootSelectionResult {
  return {
    status: 'recovery-required',
    reason: 'invalid-selection',
    authorityState: 'unchanged',
  };
}

export function launcherRootSelectionPersistenceUnavailable(
  authorityState: LauncherRootAuthorityState
): LauncherRootSelectionResult {
  return {
    status: 'recovery-required',
    reason: 'persistence-unavailable',
    authorityState,
  };
}

export function isLauncherRootSelectionAvailable(
  startupState: LauncherRootStartupState
): boolean {
  return (startupState.status === 'ready' &&
      startupState.selectionAction === 'select-library') ||
    (startupState.status === 'recovery-required' &&
      startupState.action === 'select-library');
}

export function createLauncherRootSelectionHandler(
  adapter: LauncherRootSelectionAdapter
): LauncherRootSelectionHandler {
  let activeAttempt: Promise<LauncherRootSelectionResult> | undefined;
  let terminalResult: LauncherRootSelectionResult | undefined;

  return (startupState) => {
    if (terminalResult) {
      return Promise.resolve(terminalResult);
    }
    if (activeAttempt) {
      return activeAttempt;
    }
    if (startupState.status === 'initializing') {
      return Promise.resolve(launcherRootChooserUnavailable());
    }
    if (!isLauncherRootSelectionAvailable(startupState)) {
      return Promise.resolve({
        status: 'not-selectable',
        action: 'correct-launch-input',
      });
    }

    const ownedAttempt = executeLauncherRootSelection(adapter)
      .then((result) => {
        if (locksLauncherRootSelection(result)) {
          terminalResult = result;
        }
        return result;
      })
      .finally(() => {
        if (activeAttempt === ownedAttempt) {
          activeAttempt = undefined;
        }
      });
    activeAttempt = ownedAttempt;
    return ownedAttempt;
  };
}

async function executeLauncherRootSelection(
  adapter: LauncherRootSelectionAdapter
): Promise<LauncherRootSelectionResult> {
  let choice: LauncherRootSelectionChoice;
  try {
    choice = await adapter.chooseLibraryRoot();
  } catch {
    return launcherRootChooserUnavailable();
  }

  if (choice.status === 'unavailable') {
    return launcherRootChooserUnavailable();
  }
  if (choice.status === 'cancelled') {
    return { status: 'cancelled' };
  }

  try {
    adapter.persistLauncherRoot(choice.selectedPath);
  } catch (error) {
    if (error instanceof LauncherRootSelectionError) {
      return launcherRootSelectionInvalid();
    }
    if (error instanceof LauncherRootPersistenceError) {
      return launcherRootSelectionPersistenceUnavailable(error.authorityState);
    }
    return launcherRootSelectionPersistenceUnavailable(
      'replacement-visibility-unknown'
    );
  }

  try {
    adapter.requestRestart();
  } catch {
    return {
      status: 'recovery-required',
      reason: 'restart-unavailable',
      authorityState: 'published',
    };
  }

  return { status: 'restarting' };
}

function launcherRootChooserUnavailable(): LauncherRootSelectionResult {
  return {
    status: 'recovery-required',
    reason: 'chooser-unavailable',
    authorityState: 'unchanged',
  };
}

function locksLauncherRootSelection(result: LauncherRootSelectionResult): boolean {
  return result.status === 'restarting' ||
    (result.status === 'recovery-required' && result.authorityState !== 'unchanged');
}
