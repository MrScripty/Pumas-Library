import { AnimatePresence, motion } from 'framer-motion';
import { AlertCircle, Loader2 } from 'lucide-react';
import type { InstallationProgress, VersionRelease } from '../hooks/useVersions';
import { ProgressDetailsView } from './ProgressDetailsView';
import { VersionListItem } from './VersionListItem';
import type { TorchInstalledConfig, TorchVerifiedRuntime } from '../types/torch-install';
import type { ListingRefreshFailure } from '../types/versions';
import { getInstallActivityPresentation } from '../utils/installActivityPresentation';
import { getInstallationDownloadAmount, getInstallationDownloadPresentation } from '../utils/installationDownloadPresentation';

interface InstallDialogContentProps {
  appId?: string;
  cancellationNotice: string | null;
  cancelHoverTag: string | null;
  errorMessage: string | null;
  errorVersion: string | null;
  filteredVersions: VersionRelease[];
  /** The listing has pre-releases, which are listed when asked for. */
  hasPrereleases?: boolean;
  showPrereleases?: boolean;
  onShowPrereleasesChange?: (show: boolean) => void;
  hoveredTag: string | null;
  installNetworkStatus: 'idle' | 'downloading' | 'stalled' | 'failed';
  installedVersions: string[];
  torchInstalledConfigs?: readonly TorchInstalledConfig[];
  torchVerifiedRuntimes?: readonly TorchVerifiedRuntime[];
  installingVersion: string | null;
  isLoading: boolean;
  isRateLimited: boolean;
  progress: InstallationProgress | null;
  rateLimitRetryAfter?: number | null;
  listingRefreshFailure?: ListingRefreshFailure | null;
  listingError?: string | null;
  showCompletedItems: boolean;
  showProgressDetails: boolean;
  stickyFailedLogPath: string | null;
  stickyFailedTag: string | null;
  onCancelInstallation: () => void;
  onOpenLogPath: (path?: string | null) => Promise<void>;
  onOpenReleaseLink: (url: string) => Promise<void>;
  onRemoveVersion: (tag: string) => Promise<unknown>;
  onSetCancelHoverTag: (tag: string | null) => void;
  onSetHoveredTag: (tag: string | null) => void;
  onToggleCompletedItems: () => void;
  onBackToList: () => void;
  onInstallVersion: (tag: string) => void;
  onInspectTorchProbe?: (tag: string) => void;
  onReportRemoveError: (tag: string, error: unknown) => void;
}

export function InstallDialogContent({
  appId,
  cancellationNotice,
  cancelHoverTag,
  errorMessage,
  errorVersion,
  filteredVersions,
  hasPrereleases = false,
  showPrereleases = false,
  onShowPrereleasesChange,
  hoveredTag,
  installNetworkStatus,
  installedVersions,
  torchInstalledConfigs = [],
  torchVerifiedRuntimes = [],
  installingVersion,
  isLoading,
  isRateLimited,
  progress,
  rateLimitRetryAfter,
  listingRefreshFailure = null,
  listingError = null,
  showCompletedItems,
  showProgressDetails,
  stickyFailedLogPath,
  stickyFailedTag,
  onCancelInstallation,
  onOpenLogPath,
  onOpenReleaseLink,
  onRemoveVersion,
  onSetCancelHoverTag,
  onSetHoveredTag,
  onToggleCompletedItems,
  onBackToList,
  onInstallVersion,
  onInspectTorchProbe,
  onReportRemoveError,
}: InstallDialogContentProps) {
  const activity = getInstallActivityPresentation({ appId, installingTag: installingVersion, progress });
  const torchTag = installingVersion ?? progress?.tag;
  const downloadPresentation = getInstallationDownloadPresentation(appId, progress);
  const downloadAmount = getInstallationDownloadAmount(progress);
  return (
    <div className="flex-1 min-h-0 overflow-y-auto py-4 px-0">
      <AnimatePresence>
        {cancellationNotice && (
          <motion.div
            initial={{ opacity: 0, y: -6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -6 }}
            className="mb-3 mx-4 rounded border border-[hsl(var(--accent-warning))]/30 bg-[hsl(var(--accent-warning))]/10 px-3 py-2 text-sm text-[hsl(var(--accent-warning))]"
          >
            <div className="flex items-center gap-2">
              <AlertCircle size={14} />
              <span>{cancellationNotice}</span>
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      {activity.active && (appId === 'torch' || !progress) && (
        <div className="mx-4 mb-3 flex items-center justify-between gap-3 rounded border border-[hsl(var(--border-default))] p-3 text-sm text-[hsl(var(--text-primary))]">
          <div role="status" className="flex min-w-0 flex-col gap-1 break-words text-[hsl(var(--text-primary))]">
            <span className="flex items-center gap-2">
              <Loader2 aria-hidden="true" size={16} className="shrink-0 animate-spin text-[hsl(var(--accent-success))]" />
              {appId === 'torch' ? `Installing Torch${torchTag ? ` ${torchTag}` : ''} · ${activity.phase}` : activity.phase}
            </span>
            {appId === 'torch' && downloadPresentation && (
              <span className="pl-6 text-xs text-[hsl(var(--text-secondary))]">
                Network download · {downloadPresentation.label}{downloadAmount && ` · ${downloadAmount}`}
              </span>
            )}
          </div>
          <button type="button" onClick={onCancelInstallation} className="shrink-0 rounded border border-[hsl(var(--border-control))] px-3 py-1 text-[hsl(var(--text-primary))] transition-colors hover:border-[hsl(var(--accent-error))] hover:bg-[hsl(var(--surface-interactive-hover))] active:bg-[hsl(var(--surface-lowest))] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[hsl(var(--accent-success))]" aria-label="Cancel current installation">Cancel</button>
        </div>
      )}

      <AnimatePresence>
        {isRateLimited && (
          <motion.div
            initial={{ opacity: 0, y: -6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -6 }}
            className="mb-3 mx-4 rounded border border-[hsl(var(--accent-warning))]/30 bg-[hsl(var(--accent-warning))]/10 px-3 py-2 text-sm text-[hsl(var(--accent-warning))]"
          >
            <div className="flex flex-col gap-1">
              <div className="flex items-center gap-2 font-medium">
                <AlertCircle size={14} />
                <span>GitHub Rate Limit Reached</span>
              </div>
              <p className="text-xs opacity-80 ml-5">
                {listingRefreshFailure
                  ? `${describeCachedListing(listingRefreshFailure.cachedAt)}.`
                  : 'Showing cached version data.'}
                {rateLimitRetryAfter != null && rateLimitRetryAfter > 0 && (
                  <> Rate limit resets in {Math.ceil(rateLimitRetryAfter / 60)} minute{Math.ceil(rateLimitRetryAfter / 60) !== 1 ? 's' : ''}.</>
                )}
              </p>
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      {listingRefreshFailure && !isRateLimited && (
        <div
          role="status"
          className="mb-3 mx-4 rounded border border-[hsl(var(--accent-warning))]/30 bg-[hsl(var(--accent-warning))]/10 px-3 py-2 text-sm text-[hsl(var(--accent-warning))]"
        >
          <div className="flex items-center gap-2 font-medium">
            <AlertCircle size={14} aria-hidden="true" />
            <span>{describeCachedListing(listingRefreshFailure.cachedAt)}</span>
          </div>
          <p className="ml-5 text-xs opacity-80 break-words">
            Refreshing it from GitHub failed: {listingRefreshFailure.reason}
          </p>
        </div>
      )}

      {hasPrereleases && onShowPrereleasesChange && !(showProgressDetails && progress) && (
        <label className="mx-4 mb-3 flex w-fit cursor-pointer items-center gap-2 text-sm text-[hsl(var(--text-secondary))]">
          <input
            type="checkbox"
            checked={showPrereleases}
            onChange={(event) => onShowPrereleasesChange(event.target.checked)}
            className="h-4 w-4 accent-[hsl(var(--accent-success))] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[hsl(var(--accent-success))]"
          />
          Show pre-releases
        </label>
      )}

      {showProgressDetails && progress ? (
        <ProgressDetailsView
          appId={appId}
          progress={progress}
          installingVersion={installingVersion}
          showCompletedItems={showCompletedItems}
          onToggleCompletedItems={onToggleCompletedItems}
          onBackToList={onBackToList}
          onOpenLogPath={onOpenLogPath}
        />
      ) : isLoading ? (
        <div className="flex items-center justify-center py-12 px-4">
          <Loader2 size={32} className="text-[hsl(var(--text-muted))] animate-spin" />
        </div>
      ) : filteredVersions.length === 0 ? (
        <div className="flex flex-col items-center justify-center py-12 px-4 text-[hsl(var(--text-muted))]">
          <AlertCircle size={48} className="mb-3" />
          {listingError ? (
            <>
              <p>Could not list the versions</p>
              <p className="text-sm mt-1 max-w-xl text-center break-words">{listingError}</p>
            </>
          ) : (
            <>
              <p>No versions available</p>
              <p className="text-sm mt-1">Try adjusting the filters above</p>
            </>
          )}
        </div>
      ) : (
        <div className="space-y-3">
          {filteredVersions.map((release) => {
            const isInstalled = installedVersions.includes(release.tagName);
            const isInstalling = installingVersion === release.tagName;
            const currentProgress = isInstalling ? progress : null;
            const hasError = errorVersion === release.tagName;

            return (
              <VersionListItem
                appId={appId}
                key={release.tagName}
                release={release}
                torchInstalledConfig={torchInstalledConfigs.find((config) => config.tag === release.tagName)}
                torchVerified={torchVerifiedRuntimes.filter((record) => record.tag === release.tagName)}
                isInstalled={isInstalled}
                isInstalling={isInstalling}
                progress={currentProgress}
                hasError={hasError}
                errorMessage={errorMessage}
                isHovered={hoveredTag === release.tagName}
                isCancelHovered={isInstalling && cancelHoverTag === release.tagName}
                installNetworkStatus={installNetworkStatus}
                failedLogPath={stickyFailedTag === release.tagName ? stickyFailedLogPath : null}
                onInstall={() => onInstallVersion(release.tagName)}
                onInspectTorchProbe={appId === 'torch' && isInstalled ? () => onInspectTorchProbe?.(release.tagName) : undefined}
                onRemove={() => onRemoveVersion(release.tagName).catch((error: unknown) => {
                  onReportRemoveError(release.tagName, error);
                })}
                onCancel={onCancelInstallation}
                onOpenUrl={onOpenReleaseLink}
                onOpenLogPath={onOpenLogPath}
                onHoverStart={() => onSetHoveredTag(release.tagName)}
                onHoverEnd={() => onSetHoveredTag(null)}
                onCancelMouseEnter={() => onSetCancelHoverTag(release.tagName)}
                onCancelMouseLeave={() => onSetCancelHoverTag(null)}
              />
            );
          })}
        </div>
      )}
    </div>
  );
}

/** The heading of a version list that is the cached one. */
function describeCachedListing(cachedAt: string | null): string {
  // The backend saves no time for a listing it never saved: what a failed
  // refresh found before it stopped.
  if (cachedAt === null) {
    return 'Showing the versions found before the refresh stopped';
  }
  const fetched = new Date(cachedAt);
  if (Number.isNaN(fetched.getTime())) {
    return 'Showing the saved version list';
  }
  return `Showing the version list saved ${fetched.toLocaleString()}`;
}
