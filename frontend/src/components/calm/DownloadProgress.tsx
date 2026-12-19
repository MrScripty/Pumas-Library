import { Info } from 'lucide-react';
import { Tooltip } from '../ui';
import { formatDownloadedBytes, formatSpeed } from '../../utils/formatters';

/** Where a download stands, as the backend reports it. */
export type DownloadPhase = 'queued' | 'active' | 'paused' | 'failed';

export interface DownloadProgressProps {
  /** The model's name; the bar is "<name> download". */
  name: string;
  phase: DownloadPhase;
  /** Whole percent of a known total; `null` while the total is unknown. */
  percent: number | null;
  downloadedBytes?: number | undefined;
  /** Bytes per second the backend measured. */
  speed?: number | undefined;
  notices?: string[] | undefined;
}

/** A mark beside the progress whose tooltip lists a download's notices. */
function DownloadNoticeMark({ notices }: { notices?: string[] | undefined }) {
  if (!notices || notices.length === 0) {
    return null;
  }
  return (
    <Tooltip content={notices.join(' ')}>
      <span className="note" aria-label={`${notices.length} download notice(s)`}>
        <Info className="i xs" aria-hidden="true" />
      </span>
    </Tooltip>
  );
}

/** "18.3 MB/s" once the backend has measured a speed above zero, else empty. */
function downloadSpeedText(speed: number | undefined): string {
  return typeof speed === 'number' && Number.isFinite(speed) && speed > 0 ? formatSpeed(speed) : '';
}

/**
 * The progress of one download, shared by Library and Find models rows: a
 * bar with the percent and speed, or, without a known total, the bytes so far
 * (a percentage would read 0% while bytes arrive). Only the backend's numbers
 * are shown.
 */
export function DownloadProgress({ name, phase, percent, downloadedBytes, speed, notices }: DownloadProgressProps) {
  const stopped = phase === 'paused' || phase === 'failed';
  if (phase !== 'queued' && percent === null) {
    const bytes = formatDownloadedBytes(downloadedBytes, stopped ? undefined : speed);
    const label = phase === 'failed'
      ? `Failed · ${bytes}`
      : phase === 'paused'
        ? `Paused · ${bytes}`
        : `Downloading · ${bytes}`;
    return (
      <div className={`prog${stopped ? ' paused' : ''}`}>
        <div className="track" role="progressbar" aria-label={`${name} download`} aria-valuetext={label} />
        <span>{bytes}</span>
        <DownloadNoticeMark notices={notices} />
      </div>
    );
  }
  const value = percent ?? 0;
  // The backend's measured speed, only while bytes arrive; none before its
  // first measurement, and none for a stopped download.
  const speedText = stopped || phase === 'queued' ? '' : downloadSpeedText(speed);
  const label = phase === 'queued'
    ? 'Queued'
    : phase === 'failed'
      ? `Failed at ${value}%`
      : phase === 'paused'
        ? `Paused at ${value}%`
        : `Downloading, ${value}%${speedText ? `, ${speedText}` : ''}`;
  return (
    <div className={`prog${stopped ? ' paused' : ''}`}>
      <div
        className="track"
        role="progressbar"
        aria-label={`${name} download`}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={phase === 'queued' ? undefined : value}
        aria-valuetext={label}
      >
        <div className="fill" style={{ width: `${value}%` }} />
      </div>
      <span>{phase === 'queued' ? 'Queued' : `${value}%${speedText ? ` · ${speedText}` : ''}`}</span>
      <DownloadNoticeMark notices={notices} />
    </div>
  );
}
