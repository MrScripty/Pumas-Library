import type { RemoteModelInfo } from '../types/apps';
import type { DownloadStatus } from '../hooks/modelDownloadState';
import { RemoteModelSummary } from './RemoteModelSummary';
import { RemoteModelListItemActions } from './RemoteModelListItemActions';
import {
  formatDownloadRetryHint,
  getRemoteDownloadFlags,
  getRemoteDownloadOptions,
  getRemoteQuantLabels,
  getSelectedRemoteTotalBytes,
  hasExactDownloadDetails,
  hasRemoteFileGroups,
} from './RemoteModelListItemState';
import { ListItem } from './ui';
import { formatDownloadedBytes } from '../utils/formatters';

interface RemoteModelListItemProps {
  model: RemoteModelInfo;
  downloadKey: string;
  downloadStatus?: DownloadStatus;
  activeArtifactLabels?: string[];
  modelError?: string;
  isHydratingDetails: boolean;
  hasHydratedDetails?: boolean;
  hydrationError?: string;
  isMenuOpen: boolean;
  selectedGroups: Set<string>;
  onToggleMenu: () => void;
  onCloseMenu: () => void;
  onToggleGroup: (label: string) => void;
  onClearSelection: () => void;
  onHydrateModelDetails?: (model: RemoteModelInfo) => Promise<void>;
  onStartDownload: (model: RemoteModelInfo, quant?: string | null, filenames?: string[] | null) => Promise<void>;
  onCancelDownload: (downloadKey: string) => Promise<void>;
  onPauseDownload: (downloadKey: string) => Promise<void>;
  onResumeDownload: (downloadKey: string) => Promise<void>;
  onOpenUrl: (url: string) => void;
  onSearchDeveloper?: (developer: string) => void;
  onHfAuthClick?: () => void;
}

export function RemoteModelListItem({
  model,
  downloadKey,
  downloadStatus,
  activeArtifactLabels = [],
  modelError,
  isHydratingDetails,
  hasHydratedDetails = false,
  hydrationError,
  isMenuOpen,
  selectedGroups,
  onToggleMenu,
  onCloseMenu,
  onToggleGroup,
  onClearSelection,
  onHydrateModelDetails,
  onStartDownload,
  onCancelDownload,
  onPauseDownload,
  onResumeDownload,
  onOpenUrl,
  onSearchDeveloper,
  onHfAuthClick,
}: RemoteModelListItemProps) {
  const flags = getRemoteDownloadFlags(downloadStatus);
  const retryHint = formatDownloadRetryHint(downloadStatus);
  // Without a known total there is no fraction: the ring waits and the
  // bytes and speed say how far it has come.
  const progressValue = flags.hasKnownTotal ? downloadStatus?.progress ?? 0 : 0;
  const progressDegrees = Math.min(360, Math.max(0, Math.round(progressValue * 360)));
  const progressLabel =
    flags.isDownloading && !flags.isQueued && !flags.hasKnownTotal
      ? formatDownloadedBytes(downloadStatus?.downloadedBytes, downloadStatus?.speed)
      : undefined;
  const hasExactDetails = hasHydratedDetails || hasExactDownloadDetails(model);
  const downloadOptions = hasHydratedDetails ? model.downloadOptions ?? [] : getRemoteDownloadOptions(model);
  const hasFileGroups = hasRemoteFileGroups(downloadOptions);
  const quantLabels = getRemoteQuantLabels(downloadOptions, hasFileGroups);
  const selectedTotalBytes = getSelectedRemoteTotalBytes(downloadOptions, selectedGroups);

  return (
    <ListItem>
      <div className="flex items-start justify-between gap-2 p-2">
        <RemoteModelSummary
          activeArtifactLabels={activeArtifactLabels}
          isHydratingDetails={isHydratingDetails}
          model={model}
          modelError={modelError}
          quantLabels={quantLabels}
          retryHint={retryHint}
          onHfAuthClick={onHfAuthClick}
          onSearchDeveloper={onSearchDeveloper}
        />

        <RemoteModelListItemActions
          downloadOptions={downloadOptions}
          flags={flags}
          hasExactDetails={hasExactDetails}
          hasFileGroups={hasFileGroups}
          isHydratingDetails={isHydratingDetails}
          isMenuOpen={isMenuOpen}
          hydrationError={hydrationError}
          model={model}
          downloadKey={downloadKey}
          progressDegrees={progressDegrees}
          progressLabel={progressLabel}
          selectedGroups={selectedGroups}
          selectedTotalBytes={selectedTotalBytes}
          onCancelDownload={onCancelDownload}
          onClearSelection={onClearSelection}
          onCloseMenu={onCloseMenu}
          onHydrateModelDetails={onHydrateModelDetails}
          onOpenUrl={onOpenUrl}
          onPauseDownload={onPauseDownload}
          onResumeDownload={onResumeDownload}
          onStartDownload={onStartDownload}
          onToggleGroup={onToggleGroup}
          onToggleMenu={onToggleMenu}
        />
      </div>
    </ListItem>
  );
}
