import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ModelInfo } from './types/apps';
import type { ServedModelStatus } from './types/api-serving';
import { getAppRunningState, getLauncherLatestVersion } from './components/AppShellState';
import { getHeaderStatusInfo, selectHeaderInstall } from './components/HeaderStatus';
import { ModelManager } from './components/ModelManager';
import { ModelImportDialog } from './components/ModelImportDialog';
import { ModelImportDropZone } from './components/ModelImportDropZone';
import { LocalOllamaNotice } from './components/LocalOllamaNotice';
import { OpenedVolumeBanner } from './components/OpenedVolumeBanner';
import { StatusNoticesBanner } from './components/StatusNoticesBanner';
import { EnginePage, type PresetSetup } from './components/calm/EnginePage';
import { MemoryBand, type MemoryPreview } from './components/calm/MemoryBand';
import { Rail } from './components/calm/Rail';
import { RunPanel } from './components/calm/RunPanel';
import { StopLoading } from './components/calm/StopLoading';
import { StopServedButton } from './components/calm/StopServedButton';
import { TitleBar } from './components/calm/TitleBar';
import { Toasts, useToasts } from './components/calm/Toasts';
import { projectEngines, type Engine } from './components/calm/engines';
import { AccessPage } from './components/calm/access/AccessPage';
import { CloudPage } from './components/calm/cloud/CloudPage';
import { SharingPage } from './components/calm/sharing/SharingPage';
import { RequestsPage } from './components/calm/requests/RequestsPage';
import { UsagePage } from './components/calm/usage/UsagePage';
import type { CalmView, EngineSetupNeed, LibraryFilter } from './components/calm/navigation';
import { useThemePreference } from './components/calm/useThemePreference';
import { useStatus } from './hooks/useStatus';
import { useDiskSpace } from './hooks/useDiskSpace';
import { useTorchProcess } from './hooks/useTorchProcess';
import { useModels } from './hooks/useModels';
import { useActiveModelDownload } from './hooks/useActiveModelDownload';
import { useAppImportDialog } from './hooks/useAppImportDialog';
import { useAppProcessActions } from './hooks/useAppProcessActions';
import { useAppStartupChecks } from './hooks/useAppStartupChecks';
import { useAppWindowActions } from './hooks/useAppWindowActions';
import { useLauncherUpdates } from './hooks/useLauncherUpdates';
import { useModelPreferences } from './hooks/useModelPreferences';
import { useRuntimeProfiles } from './hooks/useRuntimeProfiles';
import { useRuntimeProviders } from './hooks/useRuntimeProviders';
import { dismissRuntimeInstallFailure, useRuntimeInstalls } from './hooks/useRuntimeInstalls';
import type { RuntimeInstallFailureView, RuntimeInstallView } from './components/RuntimeInstallRow';
import { useSelectedAppVersions } from './hooks/useSelectedAppVersions';
import { useServingStatus } from './hooks/useServingStatus';
import type { AppIconState } from './types/apps';

interface RunTarget {
  model: ModelInfo;
  provider: Engine['provider'] | null;
  /** Start on this preset of `provider`. */
  profileId?: string | null;
}

/** A run waiting on a new preset of `provider`, made on its engine page. */
interface PendingPresetSetup {
  provider: Engine['provider'];
  request: number;
  /** The run panel and the view it was opened over, restored on save or cancel. */
  returnTarget: RunTarget;
  returnView: CalmView;
}

/** The calm desktop: title bar, rail, one main view, the run panel and the memory band. */
export default function InferencePluginsApp() {
  const [view, setView] = useState<CalmView>({ kind: 'library' });
  const [filter, setFilter] = useState<LibraryFilter>('all');
  const [query, setQuery] = useState('');
  const [runTarget, setRunTargetState] = useState<RunTarget | null>(null);
  // Focus returns to whatever opened the run panel when it closes.
  const runTriggerRef = useRef<HTMLElement | null>(null);
  const setRunTarget = useCallback((next: RunTarget | null) => {
    if (next) {
      runTriggerRef.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    } else {
      const trigger = runTriggerRef.current;
      runTriggerRef.current = null;
      if (trigger?.isConnected) {
        requestAnimationFrame(() => trigger.focus());
      }
    }
    setRunTargetState(next);
  }, []);
  const [presetSetup, setPresetSetup] = useState<PendingPresetSetup | null>(null);
  const presetSetupRequests = useRef(0);
  // The open setup's request, read after the awaited refresh below.
  const activePresetRequest = useRef<number | null>(null);
  useEffect(() => {
    activePresetRequest.current = presetSetup?.request ?? null;
  }, [presetSetup]);
  const [preview, setPreview] = useState<MemoryPreview | null>(null);
  const [versionManagerOpen, setVersionManagerOpen] = useState<Record<string, boolean>>({});
  const theme = useThemePreference();
  const { toasts, show: toast } = useToasts();

  const { status, systemResources, networkAvailable, modelLibraryLoaded, refetch: refetchStatus } = useStatus();
  const { diskSpacePercent, fetchDiskSpace } = useDiskSpace();
  const {
    checkLauncherUpdates,
    checkLauncherVersion,
    isCheckingLauncherUpdates,
    launcherUpdateAvailable,
    launcherUpdateState,
    openLauncherUpdate,
  } = useLauncherUpdates();
  const runningState = useMemo(() => getAppRunningState(status), [status]);
  const torch = useTorchProcess(runningState.torchRunning);
  const { modelGroups, libraryLoadStatus, libraryDiagnostics, scanModels, fetchModels } = useModels();
  const { activeDownload, activeDownloadCount, activeDownloadError } = useActiveModelDownload();
  const runtimeProfiles = useRuntimeProfiles();
  const servingStatus = useServingStatus();
  const { providers } = useRuntimeProviders();
  const { installs: runtimeInstalls, failures: runtimeInstallFailures, error: runtimeInstallsError } = useRuntimeInstalls();

  const selectedProvider = view.kind === 'engine' ? view.provider : null;
  const selectedAppId = selectedProvider
    ? (providers?.find((provider) => provider.provider === selectedProvider)?.app_id ?? null)
    : null;
  const { appVersions, installationProgress, installedVersionsByAppId } = useSelectedAppVersions(selectedAppId);
  const { excludedModels, linkError, starredModels, toggleLink, toggleStar } = useModelPreferences({ selectedAppId });
  const { closeWindow, minimizeWindow, openModelsRoot, chooseLibraryRoot } = useAppWindowActions();
  const { handleImportComplete, handleImportDialogClose, handlePathsDropped, importPaths, showImportDialog } =
    useAppImportDialog({ onImportComplete: fetchModels });
  const { handleLaunchApp, handleOpenLog, handleStopApp } = useAppProcessActions({
    torchRunning: runningState.torchRunning,
    launchTorch: torch.launchTorch,
    stopTorch: torch.stopTorch,
    torchLaunchLogPath: torch.launchLogPath,
    openTorchLogPath: torch.openLogPath,
    refetchStatus,
  });

  useAppStartupChecks({
    activeVersion: appVersions.activeVersion,
    checkLauncherVersion,
    fetchDiskSpace,
    refetchStatus,
  });

  // Processes the shell starts itself, outside runtime presets.
  const legacyIconStates = useMemo<Record<string, AppIconState>>(() => {
    const state = (running: boolean, starting: boolean, error: string | null): AppIconState =>
      starting ? 'starting' : running ? 'running' : error ? 'error' : 'offline';
    return {
      torch: state(runningState.torchRunning, torch.isStarting, torch.launchError),
    };
  }, [runningState, torch.isStarting, torch.launchError]);

  const engines = useMemo(
    () =>
      projectEngines({
        providers: providers ?? [],
        profiles: runtimeProfiles.profiles,
        statuses: runtimeProfiles.statuses,
        servedModels: servingStatus.servedModels,
        installedVersionsByAppId,
        legacyIconStates,
        theme: theme.resolved,
      }),
    [
      installedVersionsByAppId,
      legacyIconStates,
      providers,
      runtimeProfiles.profiles,
      runtimeProfiles.statuses,
      servingStatus.servedModels,
      theme.resolved,
    ]
  );
  const engineByProvider = useMemo(() => new Map(engines.map((engine) => [engine.provider, engine])), [engines]);
  const engineNames = useMemo(() => new Map(engines.map((engine) => [engine.provider, engine.name])), [engines]);
  // Runtime installs and failed attempts the backend reports, named by the
  // engine that opens them.
  const engineNamesFor = useCallback(
    (appId: string) => {
      const provider = providers?.find((candidate) => candidate.app_id === appId)?.provider ?? null;
      const engine = provider ? engineByProvider.get(provider) : undefined;
      return { provider, name: engine?.name ?? appId };
    },
    [engineByProvider, providers]
  );
  const runtimeInstallViews = useMemo<RuntimeInstallView[]>(
    () => runtimeInstalls.map((install) => ({ ...install, ...engineNamesFor(install.appId) })),
    [engineNamesFor, runtimeInstalls]
  );
  const runtimeInstallFailureViews = useMemo<RuntimeInstallFailureView[]>(
    () => runtimeInstallFailures.map((failure) => ({ ...failure, ...engineNamesFor(failure.appId) })),
    [engineNamesFor, runtimeInstallFailures]
  );
  const openRuntimeInstall = useCallback(
    (appId: string) => {
      const provider = providers?.find((candidate) => candidate.app_id === appId)?.provider;
      if (!provider) return;
      setVersionManagerOpen((current) => ({ ...current, [appId]: true }));
      setView({ kind: 'engine', provider });
    },
    [providers]
  );
  // "Install" or "Set up" on a run panel engine tile. A missing engine opens
  // its versions; a missing preset opens the engine's new-preset editor, and
  // saving or cancelling it returns to this run panel.
  const setUpEngine = useCallback(
    (provider: Engine['provider'], need: EngineSetupNeed) => {
      const appId = engineByProvider.get(provider)?.appId;
      if (need === 'install' || !runTarget) {
        setRunTarget(null);
        if (appId) setVersionManagerOpen((current) => ({ ...current, [appId]: true }));
        setView({ kind: 'engine', provider });
        return;
      }
      presetSetupRequests.current += 1;
      setPresetSetup({ provider, request: presetSetupRequests.current, returnTarget: runTarget, returnView: view });
      if (appId) setVersionManagerOpen((current) => ({ ...current, [appId]: false }));
      // Focus moves into the editor; it returns to the panel's opener once
      // the panel, reopened after the preset, closes.
      setRunTargetState(null);
      setView({ kind: 'engine', provider });
    },
    [engineByProvider, runTarget, setRunTarget, view]
  );
  const finishPresetSetup = useCallback(
    async (profileId: string | null) => {
      const setup = presetSetup;
      if (!setup) return;
      // The shell's engines must list the new preset before the panel offers it.
      if (profileId) await runtimeProfiles.refreshRuntimeProfiles();
      // The user may have left the engine page meanwhile.
      if (activePresetRequest.current !== setup.request) return;
      setPresetSetup(null);
      setView(setup.returnView);
      setRunTargetState(
        profileId ? { model: setup.returnTarget.model, provider: setup.provider, profileId } : setup.returnTarget
      );
    },
    [presetSetup, runtimeProfiles]
  );
  // Leaving the engine page abandons the preset setup.
  if (presetSetup && !(view.kind === 'engine' && view.provider === presetSetup.provider)) {
    setPresetSetup(null);
  }

  const libraryModels = useMemo(() => modelGroups.flatMap((group) => group.models), [modelGroups]);
  const modelNames = useMemo(() => new Map(libraryModels.map((model) => [model.id, model.name])), [libraryModels]);
  const nameOfModel = useCallback((modelId: string) => modelNames.get(modelId) ?? modelId, [modelNames]);
  const engineInfo = useCallback(
    (provider: string) => {
      const engine = engineByProvider.get(provider as Engine['provider']);
      return { name: engine?.name ?? provider, iconSrc: engine?.iconSrc ?? '' };
    },
    [engineByProvider]
  );

  const copy = useCallback(
    (text: string, what: string) => {
      void navigator.clipboard
        .writeText(text)
        .then(() => toast(`${what} copied.`))
        .catch(() => toast(`Could not copy the ${what.toLowerCase()}.`));
    },
    [toast]
  );

  const refreshServing = useCallback(() => {
    void Promise.all([runtimeProfiles.refreshRuntimeProfiles(), servingStatus.refreshServingStatus()]);
  }, [runtimeProfiles, servingStatus]);

  const renderStop = useCallback(
    (row: ServedModelStatus) => {
      const modelName = modelNames.get(row.model_id) ?? row.model_alias ?? row.model_id;
      const load = servingStatus.snapshot?.loads?.find(
        (candidate) => candidate.model_id === row.model_id && candidate.profile_id === row.profile_id
      );
      if (load) return <StopLoading load={load} modelName={modelName} />;
      if (row.load_state !== 'loaded' && row.load_state !== 'unloading') return <span />;
      return (
        <StopServedButton
          modelName={modelName}
          served={row}
          unload={servingStatus.snapshot?.unloads?.find(
            (candidate) => candidate.model_id === row.model_id && candidate.profile_id === row.profile_id
          )}
          failed={servingStatus.snapshot?.failed_unloads?.find(
            (candidate) => candidate.model_id === row.model_id && candidate.profile_id === row.profile_id
          )}
          nameOf={nameOfModel}
          profiles={runtimeProfiles.profiles}
          servedModels={servingStatus.servedModels}
          observation={servingStatus.controlObservation}
          onSettled={refreshServing}
        />
      );
    },
    [modelNames, nameOfModel, refreshServing, runtimeProfiles.profiles, servingStatus.controlObservation, servingStatus.snapshot, servingStatus.servedModels]
  );

  const navigate = useCallback((next: CalmView) => {
    setView(next);
  }, []);

  const focusModel = useCallback((modelId: string) => {
    setView({ kind: 'library' });
    setFilter((current) => (current === 'all' || current === 'running' ? current : 'all'));
    requestAnimationFrame(() => {
      const row = document.querySelector<HTMLElement>(`.row[data-model="${CSS.escape(modelId)}"]`);
      if (!row) return;
      row.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
      row.classList.remove('flash');
      // Restart the flash animation from its first frame.
      row.getBoundingClientRect();
      row.classList.add('flash');
    });
  }, []);

  // Escape closes the run panel.
  useEffect(() => {
    if (!runTarget) return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented) {
        setRunTarget(null);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [runTarget, setRunTarget]);

  const headerInstall = selectHeaderInstall(
    { appId: appVersions.appId, installingTag: appVersions.installingTag, installationProgress },
    runtimeInstalls
  );
  const headerStatus = getHeaderStatusInfo({
    appId: headerInstall.appId,
    activeModelDownload: activeDownload,
    activeModelDownloadCount: activeDownloadCount,
    activeModelDownloadError: activeDownloadError,
    installationProgress: headerInstall.installationProgress,
    installingTag: headerInstall.installingTag,
    modelLibraryLoaded,
    networkAvailable,
    runtimeInstallCount: runtimeInstalls.length,
  });
  const gateway = servingStatus.endpoint?.endpoint_mode === 'pumas_gateway' ? servingStatus.endpoint.endpoint_url ?? null : null;
  const engine = selectedProvider ? engineByProvider.get(selectedProvider) : undefined;
  const enginePresetSetup: PresetSetup | null =
    presetSetup && engine && presetSetup.provider === engine.provider
      ? {
          request: presetSetup.request,
          modelName: presetSetup.returnTarget.model.name,
          onSaved: (profileId) => void finishPresetSetup(profileId),
          onCancel: () => void finishPresetSetup(null),
        }
      : null;
  const legacy = (appId: string, running: boolean, busy: boolean) => ({
    running,
    busy,
    onStart: () => void handleLaunchApp(appId),
    onStop: () => void handleStopApp(appId),
    onOpenLog: () => void handleOpenLog(appId),
  });
  const legacyProcess =
    engine?.appId === 'torch'
      ? legacy('torch', runningState.torchRunning, torch.isStarting || torch.isStopping)
      : null;

  return (
    <div className="calm app calm-ground">
      <ModelImportDropZone onPathsDropped={handlePathsDropped} enabled={true} />
      {showImportDialog && importPaths.length > 0 && (
        <ModelImportDialog importPaths={importPaths} onClose={handleImportDialogClose} onImportComplete={handleImportComplete} />
      )}
      <TitleBar
        query={query}
        onQueryChange={(next) => {
          setQuery(next);
          if (view.kind !== 'library') setView({ kind: 'library' });
        }}
        searchPlaceholder="Search the library"
        status={headerStatus}
        gatewayUrl={gateway}
        onCopy={copy}
        downloadCount={activeDownloadCount + runtimeInstalls.length}
        onShowDownloads={() => {
          setView({ kind: 'library' });
          setFilter('downloads');
        }}
        isCheckingLauncherUpdates={isCheckingLauncherUpdates}
        launcherUpdateAvailable={launcherUpdateAvailable}
        launcherLatestVersion={getLauncherLatestVersion(launcherUpdateState)}
        onCheckLauncherUpdates={() => void checkLauncherUpdates()}
        onDownloadLauncherUpdate={() => void openLauncherUpdate()}
        themeLabel={theme.resolved === 'light' ? 'Switch to dark' : 'Switch to light'}
        onToggleTheme={theme.toggle}
        onMinimize={minimizeWindow}
        onClose={closeWindow}
      />
      <div className="notices">
        <OpenedVolumeBanner />
        <StatusNoticesBanner notices={status?.notices ?? []} />
        <LocalOllamaNotice onShowDetails={() => setView({ kind: 'maintenance' })} />
      </div>
      <Rail
        view={view}
        engines={engines}
        showEngines={true}
        showServing={true}
        ramTotalBytes={systemResources?.ram.total ?? null}
        vramTotalBytes={systemResources?.gpu.memory_total ?? null}
        onNavigate={navigate}
      />
      <main className="main">
        {linkError && <p role="alert" className="note">{linkError}</p>}
        {view.kind === 'engine' && engine ? (
          <EnginePage
            key={engine.provider}
            engine={engine}
            versions={appVersions}
            showVersionManager={Boolean(versionManagerOpen[engine.appId])}
            onShowVersionManager={(show) => setVersionManagerOpen((current) => ({ ...current, [engine.appId]: show }))}
            diskSpacePercent={diskSpacePercent}
            libraryModels={libraryModels}
            excludedModels={excludedModels}
            legacyProcess={legacyProcess}
            onToggleLink={toggleLink}
            onRun={(model, provider) => setRunTarget({ model, provider })}
            onStopServed={renderStop}
            onCopy={copy}
            onProfilesChanged={refreshServing}
            presetSetup={enginePresetSetup}
          />
        ) : view.kind === 'sharing' ? (
          <SharingPage libraryModels={libraryModels} theme={theme.resolved} />
        ) : view.kind === 'cloud' ? (
          <CloudPage theme={theme.resolved} />
        ) : view.kind === 'access' ? (
          <AccessPage libraryModels={libraryModels} onCopy={copy} onShowSharing={() => setView({ kind: 'sharing' })} />
        ) : view.kind === 'requests' ? (
          <RequestsPage libraryModels={libraryModels} unloads={servingStatus.snapshot?.unloads} failedUnloads={servingStatus.snapshot?.failed_unloads} />
        ) : view.kind === 'usage' ? (
          <UsagePage libraryModels={libraryModels} engineNames={engineNames} />
        ) : view.kind === 'engine' ? (
          <div className="view">
            <p className="note">This engine is not registered by the backend.</p>
          </div>
        ) : (
          <ModelManager
            mode={view.kind === 'discover' || view.kind === 'maintenance' ? view.kind : 'library'}
            searchQuery={query}
            filter={filter}
            onFilterChange={setFilter}
            onShowDiscover={() => setView({ kind: 'discover' })}
            onShowMaintenance={() => setView({ kind: 'maintenance' })}
            onShowLibrary={() => setView({ kind: 'library' })}
            engineInfo={engineInfo}
            renderStopControl={(_model, served) => renderStop(served)}
            modelGroups={modelGroups}
            libraryLoadStatus={libraryLoadStatus}
            libraryDiagnostics={libraryDiagnostics}
            starredModels={starredModels}
            excludedModels={excludedModels}
            onToggleStar={toggleStar}
            onToggleLink={toggleLink}
            selectedAppId={null}
            servedModels={servingStatus.servedModels}
            routerProfiles={servingStatus.routerProfiles}
            servingControlObservation={servingStatus.controlObservation}
            servingEndpoint={servingStatus.endpoint}
            onAddModels={scanModels}
            onOpenModelsRoot={openModelsRoot}
            onServeModel={(model) => setRunTarget({ model, provider: null })}
            onModelsImported={fetchModels}
            activeVersion={appVersions.activeVersion}
            onChooseExistingLibrary={chooseLibraryRoot}
            runtimeInstalls={runtimeInstallViews}
            runtimeInstallFailures={runtimeInstallFailureViews}
            onOpenRuntimeInstall={openRuntimeInstall}
            onDismissRuntimeInstallFailure={dismissRuntimeInstallFailure}
            runtimeInstallsError={runtimeInstallsError}
          />
        )}
        {runTarget && (
          <RunPanel
            key={`${runTarget.model.id}:${runTarget.provider ?? ''}:${runTarget.profileId ?? ''}`}
            model={runTarget.model}
            engines={engines}
            initialProvider={runTarget.provider}
            initialProfileId={runTarget.profileId ?? null}
            nameOf={nameOfModel}
            onClose={() => setRunTarget(null)}
            onOpenEngine={(provider) => {
              setRunTarget(null);
              setView({ kind: 'engine', provider });
            }}
            onSetUpEngine={setUpEngine}
            onCopy={copy}
            onPreviewChange={setPreview}
          />
        )}
      </main>
      <MemoryBand
        resources={systemResources}
        served={servingStatus.servedModels}
        engineNames={engineNames}
        modelNames={modelNames}
        preview={preview}
        onFocusModel={focusModel}
      />
      <Toasts toasts={toasts} />
    </div>
  );
}
