import type { InstallationProgress } from '../hooks/useVersions';
import { getLogger } from '../utils/logger';
import { APIError, NetworkError } from '../errors';

const logger = getLogger('InstallDialog');

interface FailedInstallState {
  tag: string | null;
  log: string | null;
}

export function getStickyFailure(
  progress: InstallationProgress | null,
  failedInstall: FailedInstallState | null
): FailedInstallState {
  const progressFailed = progress && progress.completed_at && !progress.success;
  return {
    tag: progressFailed ? progress.tag : failedInstall?.tag ?? null,
    log: progressFailed ? progress.log_path || null : failedInstall?.log ?? null,
  };
}

export function isInstallationCancellation(
  error: unknown,
  cancellationRequested: boolean
): boolean {
  const message = error instanceof Error ? error.message : String(error);
  // A cancelled install says so; a refusal may merely mention cancelling.
  return cancellationRequested || /\bcancell?ed\b/i.test(message);
}

export function getErrorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function reportInstallationError(tag: string, error: unknown): void {
  if (error instanceof APIError) {
    logger.error('API error during installation', { error: error.message, endpoint: error.endpoint, tag });
  } else if (error instanceof NetworkError) {
    logger.error('Network error during installation', { error: error.message, url: error.url ?? undefined, status: error.status ?? undefined, tag });
  } else if (error instanceof Error) {
    logger.error('Installation failed', { error: error.message, tag });
  } else {
    logger.error('Unknown error during installation', { error, tag });
  }
}

export function reportCancelError(error: unknown): void {
  if (error instanceof APIError) {
    logger.error('API error cancelling installation', { error: error.message, endpoint: error.endpoint });
  } else if (error instanceof Error) {
    logger.error('Error cancelling installation', { error: error.message });
  } else {
    logger.error('Unknown error cancelling installation', { error });
  }
}
