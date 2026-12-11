/**
 * A runtime installation the backend reports in progress, shown in the
 * Downloads list beside model downloads. It uses the library row's columns;
 * opening it leads to the runtime's version manager, where its full
 * progress, log and cancel live.
 */

import { ChevronRight, Cpu } from 'lucide-react';
import type { RuntimeInstallEntry } from '../hooks/useRuntimeInstalls';
import type { InstallationProgress } from '../types/versions';
import { getInstallActivityPresentation } from '../utils/installActivityPresentation';
import { formatBytes } from '../utils/formatters';
import { hueStyle } from './calm/EngineGlyph';
import { formatGb } from './calm/format';
import { Tooltip } from './ui';

/** A listed install with the engine names the shell resolved for its app. */
export interface RuntimeInstallView extends RuntimeInstallEntry {
  /** The engine's display name, or the app id when no engine names it. */
  name: string;
  /** The runtime provider that opens this app's version manager, if any. */
  provider: string | null;
}

export interface RuntimeInstallStatus {
  /** Whole percent, or null while the share done is unknown. */
  percent: number | null;
  /** Short text for the row. */
  text: string;
  /** Full text for assistive technology. */
  label: string;
}

/**
 * What the row says about an install's progress. Pure. The bar always
 * shows the whole install's share done, so it never runs backwards between
 * stages; the text says how far the current download is.
 */
export function runtimeInstallStatus(appId: string, progress: InstallationProgress | null): RuntimeInstallStatus {
  if (!progress) {
    return { percent: null, text: 'Starting', label: 'Starting installation' };
  }
  if (progress.error) {
    // A cancelled or failing install is listed until it has unwound.
    return { percent: null, text: 'Stopping', label: `Stopping: ${progress.error}` };
  }
  const overall = Math.max(0, Math.min(100, Math.round(progress.overall_progress || 0)));
  const percent = progress.stage === 'download' || overall > 0 ? overall : null;
  const total = progress.total_size ?? 0;
  if (progress.stage === 'download' && total > 0) {
    const share = Math.max(0, Math.min(100, Math.round((progress.downloaded_bytes / total) * 100)));
    return { percent, text: `${share}%`, label: `Downloading, ${share}% of the download; ${overall}% overall` };
  }
  if (progress.stage === 'download') {
    const bytes = formatBytes(Math.max(0, progress.downloaded_bytes));
    return { percent, text: bytes, label: `Downloading · ${bytes}; ${overall}% overall` };
  }
  const phase = getInstallActivityPresentation({ appId, installingTag: progress.tag, progress }).phase;
  return percent !== null
    ? { percent, text: `${percent}%`, label: `${phase}, ${percent}%` }
    : { percent: null, text: phase, label: phase };
}

interface RuntimeInstallRowProps {
  install: RuntimeInstallView;
  /** Opens the runtime's version manager. Offered only when an engine opens it. */
  onOpen?: (appId: string) => void;
  /** Why the list could not be read again; the row is then its last known state. */
  stale?: string | null;
}

export function RuntimeInstallRow({ install, onOpen, stale = null }: RuntimeInstallRowProps) {
  const status = runtimeInstallStatus(install.appId, install.progress);
  const title = `${install.name} ${install.tag}`;
  const total = install.progress?.total_size ?? null;
  const open = onOpen && install.provider ? () => onOpen(install.appId) : undefined;
  return (
    <li className="row" style={hueStyle(install.provider)} data-runtime-install={install.appId}>
      <span />
      <span className="kind" aria-hidden="true">
        <Cpu className="i sm" />
      </span>
      <span className="name">
        <span className="n1" title={title}>{title}</span>
        <span className="n2">{stale ? `Runtime install · not refreshed: ${stale}` : 'Runtime install'}</span>
      </span>
      <span className="cell fmt">RUNTIME</span>
      <span className="cell quant" />
      <span className="cell size">{total && total > 0 ? formatGb(total) : ''}</span>
      <span className="mods" />
      <span className="status">
        <div className="prog" title={status.label}>
          <div
            className="track"
            role="progressbar"
            aria-label={`${title} install`}
            aria-valuemin={status.percent === null ? undefined : 0}
            aria-valuemax={status.percent === null ? undefined : 100}
            aria-valuenow={status.percent ?? undefined}
            aria-valuetext={status.label}
          >
            {status.percent !== null && <div className="fill" style={{ width: `${status.percent}%` }} />}
          </div>
          <span className="txt">{status.text}</span>
        </div>
      </span>
      <div className="actions">
        {open && (
          <Tooltip content="Open its progress">
            <button type="button" className="act go" aria-label={`Open the progress of ${title}`} onClick={open}>
              <ChevronRight className="i sm" aria-hidden="true" />
            </button>
          </Tooltip>
        )}
      </div>
    </li>
  );
}
