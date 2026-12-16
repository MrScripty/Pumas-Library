import { ExternalLink, FileText } from 'lucide-react';
import type { VersionRelease } from '../hooks/useVersions';
import { formatVersionDate } from '../utils/installationFormatters';
import { IconButton } from './ui';
import { torchEvidenceLabel, torchExtrasLabel, torchInstalledSummary } from '../types/torch-install';
import type { TorchInstalledConfig, TorchVerifiedRuntime } from '../types/torch-install';

interface VersionListItemInfoProps {
  appId?: string;
  displayTag: string;
  errorMessage: string | null;
  failedLogPath: string | null;
  hasError: boolean;
  release: VersionRelease;
  isInstalled?: boolean;
  torchInstalledConfig?: TorchInstalledConfig;
  torchVerified?: readonly TorchVerifiedRuntime[];
  onOpenLogPath: (path: string) => void;
  onOpenUrl: (url: string) => void;
}

export function VersionListItemInfo({
  appId,
  displayTag,
  errorMessage,
  failedLogPath,
  hasError,
  release,
  isInstalled = false,
  torchInstalledConfig,
  torchVerified = [],
  onOpenLogPath,
  onOpenUrl,
}: VersionListItemInfoProps) {
  const releaseUrl = release.htmlUrl;
  // Shown only for a runtime whose installed packages match a verified record.
  const torchEvidence = torchInstalledConfig ? torchEvidenceLabel(torchInstalledConfig) : null;

  return (
    <div className="flex-1 min-w-0">
      <div className="flex items-center gap-2">
        <div className="flex flex-col min-w-0">
          <div className="flex items-center gap-2 min-w-0">
            <h3 className="text-[hsl(var(--text-primary))] font-medium truncate">
              {displayTag}
            </h3>
            {releaseUrl && (
              <IconButton
                icon={<ExternalLink />}
                tooltip="Release notes"
                onClick={() => onOpenUrl(releaseUrl)}
                size="sm"
              />
            )}
            {failedLogPath && (
              <IconButton
                icon={<FileText className="text-[hsl(var(--accent-error))]" />}
                tooltip="View log"
                onClick={() => onOpenLogPath(failedLogPath)}
                size="sm"
              />
            )}
            {release.prerelease && (
              <span className="px-2 py-0.5 bg-[hsl(var(--accent-warning))]/20 text-[hsl(var(--accent-warning))] text-[11px] rounded-full">
                Pre
              </span>
            )}
          </div>
          <div className="flex items-center gap-1 text-xs text-[hsl(var(--text-muted))]">
            <span>{formatVersionDate(release.publishedAt)}</span>
          </div>
          {appId === 'torch' && (
            <div className="text-xs text-[hsl(var(--text-muted))]">
              {isInstalled ? (
                torchInstalledConfig
                  ? <>
                    {`Installed ${torchInstalledSummary(torchInstalledConfig)}`}
                    {torchEvidence && <div>{torchEvidence}</div>}
                  </>
                  : 'Installed build details unavailable; inspect saved checks for this version.'
              ) : torchVerified.length > 0
                ? `Tested as working: ${torchVerified.map((record) => `${record.build} · ${record.python} · ${torchExtrasLabel(record.extras)} (${record.verifiedOn})`).join('; ')} · packages are resolved when installed`
                : null}
              {!isInstalled && <div>Managed binaries require Linux x86_64 and stable releases. This flow installs official binary wheels only; source compilation is a separate unsupported path. Installation does not select or start this version.</div>}
            </div>
          )}
        </div>
      </div>

      {release.unavailableReason && !isInstalled && (
        <div className="mt-1 text-xs text-[hsl(var(--text-muted))]">
          <span>{release.unavailableReason}</span>
        </div>
      )}

      {hasError && errorMessage && (
        <div className="mt-1 flex items-start gap-2 text-sm text-[hsl(var(--accent-error))] bg-[hsl(var(--accent-error))]/10 rounded p-2">
          <span>{errorMessage}</span>
        </div>
      )}
    </div>
  );
}
