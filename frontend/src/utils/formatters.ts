/**
 * Shared formatting utility functions
 */

/**
 * Format bytes to human-readable string
 */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes.toFixed(0)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

/**
 * "3.83 GB downloaded · 183.0 KB/s": how far a download without a known
 * total has come. It never reads as a percentage, which would show 0% while
 * bytes arrive.
 */
export function formatDownloadedBytes(downloadedBytes?: number, speed?: number): string {
  const downloaded = `${formatBytes(Math.max(0, downloadedBytes ?? 0))} downloaded`;
  return typeof speed === 'number' && speed > 0
    ? `${downloaded} · ${formatSpeed(speed)}`
    : downloaded;
}

/**
 * Format speed (bytes per second) to human-readable string
 */
export function formatSpeed(bytesPerSec: number): string {
  return `${formatBytes(bytesPerSec)}/s`;
}
