/**
 * The library workspace: the Library view and the Find models view share the
 * download, import and conversion state this component owns, so a download
 * started in Find models shows in the library at once.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { CloudDownload, Folder, Layers, Search, Database, KeyRound, Download, Wrench, RefreshCw } from 'lucide-react';
import type { ModelCategory, ModelInfo, RemoteModelInfo, RemoteSearchSource } from '../types/apps';
import type { RouterProfileSyncStatus, ServedModelStatus, ServingEndpointStatus } from '../types/api-serving';
import type { ServingControlObservation } from '../hooks/useServingStatus';
import { useDownloadCompletionRefresh } from '../hooks/useDownloadCompletionRefresh';
import { useExistingLibraryChooser } from '../hooks/useExistingLibraryChooser';
import { useHfAuthPrompt } from '../hooks/useHfAuthPrompt';
import { useRemoteModelSearch } from '../hooks/useRemoteModelSearch';
import { useModelDownloads } from '../hooks/useModelDownloads';
import { useModelImportPicker } from '../hooks/useModelImportPicker';
import { useModelLibraryActions } from '../hooks/useModelLibraryActions';
import { useNetworkStatus } from '../hooks/useNetworkStatus';
import type { ModelLibraryDiagnostics, ModelLibraryLoadStatus } from '../hooks/useModels';
import { modelCategoryLabel } from '../utils/modelCategories';
import { applyRecoveryRefusals } from '../utils/recoveryRefusals';
import { ModelLibraryStatusNotice } from './ModelLibraryStatusNotice';
import { LocalModelsList } from './LocalModelsList';
import { projectServingState } from './modelServingState';
import type { RowEngineInfo } from './LocalModelRow';
import { RetainedDownloadFailures } from './RetainedDownloadFailures';
import { FindModelsList } from './FindModelsList';
import { S3LeftoverNotice } from './S3LeftoverNotice';
import { S3ModelImportDialog } from './S3ModelImportDialog';
import { ModelImportDialog } from './ModelImportDialog';
import { ModelConversionDialog, formatConversionDirection } from './ModelConversionDialog';
import { LibraryMaintenanceView } from './LibraryMaintenanceView';
import { LibraryFilterMenu, type LibraryFilterGroup } from './LibraryFilterMenu';
import { LibraryImportMenu } from './LibraryImportMenu';
import { Tooltip } from './ui';
import { HuggingFaceAuthDialog } from './HuggingFaceAuthDialog';
import { GitHubTokenDialog } from './GitHubTokenDialog';
import { NetworkStatusBanner } from './NetworkStatusBanner';
import {
  buildDownloadingModels,
  filterLocalModelGroups,
  isAuthRequiredError,
  mergeLocalModelGroups,
  sortAndFilterRemoteResults,
} from './ModelManagerUtils';
import { startRemoteModelDownload } from './ModelManagerRemoteDownload';
import { DownloadVolumeSelect } from './DownloadVolumeSelect';
import { PRIMARY_VOLUME_ID } from '../hooks/useLibraryVolumes';
import { modelsAPI } from '../api/models';
import { categoryIcon } from './calm/kinds';
import { formatGb } from './calm/format';
import type { LibraryFilter } from './calm/navigation';
import type { RuntimeInstallFailureView, RuntimeInstallView } from './RuntimeInstallRow';

export type ModelWorkspaceMode = 'library' | 'maintenance' | 'discover';

export interface ModelManagerProps {
  modelGroups: ModelCategory[];
  libraryLoadStatus: ModelLibraryLoadStatus;
  /** Failure reasons and cache provenance from useModels. */
  libraryDiagnostics?: ModelLibraryDiagnostics;
  starredModels: Set<string>;
  excludedModels: Set<string>;
  onToggleStar: (modelId: string) => void;
  onToggleLink: (modelId: string) => void;
  selectedAppId: string | null;
  servedModels?: ServedModelStatus[];
  routerProfiles?: RouterProfileSyncStatus[];
  servingControlObservation?: ServingControlObservation;
  servingEndpoint?: ServingEndpointStatus | null;
  onAddModels?: () => void;
  onOpenModelsRoot?: () => void;
  onServeModel?: (model: ModelInfo) => void;
  /** Callback when models are imported to refresh the list */
  onModelsImported?: () => Promise<void> | void;
  /** Active version tag for link health check */
  activeVersion?: string | null;
  onChooseExistingLibrary?: () => Promise<void> | void;
  /** Runtime installations in progress, listed with the downloads. */
  runtimeInstalls?: readonly RuntimeInstallView[];
  /** Failed runtime install attempts, listed with the downloads until dismissed. */
  runtimeInstallFailures?: readonly RuntimeInstallFailureView[];
  /** Opens a runtime's version manager, where its install's progress is. */
  onOpenRuntimeInstall?: (appId: string) => void;
  /** Asks the backend to forget a failed attempt; resolves to the reason it did not. */
  onDismissRuntimeInstallFailure?: (appId: string, startedAt: string) => Promise<string | null>;
  /** Why the runtime install list could not be read again, if it could not. */
  runtimeInstallsError?: string | null;
}

interface ModelWorkspaceProps extends ModelManagerProps {
  mode: ModelWorkspaceMode;
  /** Library search, owned by the title bar. */
  searchQuery: string;
  filter: LibraryFilter;
  onFilterChange: (filter: LibraryFilter) => void;
  onShowDiscover: () => void;
  /** Opens the library maintenance page. */
  onShowMaintenance: () => void;
  /** Returns from library maintenance to the library. */
  onShowLibrary: () => void;
  engineInfo: (provider: string) => RowEngineInfo;
  renderStopControl?: (model: ModelInfo, served: ServedModelStatus) => ReactNode;
}

/** Names a filter no listed option matches, such as a kind no visible model has. */
function describeLibraryFilter(filter: LibraryFilter): string {
  if (typeof filter === 'object') {
    return modelCategoryLabel(filter.kind);
  }
  return filter === 'running' ? 'Running' : filter === 'downloads' ? 'Downloading' : 'All';
}

export function ModelManager({
  mode,
  searchQuery,
  filter,
  onFilterChange,
  onShowDiscover,
  onShowMaintenance,
  onShowLibrary,
  engineInfo,
  renderStopControl,
  modelGroups,
  libraryLoadStatus,
  libraryDiagnostics,
  starredModels,
  excludedModels,
  onToggleStar,
  onToggleLink,
  selectedAppId,
  servedModels = [],
  routerProfiles = [],
  servingControlObservation = { kind: 'known', rows: [] },
  onOpenModelsRoot,
  onServeModel,
  onModelsImported,
  activeVersion,
  onChooseExistingLibrary,
  runtimeInstalls = [],
  runtimeInstallFailures = [],
  onOpenRuntimeInstall,
  onDismissRuntimeInstallFailure,
  runtimeInstallsError = null,
}: ModelWorkspaceProps) {
  const [showS3Import, setShowS3Import] = useState(false);
  const [isGitHubTokenOpen, setIsGitHubTokenOpen] = useState(false);
  const [downloadVolumeId, setDownloadVolumeId] = useState(PRIMARY_VOLUME_ID);
  const [remoteSearchSource, setRemoteSearchSource] = useState<RemoteSearchSource>('huggingface');
  const [remoteQuery, setRemoteQuery] = useState('');
  const [selectedKind, setSelectedKind] = useState('all');
  const [conversionModel, setConversionModel] = useState<ModelInfo | null>(null);
  const libraryRegionRef = useRef<HTMLDivElement>(null);
  const maintenanceButtonRef = useRef<HTMLButtonElement>(null);
  // Set when Back leaves library maintenance, so focus lands on the control that opened it.
  const returnFocusToMaintenanceRef = useRef(false);
  const conversionDirection = formatConversionDirection(conversionModel?.primaryFormat);
  const { chooseExistingLibrary, isChoosingExistingLibrary } = useExistingLibraryChooser({ onChooseExistingLibrary });
  const isDownloadMode = mode === 'discover';

  // The list's scroll position (and the filter it was for) while maintenance
  // shows, restored on the way back.
  const libraryScrollRef = useRef<{ top: number; filter: LibraryFilter }>({ top: 0, filter });
  const previousModeRef = useRef(mode);

  useEffect(() => {
    const region = libraryRegionRef.current;
    const previousMode = previousModeRef.current;
    previousModeRef.current = mode;
    if (mode === 'maintenance' && region) {
      // The page shares the library's scroll region; it opens at its top.
      region.scrollTop = 0;
    }
    // Every way back to the same list (Back, the rail, a search) returns to
    // where it was; a different filter (the Downloads button) starts at the top.
    if (mode === 'library' && previousMode === 'maintenance' && region) {
      const saved = libraryScrollRef.current;
      region.scrollTop = saved.filter === filter ? saved.top : 0;
    }
    if (mode === 'library' && returnFocusToMaintenanceRef.current) {
      returnFocusToMaintenanceRef.current = false;
      // The wrench was on screen at that position when it opened the page.
      maintenanceButtonRef.current?.focus({ preventScroll: true });
    }
  }, [mode, filter]);

  const {
    downloadStatusByRepo,
    downloadErrors,
    downloadListError,
    refreshDownloads,
    startDownload,
    cancelDownload,
    pauseDownload,
    resumeDownload,
    setDownloadErrors,
  } = useModelDownloads();

  const downloadingModels = useMemo(() => buildDownloadingModels(downloadStatusByRepo), [downloadStatusByRepo]);
  const localModelGroups = useMemo(
    () => mergeLocalModelGroups(modelGroups, downloadingModels),
    [modelGroups, downloadingModels]
  );

  const {
    results: remoteResults,
    kinds: remoteKinds,
    error: remoteError,
    notice: remoteNotice,
    isLoading: isRemoteLoading,
    hydratingRepoIds,
    hydratedRepoIds,
    hydrationErrors,
    hydrateModelDetails,
    refreshDownloadDetails,
    isCachedSearch,
    refresh: refreshRemoteSearch,
    canRefresh: canRefreshRemoteSearch,
  } = useRemoteModelSearch({
    enabled: isDownloadMode,
    searchQuery: remoteQuery,
    source: remoteSearchSource,
  });

  const {
    closeImportDialog,
    completeImport,
    importPaths,
    openImportPicker,
    pickerError,
    isPicking,
    showImportDialog,
  } = useModelImportPicker({ onModelsImported });

  const { isOffline, isRateLimited, successRate, circuitBreakerRejections } = useNetworkStatus();
  const {
    clearRecoveryRefusal,
    expandedRelated,
    deletionStateByModelId,
    handleDeleteModel,
    handleRecoverPartialDownload,
    handleToggleRelated,
    openRemoteUrl,
    recoveringPartialModelIds,
    recoveryRefusals,
    relatedModelsById,
  } = useModelLibraryActions({ onModelsImported, setDownloadErrors, startDownload });
  // Checking a row again forgets what its last resume was refused with and
  // asks the backend afresh.
  const checkRecoveryAgain = useCallback((modelId: string) => {
    clearRecoveryRefusal(modelId);
    setDownloadErrors((prev) => {
      if (!prev[modelId]) return prev;
      const next = { ...prev };
      delete next[modelId];
      return next;
    });
    return onModelsImported?.();
  }, [clearRecoveryRefusal, onModelsImported, setDownloadErrors]);
  const { closeHfAuth, isHfAuthOpen, openHfAuth } = useHfAuthPrompt({ downloadErrors, isAuthRequiredError });
  // A finished download changes which choices the library holds; ask again.
  useDownloadCompletionRefresh({ downloadStatusByRepo, onModelsImported, onReposDownloaded: refreshDownloadDetails });

  const libraryModels = useMemo(
    () => localModelGroups.flatMap((group) => group.models).filter((model) => model.provenance !== 'activity'),
    [localModelGroups]
  );
  const totalModels = libraryModels.length;
  const diskBytes = useMemo(
    () => libraryModels.reduce((sum, model) => sum + (model.isDownloading || model.filesMissing ? 0 : (model.size ?? 0)), 0),
    [libraryModels]
  );
  const integrityIssueCount = libraryModels.filter((model) => model.hasIntegrityIssue).length;

  const filteredGroups = useMemo(
    () => filterLocalModelGroups(
      applyRecoveryRefusals(localModelGroups, recoveryRefusals),
      searchQuery,
      'all'
    ),
    [localModelGroups, recoveryRefusals, searchQuery]
  );
  const serving = useMemo(
    () => projectServingState(servedModels, routerProfiles, servingControlObservation),
    [routerProfiles, servedModels, servingControlObservation]
  );
  const visibleModels = filteredGroups.flatMap((group) => group.models);
  const runningCount = visibleModels.filter((model) => serving.loadedById.has(model.id) || serving.loadingIds.has(model.id)).length;
  const downloadCount =
    visibleModels.filter((model) => model.isDownloading || model.provenance === 'activity').length +
    runtimeInstalls.length;
  // A failed runtime install is listed in Downloads (with its reason) but is
  // not a download in progress, so it shows the filter without counting.
  const listedRuntimeFailureCount = onDismissRuntimeInstallFailure ? runtimeInstallFailures.length : 0;
  // Runtime installs do not depend on the library: the Downloads view lists
  // them while the library loads or a search matches no model.
  const listsRuntimeInstalls = filter === 'downloads'
    && runtimeInstalls.length + listedRuntimeFailureCount > 0;
  const filterGroups: LibraryFilterGroup[] = [
    {
      label: 'Show',
      options: [
        { filter: 'all', label: 'All', count: visibleModels.length, icon: <Layers className="i sm" aria-hidden="true" /> },
        { filter: 'running', label: 'Running', count: runningCount, icon: <span className="live" aria-hidden="true" /> },
        ...(downloadCount > 0 || listedRuntimeFailureCount > 0 || filter === 'downloads'
          ? [{ filter: 'downloads' as const, label: 'Downloading', count: downloadCount, icon: <Download className="i sm" aria-hidden="true" /> }]
          : []),
      ],
    },
    {
      label: 'Kind',
      options: filteredGroups.map((group) => {
        const Icon = categoryIcon(group.category);
        return {
          filter: { kind: group.category },
          label: modelCategoryLabel(group.category),
          count: group.models.length,
          icon: <Icon className="i sm" aria-hidden="true" />,
        };
      }),
    },
  ];

  const filteredRemoteResults = useMemo(
    () => sortAndFilterRemoteResults(remoteResults, selectedKind),
    [remoteResults, selectedKind]
  );

  const handleStartRemoteDownload = async (model: RemoteModelInfo, quant?: string | null, filenames?: string[] | null) => {
    if (isCachedSearch) {
      setDownloadErrors((previous) => ({ ...previous, [model.repoId]: 'Switch to Hugging Face search for current download details.' }));
      return;
    }
    await startRemoteModelDownload({
      filenames, model, quant, openHfAuth, setDownloadErrors, startDownload,
      volumeId: downloadVolumeId === PRIMARY_VOLUME_ID ? null : downloadVolumeId,
    });
  };

  const searchDeveloper = (developer: string) => {
    setRemoteQuery(developer);
    setSelectedKind('all');
    onShowDiscover();
  };

  const libraryView = (
    <>
      <div className="view-head">
        <div>
          <h1>Library</h1>
          <div className="sub">
            {libraryLoadStatus === 'ready'
              ? `${totalModels} model${totalModels === 1 ? '' : 's'}, ${formatGb(diskBytes)} on disk`
              : libraryLoadStatus === 'loading'
                ? 'Reading the library'
                : 'Count unavailable'}
          </div>
        </div>
        <div className="end">
          <LibraryFilterMenu
            filter={filter}
            onFilterChange={onFilterChange}
            groups={filterGroups}
            describeFilter={describeLibraryFilter}
          />
          <LibraryImportMenu
            onImportFiles={() => void openImportPicker()}
            onImportFromS3={() => setShowS3Import(true)}
            isChoosingFiles={isPicking}
          />
          {onOpenModelsRoot && (
            <Tooltip content="Open the library folder" position="bottom" labelsTrigger>
              <button type="button" className="btn quiet icon" onClick={onOpenModelsRoot}>
                <Folder className="i sm" aria-hidden="true" />
              </button>
            </Tooltip>
          )}
          <Tooltip content="Library maintenance" position="bottom" labelsTrigger>
            <button
              ref={maintenanceButtonRef}
              type="button"
              className="btn quiet icon"
              onClick={() => {
                // Read before the switch; hiding the list clamps the region's scroll.
                libraryScrollRef.current = { top: libraryRegionRef.current?.scrollTop ?? 0, filter };
                onShowMaintenance();
              }}
            >
              <Wrench className="i sm" aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>

      {isPicking && <p role="status" className="note">Choosing model files…</p>}
      {pickerError && (
        <div className="message error">
          <p role="alert" style={{ margin: 0 }}>{pickerError}</p>
          <button type="button" className="btn quiet" onClick={() => void openImportPicker()} disabled={isPicking}>
            Retry model selection
          </button>
        </div>
      )}

      <S3LeftoverNotice refreshKey={`${mode} ${String(showS3Import)}`} onReview={() => setShowS3Import(true)} />
      <RetainedDownloadFailures
        downloads={downloadStatusByRepo}
        onResolved={async () => {
          await refreshDownloads();
          await onModelsImported?.();
        }}
      />
      <ModelLibraryStatusNotice
        libraryLoadStatus={libraryLoadStatus}
        diagnostics={libraryDiagnostics}
        hasVisibleModels={modelGroups.length > 0}
        downloadListError={downloadListError}
        onFinishRetainedImport={async (modelId) => {
          await modelsAPI.finishRetainedImport(modelId);
          await onModelsImported?.();
        }}
      />
      {integrityIssueCount > 0 && (
        <p className="message warn" role="status">
          Library integrity warning: {integrityIssueCount} model{integrityIssueCount === 1 ? ' has' : 's have'} duplicate artifact records for the same repository. Reconciliation keeps one visible entry and marks the issue.
        </p>
      )}
      {(libraryLoadStatus === 'ready' || localModelGroups.length > 0 || listsRuntimeInstalls) && (
        searchQuery.trim() && visibleModels.length === 0 && totalModels > 0 && !listsRuntimeInstalls ? (
          <p className="note">
            No models match “{searchQuery}”.{' '}
            <button type="button" className="btn quiet" onClick={() => { setRemoteQuery(searchQuery); onShowDiscover(); }}>
              <CloudDownload className="i sm" aria-hidden="true" />
              Search Hugging Face
            </button>
          </p>
        ) : (
          <LocalModelsList
            modelGroups={filteredGroups}
            filter={filter}
            servedModels={servedModels}
            routerProfiles={routerProfiles}
            servingControlObservation={servingControlObservation}
            starredModels={starredModels}
            excludedModels={excludedModels}
            onToggleStar={onToggleStar}
            onToggleLink={onToggleLink}
            selectedAppId={selectedAppId}
            totalModels={totalModels}
            hasFilters={Boolean(searchQuery.trim()) || filter !== 'all'}
            onClearFilters={() => onFilterChange('all')}
            relatedModelsById={relatedModelsById}
            expandedRelated={expandedRelated}
            onToggleRelated={handleToggleRelated}
            onOpenRelatedUrl={openRemoteUrl}
            onPauseDownload={pauseDownload}
            onResumeDownload={resumeDownload}
            onCancelDownload={cancelDownload}
            onRecoverPartialDownload={handleRecoverPartialDownload}
            onCheckRecoveryAgain={checkRecoveryAgain}
            recoveringPartialModelIds={recoveringPartialModelIds}
            downloadErrors={downloadErrors}
            onDeleteModel={handleDeleteModel}
            deletionStateByModelId={deletionStateByModelId}
            onConvertModel={setConversionModel}
            onServeModel={onServeModel}
            renderStopControl={renderStopControl}
            engineInfo={engineInfo}
            onChooseExistingLibrary={onChooseExistingLibrary ? chooseExistingLibrary : undefined}
            isChoosingExistingLibrary={isChoosingExistingLibrary}
            runtimeInstalls={runtimeInstalls}
            runtimeInstallFailures={runtimeInstallFailures}
            onOpenRuntimeInstall={onOpenRuntimeInstall}
            onDismissRuntimeInstallFailure={onDismissRuntimeInstallFailure}
            runtimeInstallsError={runtimeInstallsError}
          />
        )
      )}

    </>
  );

  const maintenanceView = (
    <LibraryMaintenanceView
      isShown={mode === 'maintenance'}
      activeVersion={activeVersion}
      onModelsImported={onModelsImported}
      runsModels={Boolean(onServeModel)}
      onOpenRuntimeInstall={onOpenRuntimeInstall}
      onBack={() => {
        returnFocusToMaintenanceRef.current = true;
        onShowLibrary();
      }}
    />
  );

  const discoverView = (
    <>
      <div className="view-head">
        <div>
          <h1>Find models</h1>
          <div className="sub">Search Hugging Face. Downloads go to your library and can resume later.</div>
        </div>
        <div className="end">
          <DownloadVolumeSelect volumeId={downloadVolumeId} onChange={setDownloadVolumeId} />
          <button type="button" className="btn quiet" onClick={openHfAuth}>
            <KeyRound className="i sm" aria-hidden="true" />
            Hugging Face sign-in
          </button>
          <button type="button" className="btn quiet" onClick={() => setIsGitHubTokenOpen(true)}>
            <KeyRound className="i sm" aria-hidden="true" />
            GitHub token
          </button>
        </div>
      </div>
      <NetworkStatusBanner
        isOffline={isOffline}
        isRateLimited={isRateLimited}
        successRate={successRate}
        circuitBreakerRejections={circuitBreakerRejections}
      />
      <label className="search" style={{ margin: '0 0 12px', maxWidth: 560, height: 38 }}>
        <Search className="i sm" aria-hidden="true" />
        <span className="sr">{remoteSearchSource === 'cached' ? 'Search cached model details' : 'Search Hugging Face'}</span>
        <input
          type="search"
          value={remoteQuery}
          placeholder={remoteSearchSource === 'cached' ? 'Browse or search cached details' : 'Search Hugging Face models'}
          onChange={(event) => setRemoteQuery(event.target.value)}
        />
      </label>
      <div className="filters" role="toolbar" aria-label="Search options">
        <button
          type="button"
          className="chip"
          aria-pressed={remoteSearchSource === 'huggingface'}
          onClick={() => {
            setRemoteSearchSource('huggingface');
            if (remoteQuery.trim().startsWith('cache:')) {
              setRemoteQuery(remoteQuery.trim().slice(6));
            }
          }}
        >
          <CloudDownload className="i sm" aria-hidden="true" />
          <span className="w">Hugging Face</span>
        </button>
        <button
          type="button"
          className="chip"
          aria-pressed={remoteSearchSource === 'cached'}
          onClick={() => setRemoteSearchSource('cached')}
        >
          <Database className="i sm" aria-hidden="true" />
          <span className="w">Saved details (offline)</span>
        </button>
        {remoteSearchSource === 'huggingface' && (
          <button
            type="button"
            className="chip"
            disabled={!canRefreshRemoteSearch || isRemoteLoading}
            onClick={refreshRemoteSearch}
            title="Search Hugging Face again instead of reusing the saved result"
          >
            <RefreshCw className="i sm" aria-hidden="true" />
            <span className="w">Refresh</span>
          </button>
        )}
        {remoteKinds.length > 1 && <span className="rail-sep" style={{ width: 1, height: 22, margin: '4px 4px' }} />}
        {remoteKinds.length > 1 &&
          ['all', ...remoteKinds.filter((kind) => kind !== 'all')].map((kind) => (
            <button
              key={kind}
              type="button"
              className="chip"
              aria-pressed={selectedKind === kind}
              onClick={() => setSelectedKind(kind)}
            >
              {/* No symbol stands in for a kind, so its word stays at every width. */}
              <span>{kind === 'all' ? 'All kinds' : kind}</span>
            </button>
          ))}
      </div>
      {remoteSearchSource === 'cached' && (
        <p className="note">Saved Hugging Face observations, including ones seen with your token; they stay after sign-out. No live refresh. Current access and downloads require an online check.</p>
      )}
      <FindModelsList
        models={filteredRemoteResults}
        isLoading={isRemoteLoading}
        error={remoteError}
        notice={remoteNotice}
        searchQuery={remoteQuery}
        downloadStatusByRepo={downloadStatusByRepo}
        downloadErrors={downloadErrors}
        hydratingRepoIds={hydratingRepoIds}
        hydratedRepoIds={hydratedRepoIds}
        hydrationErrors={hydrationErrors}
        onHydrateModelDetails={hydrateModelDetails}
        onStartDownload={handleStartRemoteDownload}
        onCancelDownload={cancelDownload}
        onPauseDownload={pauseDownload}
        onResumeDownload={resumeDownload}
        onOpenUrl={openRemoteUrl}
        onSearchDeveloper={searchDeveloper}
        onClearFilters={() => {
          setRemoteQuery('');
          setSelectedKind('all');
        }}
        selectedKind={selectedKind}
        onHfAuthClick={openHfAuth}
        isCachedSearch={isCachedSearch}
        engineInfo={engineInfo}
      />
    </>
  );

  return (
    <>
      {showS3Import && <S3ModelImportDialog onClose={() => setShowS3Import(false)} onImported={onModelsImported} />}
      {showImportDialog && importPaths.length > 0 && (
        <ModelImportDialog importPaths={importPaths} onClose={closeImportDialog} onImportComplete={completeImport} />
      )}
      <HuggingFaceAuthDialog isOpen={isHfAuthOpen} onClose={closeHfAuth} />
      <GitHubTokenDialog isOpen={isGitHubTokenOpen} onClose={() => setIsGitHubTokenOpen(false)} />
      <div
        ref={libraryRegionRef}
        className="view"
        role="region"
        aria-label={isDownloadMode ? 'Find models' : mode === 'maintenance' ? 'Library maintenance' : 'Model library'}
        tabIndex={-1}
      >
        {isDownloadMode ? (
          discoverView
        ) : (
          // Both stay mounted while either shows, so a maintenance run (such as a
          // saved-source S3 import) keeps polling and refreshing the library
          // while the user watches the list, as it did when it sat below it.
          // Find models and engine pages unmount both, as before.
          <>
            <div hidden={mode === 'maintenance'}>{libraryView}</div>
            <div hidden={mode !== 'maintenance'}>{maintenanceView}</div>
          </>
        )}
      </div>
      {conversionModel && conversionDirection && (
        <ModelConversionDialog
          key={conversionModel.id}
          model={conversionModel}
          direction={conversionDirection}
          onClose={() => setConversionModel(null)}
          onCompleted={onModelsImported}
          restoreFocusFallbackRef={libraryRegionRef}
        />
      )}
    </>
  );
}
