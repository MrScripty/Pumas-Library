/**
 * The library workspace: the Library view and the Find models view share the
 * download, import and conversion state this component owns, so a download
 * started in Find models shows in the library at once.
 */

import { useCallback, useMemo, useRef, useState, type ReactNode } from 'react';
import { CloudDownload, Folder, FolderOpen, Layers, Search, Database, KeyRound, Download } from 'lucide-react';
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
import { RemoteModelsList } from './RemoteModelsList';
import { S3ModelImportDialog } from './S3ModelImportDialog';
import { ModelImportDialog } from './ModelImportDialog';
import { ModelConversionDialog, formatConversionDirection } from './ModelConversionDialog';
import { LinkHealthStatus } from './LinkHealthStatus';
import { LibraryVolumesPanel } from './LibraryVolumesPanel';
import { MigrationReportsPanel } from './MigrationReportsPanel';
import { LibraryCompanionBackfillPanel } from './LibraryCompanionBackfillPanel';
import { SourceLookupPanel } from './SourceLookupPanel';
import { S3SavedSourcesPanel } from './S3SavedSourcesPanel';
import { GeneratedArtifactsPanel } from './GeneratedArtifactsPanel';
import { HuggingFaceAuthDialog } from './HuggingFaceAuthDialog';
import { NetworkStatusBanner } from './NetworkStatusBanner';
import {
  buildDownloadingModels,
  filterLocalModelGroups,
  isAuthRequiredError,
  mergeLocalModelGroups,
  sortAndFilterRemoteResults,
} from './ModelManagerUtils';
import { startRemoteModelDownload } from './ModelManagerRemoteDownload';
import { modelsAPI } from '../api/models';
import { categoryIcon } from './calm/kinds';
import { formatGb } from './calm/format';
import type { LibraryFilter } from './calm/navigation';
import type { RuntimeInstallView } from './RuntimeInstallRow';

export type ModelWorkspaceMode = 'library' | 'discover';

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
  /** Opens a runtime's version manager, where its install's progress is. */
  onOpenRuntimeInstall?: (appId: string) => void;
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
  engineInfo: (provider: string) => RowEngineInfo;
  renderStopControl?: (model: ModelInfo, served: ServedModelStatus) => ReactNode;
}

const CHIP_KEY = (filter: LibraryFilter) => (typeof filter === 'object' ? `kind:${filter.kind}` : filter);

function Chip({
  filter,
  current,
  label,
  count,
  icon,
  onSelect,
}: {
  filter: LibraryFilter;
  current: LibraryFilter;
  label: string;
  count: number;
  icon: ReactNode;
  onSelect: (filter: LibraryFilter) => void;
}) {
  const pressed = CHIP_KEY(filter) === CHIP_KEY(current);
  return (
    <button
      type="button"
      className="chip"
      aria-pressed={pressed}
      aria-label={`${label}, ${count}`}
      onClick={() => onSelect(filter)}
    >
      {icon}
      <span className="w">{label}</span>
      <span className="n" aria-hidden="true">{count}</span>
    </button>
  );
}

export function ModelManager({
  mode,
  searchQuery,
  filter,
  onFilterChange,
  onShowDiscover,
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
  onOpenRuntimeInstall,
  runtimeInstallsError = null,
}: ModelWorkspaceProps) {
  const [showS3Import, setShowS3Import] = useState(false);
  const [remoteSearchSource, setRemoteSearchSource] = useState<RemoteSearchSource>('huggingface');
  const [remoteQuery, setRemoteQuery] = useState('');
  const [selectedKind, setSelectedKind] = useState('all');
  const [conversionModel, setConversionModel] = useState<ModelInfo | null>(null);
  const libraryRegionRef = useRef<HTMLDivElement>(null);
  const conversionDirection = formatConversionDirection(conversionModel?.primaryFormat);
  const { chooseExistingLibrary, isChoosingExistingLibrary } = useExistingLibraryChooser({ onChooseExistingLibrary });
  const isDownloadMode = mode === 'discover';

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
    isLoading: isRemoteLoading,
    hydratingRepoIds,
    hydratedRepoIds,
    hydrationErrors,
    hydrateModelDetails,
    isCachedSearch,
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
  useDownloadCompletionRefresh({ downloadStatusByRepo, onModelsImported });

  const libraryModels = useMemo(
    () => localModelGroups.flatMap((group) => group.models).filter((model) => model.provenance !== 'activity'),
    [localModelGroups]
  );
  const totalModels = libraryModels.length;
  const diskBytes = useMemo(
    () => libraryModels.reduce((sum, model) => sum + (model.isDownloading ? 0 : (model.size ?? 0)), 0),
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
  // Runtime installs do not depend on the library: the Downloads view lists
  // them while the library loads or a search matches no model.
  const listsRuntimeInstalls = filter === 'downloads' && runtimeInstalls.length > 0;

  const filteredRemoteResults = useMemo(
    () => sortAndFilterRemoteResults(remoteResults, selectedKind),
    [remoteResults, selectedKind]
  );

  const handleStartRemoteDownload = async (model: RemoteModelInfo, quant?: string | null, filenames?: string[] | null) => {
    if (isCachedSearch) {
      setDownloadErrors((previous) => ({ ...previous, [model.repoId]: 'Switch to Hugging Face search for current download details.' }));
      return;
    }
    await startRemoteModelDownload({ filenames, model, quant, openHfAuth, setDownloadErrors, startDownload });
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
          <button
            type="button"
            className="btn"
            aria-label="Import models"
            onClick={() => void openImportPicker()}
            disabled={isPicking}
          >
            <FolderOpen className="i sm" aria-hidden="true" />
            Import
          </button>
          <button type="button" className="btn" onClick={() => setShowS3Import(true)}>
            <Database className="i sm" aria-hidden="true" />
            Import from S3
          </button>
          {onOpenModelsRoot && (
            <button type="button" className="btn quiet" onClick={onOpenModelsRoot}>
              <Folder className="i sm" aria-hidden="true" />
              Open folder
            </button>
          )}
          <button type="button" className="btn" onClick={onShowDiscover}>
            <CloudDownload className="i sm" aria-hidden="true" />
            Find models
          </button>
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

      <div className="filters" role="toolbar" aria-label="Show">
        <Chip filter="all" current={filter} label="All" count={visibleModels.length} icon={<Layers className="i sm" aria-hidden="true" />} onSelect={onFilterChange} />
        <Chip filter="running" current={filter} label="Running" count={runningCount} icon={<span className="live" aria-hidden="true" />} onSelect={onFilterChange} />
        {(downloadCount > 0 || filter === 'downloads') && (
          <Chip filter="downloads" current={filter} label="Downloading" count={downloadCount} icon={<Download className="i sm" aria-hidden="true" />} onSelect={onFilterChange} />
        )}
        {filteredGroups.map((group) => {
          const Icon = categoryIcon(group.category);
          return (
            <Chip
              key={group.category}
              filter={{ kind: group.category }}
              current={filter}
              label={modelCategoryLabel(group.category)}
              count={group.models.length}
              icon={<Icon className="i sm" aria-hidden="true" />}
              onSelect={onFilterChange}
            />
          );
        })}
      </div>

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
            onOpenRuntimeInstall={onOpenRuntimeInstall}
            runtimeInstallsError={runtimeInstallsError}
          />
        )
      )}

      <section className="section" aria-labelledby="library-maintenance" style={{ marginTop: 32 }}>
        <div className="sec-h">
          <h2 id="library-maintenance">Library maintenance</h2>
          <p>Links into engine folders, library volumes, migration reports, model card backfill, source lookups, saved S3 sources and generated files.</p>
        </div>
        <div className="panel" style={{ display: 'grid', gap: 12 }}>
          <LinkHealthStatus activeVersion={activeVersion} />
          <LibraryVolumesPanel />
          <MigrationReportsPanel />
          <LibraryCompanionBackfillPanel />
          <SourceLookupPanel onChanged={onModelsImported} />
          <S3SavedSourcesPanel onImported={onModelsImported} />
          <GeneratedArtifactsPanel />
        </div>
      </section>
    </>
  );

  const discoverView = (
    <>
      <div className="view-head">
        <div>
          <h1>Find models</h1>
          <div className="sub">Search Hugging Face. Downloads go to your library and can resume later.</div>
        </div>
        <div className="end">
          <button type="button" className="btn quiet" onClick={openHfAuth}>
            <KeyRound className="i sm" aria-hidden="true" />
            Hugging Face sign-in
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
              <span className="w">{kind === 'all' ? 'All kinds' : kind}</span>
            </button>
          ))}
      </div>
      {remoteSearchSource === 'cached' && (
        <p className="note">Saved public observations. No live refresh. Current access and downloads require an online check.</p>
      )}
      <RemoteModelsList
        models={filteredRemoteResults}
        isLoading={isRemoteLoading}
        error={remoteError}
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
      <div
        ref={libraryRegionRef}
        className="view"
        role="region"
        aria-label={isDownloadMode ? 'Find models' : 'Model library'}
        tabIndex={-1}
      >
        {isDownloadMode ? discoverView : libraryView}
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
