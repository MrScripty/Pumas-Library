import { useEffect, useRef } from 'react';
import {
  Cable,
  Download,
  Minus,
  PawPrint,
  RefreshCw,
  Search,
  SunMoon,
  X,
} from 'lucide-react';
import { Tooltip } from '../ui';
import type { HeaderStatusInfo } from '../HeaderStatus';

interface TitleBarProps {
  query: string;
  onQueryChange: (query: string) => void;
  searchPlaceholder: string;
  status: HeaderStatusInfo | null;
  gatewayUrl: string | null;
  onCopy: (text: string, what: string) => void;
  downloadCount: number;
  onShowDownloads: () => void;
  isCheckingLauncherUpdates: boolean;
  launcherUpdateAvailable: boolean;
  launcherLatestVersion: string | null;
  onCheckLauncherUpdates: () => void;
  onDownloadLauncherUpdate: () => void;
  themeLabel: string;
  onToggleTheme: () => void;
  onMinimize: () => void;
  onClose: () => void;
}

function TitleButton({
  label,
  onClick,
  children,
  className = '',
  disabled = false,
}: {
  label: string;
  onClick: () => void;
  children: React.ReactNode;
  className?: string;
  disabled?: boolean;
}) {
  return (
    <Tooltip content={label} position="bottom">
      <button
        type="button"
        className={`tbtn app-region-no-drag ${className}`}
        aria-label={label}
        onClick={onClick}
        disabled={disabled}
      >
        {children}
      </button>
    </Tooltip>
  );
}

/** The window's title bar: brand, library search, the gateway address and global controls. */
export function TitleBar({
  query,
  onQueryChange,
  searchPlaceholder,
  status,
  gatewayUrl,
  onCopy,
  downloadCount,
  onShowDownloads,
  isCheckingLauncherUpdates,
  launcherUpdateAvailable,
  launcherLatestVersion,
  onCheckLauncherUpdates,
  onDownloadLauncherUpdate,
  themeLabel,
  onToggleTheme,
  onMinimize,
  onClose,
}: TitleBarProps) {
  const searchRef = useRef<HTMLInputElement>(null);

  // `/` focuses search unless the user is already typing somewhere.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const typing =
        target instanceof HTMLInputElement ||
        target instanceof HTMLTextAreaElement ||
        target instanceof HTMLSelectElement ||
        target?.isContentEditable;
      if (event.key === '/' && !typing && !event.ctrlKey && !event.metaKey && !event.altKey) {
        event.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  return (
    <header className="title app-region-drag">
      <div className="brand">
        <PawPrint className="i" aria-hidden="true" />
        Pumas
      </div>
      <label className="search app-region-no-drag">
        <Search className="i sm" aria-hidden="true" />
        <span className="sr">Search</span>
        <input
          ref={searchRef}
          type="search"
          value={query}
          placeholder={searchPlaceholder}
          autoComplete="off"
          onChange={(event) => onQueryChange(event.target.value)}
        />
        <kbd aria-hidden="true">/</kbd>
      </label>
      {status && (
        <span className="title-status" title={status.detail ? `${status.text} · ${status.detail}` : status.text}>
          <span className="title-status-text" role="status" aria-live="polite">
            <status.icon className={`i xs${status.spinning ? ' animate-spin' : ''}`} aria-hidden="true" />
            <span className="t">{status.text}</span>
          </span>
          {/* Outside the live region: a speed that changes every second is
              readable, but not announced each time. */}
          {status.detail && (
            <span className="title-status-detail">
              <span aria-hidden="true">· </span>
              <span>{status.detail}</span>
            </span>
          )}
        </span>
      )}
      <div className="title-end">
        {gatewayUrl && (
          <Tooltip content="Pumas API for your apps. Click to copy the address." position="bottom">
            <button
              type="button"
              className="gateway app-region-no-drag"
              aria-label={`Copy the Pumas API address ${gatewayUrl}`}
              onClick={() => onCopy(gatewayUrl, 'Address')}
            >
              <span className="dot on" aria-hidden="true" />
              <Cable className="i sm" aria-hidden="true" />
              <span className="label mono">{gatewayUrl.replace(/^https?:\/\//, '')}</span>
            </button>
          </Tooltip>
        )}
        <TitleButton
          label={downloadCount ? `Downloads, ${downloadCount} in progress` : 'Downloads'}
          onClick={onShowDownloads}
        >
          <Download className="i" aria-hidden="true" />
          {downloadCount > 0 && <span className="count" aria-hidden="true">{downloadCount}</span>}
        </TitleButton>
        {launcherUpdateAvailable ? (
          <TitleButton
            label={launcherLatestVersion ? `Download Pumas ${launcherLatestVersion}` : 'Download the Pumas update'}
            onClick={onDownloadLauncherUpdate}
            className="attention"
          >
            <RefreshCw className="i" aria-hidden="true" />
          </TitleButton>
        ) : (
          <TitleButton
            label={isCheckingLauncherUpdates ? 'Checking for Pumas updates' : 'Check for Pumas updates'}
            onClick={onCheckLauncherUpdates}
            disabled={isCheckingLauncherUpdates}
          >
            <RefreshCw className={`i${isCheckingLauncherUpdates ? ' animate-spin' : ''}`} aria-hidden="true" />
          </TitleButton>
        )}
        <TitleButton label={themeLabel} onClick={onToggleTheme}>
          <SunMoon className="i" aria-hidden="true" />
        </TitleButton>
        <div className="win">
          <TitleButton label="Minimize" onClick={onMinimize}>
            <Minus className="i" aria-hidden="true" />
          </TitleButton>
          <TitleButton label="Close" onClick={onClose}>
            <X className="i" aria-hidden="true" />
          </TitleButton>
        </div>
      </div>
    </header>
  );
}
