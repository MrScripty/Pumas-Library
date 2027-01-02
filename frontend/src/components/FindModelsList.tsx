/**
 * The Find models results: one calm row per search result, with the search's
 * progress, failure or notice above them, or its empty state.
 */

import { useState } from 'react';
import { Search } from 'lucide-react';
import type { RemoteModelInfo } from '../types/apps';
import type { DownloadStatus } from '../hooks/modelDownloadState';
import { FindModelRow } from './FindModelRow';
import type { RowEngineInfo } from './LocalModelRow';
import { getRemoteDownloadArtifactLabel, getRemoteDownloadOptions } from './RemoteModelListItemState';
import { EmptyState } from './ui';

interface FindModelsListProps {
  models: RemoteModelInfo[];
  isLoading: boolean;
  error: string | null;
  /** Why the results are only models Pumas has seen before. */
  notice?: string | null;
  searchQuery: string;
  downloadStatusByRepo: Record<string, DownloadStatus>;
  downloadErrors: Record<string, string>;
  hydratingRepoIds: Set<string>;
  hydratedRepoIds?: Set<string>;
  hydrationErrors?: Record<string, string>;
  onHydrateModelDetails?: (model: RemoteModelInfo) => Promise<void>;
  onStartDownload: (model: RemoteModelInfo, quant?: string | null, filenames?: string[] | null) => Promise<void>;
  onCancelDownload: (downloadKey: string) => Promise<void>;
  onPauseDownload: (downloadKey: string) => Promise<void>;
  onResumeDownload: (downloadKey: string) => Promise<void>;
  onOpenUrl: (url: string) => void;
  onSearchDeveloper?: (developer: string) => void;
  onClearFilters?: () => void;
  selectedKind: string;
  onHfAuthClick?: () => void;
  isCachedSearch?: boolean;
  /** How an engine is named and drawn, as on Library rows. */
  engineInfo?: (provider: string) => RowEngineInfo;
}

/** Every tracked download of one repository; the first is the one the row controls. */
function findDownloadsForRepo(
  downloadStatusByRepo: Record<string, DownloadStatus>,
  repoId: string
): Array<[string, DownloadStatus]> {
  const matches = Object.entries(downloadStatusByRepo).filter(
    ([key, status]) => (status.repoId ?? key) === repoId
  );
  if (downloadStatusByRepo[repoId] && !matches.some(([key]) => key === repoId)) {
    matches.unshift([repoId, downloadStatusByRepo[repoId]]);
  }
  return matches;
}

export function FindModelsList({
  models,
  isLoading,
  error,
  notice = null,
  searchQuery,
  downloadStatusByRepo,
  downloadErrors,
  hydratingRepoIds,
  hydratedRepoIds,
  hydrationErrors,
  onHydrateModelDetails,
  onStartDownload,
  onCancelDownload,
  onPauseDownload,
  onResumeDownload,
  onOpenUrl,
  onSearchDeveloper,
  onClearFilters,
  selectedKind,
  onHfAuthClick,
  isCachedSearch = false,
  engineInfo,
}: FindModelsListProps) {
  const [openMenuRepoId, setOpenMenuRepoId] = useState<string | null>(null);
  // File groups chosen per repository in the download menu's multi-select.
  const [selectedGroups, setSelectedGroups] = useState<Record<string, Set<string>>>({});

  const status = (
    <>
      {isLoading && (
        <p className="note" role="status">
          <Search className="i xs" aria-hidden="true" />{' '}
          {isCachedSearch ? 'Searching cached details...' : 'Searching Hugging Face...'}
        </p>
      )}
      {error && <div className="message error" role="alert">{error}</div>}
      {notice && <p className="note" role="status">{notice}</p>}
    </>
  );

  if (models.length === 0 && (isLoading || error)) return status;

  if (models.length === 0) {
    return (
      <>
        {status}
        <EmptyState
          icon={<Search />}
          message={isCachedSearch ? 'No retained public details match this search.' : !searchQuery.trim()
            ? 'Type to search Hugging Face models.'
            : notice ? 'No saved models match your search.' : 'No Hugging Face models match your search.'}
          action={(searchQuery.trim() || selectedKind !== 'all') && onClearFilters ? {
            label: 'Clear filters',
            onClick: onClearFilters,
          } : undefined}
        />
      </>
    );
  }

  return (
    <>
      {status}
      <ul className="list results" aria-label="Hugging Face models">
        {models.map((model) => {
          const repoDownloads = findDownloadsForRepo(downloadStatusByRepo, model.repoId);
          const [downloadKey, downloadStatus] = repoDownloads[0] ?? [model.repoId, undefined];
          const downloadOptions = getRemoteDownloadOptions(model);
          const activeArtifactLabels = [...new Set(
            repoDownloads
              .map(([, status]) => getRemoteDownloadArtifactLabel(status, downloadOptions))
              .filter((label): label is string => Boolean(label))
          )];
          return (
            <FindModelRow
              key={model.repoId}
              model={model}
              downloadKey={downloadKey}
              downloadStatus={downloadStatus}
              activeArtifactLabels={activeArtifactLabels}
              modelError={downloadErrors[downloadKey] ?? downloadErrors[model.repoId]}
              isHydratingDetails={hydratingRepoIds.has(model.repoId)}
              hasHydratedDetails={hydratedRepoIds?.has(model.repoId) ?? false}
              hydrationError={hydrationErrors?.[model.repoId]}
              isCached={isCachedSearch}
              isMenuOpen={openMenuRepoId === model.repoId}
              selectedGroups={selectedGroups[model.repoId] ?? new Set<string>()}
              onToggleMenu={() => setOpenMenuRepoId((prev) => (prev === model.repoId ? null : model.repoId))}
              onCloseMenu={() => setOpenMenuRepoId(null)}
              onToggleGroup={(label) => {
                setSelectedGroups((prev) => {
                  const current = new Set(prev[model.repoId] ?? []);
                  if (current.has(label)) current.delete(label);
                  else current.add(label);
                  return { ...prev, [model.repoId]: current };
                });
              }}
              onClearSelection={() => {
                setSelectedGroups((prev) => {
                  const next = { ...prev };
                  delete next[model.repoId];
                  return next;
                });
              }}
              onHydrateModelDetails={onHydrateModelDetails}
              onStartDownload={onStartDownload}
              onCancelDownload={onCancelDownload}
              onPauseDownload={onPauseDownload}
              onResumeDownload={onResumeDownload}
              onOpenUrl={onOpenUrl}
              onSearchDeveloper={onSearchDeveloper}
              onHfAuthClick={onHfAuthClick}
              engineInfo={engineInfo}
            />
          );
        })}
      </ul>
    </>
  );
}
