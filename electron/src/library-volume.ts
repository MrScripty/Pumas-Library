import * as path from 'node:path';
import { BackendStartupError } from './backend-startup';
import { sanitizeRecoveryDetail, type OpenedVolume } from './launcher-root-recovery';
import type { PythonBridge } from './python-bridge';

const SWITCH = '--library-volume=';
const MAX_FOLDER_LENGTH = 4096;

/** A folder a volume can be opened from, or null. The backend checks what is in it. */
export function libraryVolumeFolder(value: unknown): string | null {
  return typeof value === 'string' && value.length > 0 && value.length <= MAX_FOLDER_LENGTH &&
    !value.includes('\0') && path.isAbsolute(value) ? value : null;
}

/** The library volume this start opens by itself, in place of the selected library. */
export function requestedLibraryVolume(argv: readonly string[]): string | null {
  const requested = argv.filter((argument) => argument.startsWith(SWITCH)).at(-1);
  return requested === undefined ? null : libraryVolumeFolder(requested.slice(SWITCH.length));
}

/**
 * This start's arguments for the next one, with another choice of volume. It
 * is not saved anywhere, so a start from outside opens the selected library.
 */
export function argumentsForLibraryVolume(argv: readonly string[], folder: string | null): string[] {
  const kept = argv.filter((argument) => !argument.startsWith(SWITCH));
  return folder === null ? kept : [...kept, `${SWITCH}${folder}`];
}

/** Where a volume keeps its library (ADR 0019). */
export function libraryOfVolume(folder: string): string {
  return path.join(folder, '.pumas-volume', 'library');
}

/**
 * Start the backend. A volume that cannot be opened by itself does not keep
 * the selected library from opening: the person then sees why.
 */
export async function startWithLibraryVolume(
  bridge: Pick<PythonBridge, 'start' | 'stop' | 'getLibraryVolume' | 'openOwnLibrary'>,
  isClosing: () => boolean
): Promise<OpenedVolume> {
  const volume = bridge.getLibraryVolume();
  try {
    await bridge.start();
    return volume === null ? {} : { libraryVolume: volume };
  } catch (cause) {
    // Any other reason is about the selected library, or the app is closing.
    if (volume === null || isClosing() || !(cause instanceof BackendStartupError) ||
        cause.reason !== 'backend-unavailable') throw cause;
    // It says again that the backend ended with an error. One that has not
    // ended keeps the next start from beginning.
    await bridge.stop().catch(() => {});
    bridge.openOwnLibrary();
    await bridge.start();
    return { libraryVolumeRefused: sanitizeRecoveryDetail(cause.detail) ?? 'The drive could not be opened.' };
  }
}
