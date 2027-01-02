import { formatBytes, formatSpeed } from './formatters';
import { formatETA } from './installationFormatters';

interface InstallationDownloadSnapshot {
  stage: string;
  download_active?: boolean;
  download_measurement_available?: boolean | null;
  download_speed?: number | null;
  download_source_url?: string | null;
  downloaded_bytes?: number;
  total_size?: number | null;
  eta_seconds?: number | null;
  completed_at?: string;
}

/**
 * "1.20 GB of 3.40 GB · 12m 5s left", or how much arrived while the backend
 * does not know the total yet. Null while nothing arrived.
 */
export function getInstallationDownloadAmount(
  progress: InstallationDownloadSnapshot | null | undefined,
): string | null {
  const downloaded = progress?.downloaded_bytes ?? 0;
  if (!progress || progress.completed_at || downloaded <= 0) {
    return null;
  }
  if (!progress.total_size) {
    return `${formatBytes(downloaded)} downloaded · total size unknown`;
  }
  const amount = `${formatBytes(downloaded)} of ${formatBytes(progress.total_size)}`;
  return typeof progress.eta_seconds === 'number'
    ? `${amount} · ${formatETA(progress.eta_seconds)} left`
    : amount;
}

export type InstallationDownloadPresentation = {
  kind: 'measured' | 'measuring' | 'waiting' | 'unavailable';
  label: string;
};

export function getInstallationDownloadPresentation(
  appId: string | null | undefined,
  progress: InstallationDownloadSnapshot | null | undefined,
): InstallationDownloadPresentation | null {
  if (!progress || progress.completed_at) {
    return null;
  }

  if (
    progress.download_measurement_available !== false &&
    progress.download_active !== false &&
    typeof progress.download_speed === 'number' &&
    // A rate of zero is not a measurement to show; it reads as measuring.
    progress.download_speed > 0
  ) {
    return { kind: 'measured', label: formatSpeed(progress.download_speed) };
  }

  if (progress.download_measurement_available === false) {
    return { kind: 'unavailable', label: 'Speed monitoring unavailable' };
  }

  if (progress.download_active || progress.stage === 'download') {
    return { kind: 'measuring', label: 'Measuring speed…' };
  }

  if (progress.total_size && (progress.downloaded_bytes ?? 0) >= progress.total_size) {
    return { kind: 'waiting', label: 'Download finished' };
  }

  if (progress.download_source_url) {
    return { kind: 'waiting', label: 'No package transfer active' };
  }

  if (appId === 'torch' && progress.stage === 'dependencies') {
    return {
      kind: 'waiting',
      label: progress.download_measurement_available === true
        ? 'No package transfer active'
        : 'Starting download monitor…',
    };
  }

  if (appId === 'torch' && progress.stage === 'resolving') {
    return { kind: 'waiting', label: 'Waiting for package transfer…' };
  }

  return null;
}
