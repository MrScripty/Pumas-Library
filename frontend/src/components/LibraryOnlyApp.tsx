import { useCallback, useState } from 'react';
import { OpenedVolumeBanner } from './OpenedVolumeBanner';
import { StatusNoticesBanner } from './StatusNoticesBanner';
import { ModelImportDialog } from './ModelImportDialog';
import { ModelImportDropZone } from './ModelImportDropZone';
import { ModelManager } from './ModelManager';
import { getLauncherLatestVersion } from './AppShellState';
import { getHeaderStatusInfo } from './HeaderStatus';
import { MemoryBand } from './calm/MemoryBand';
import { Rail } from './calm/Rail';
import { TitleBar } from './calm/TitleBar';
import { Toasts, useToasts } from './calm/Toasts';
import type { CalmView, LibraryFilter } from './calm/navigation';
import { useThemePreference } from './calm/useThemePreference';
import { useActiveModelDownload } from '../hooks/useActiveModelDownload';
import { useAppImportDialog } from '../hooks/useAppImportDialog';
import { useAppStartupChecks } from '../hooks/useAppStartupChecks';
import { useAppWindowActions } from '../hooks/useAppWindowActions';
import { useDiskSpace } from '../hooks/useDiskSpace';
import { useLauncherUpdates } from '../hooks/useLauncherUpdates';
import { useModelPreferences } from '../hooks/useModelPreferences';
import { useModels } from '../hooks/useModels';
import { useStatus } from '../hooks/useStatus';

const EMPTY_NAMES = new Map<string, string>();
const NO_ENGINE = () => ({ name: '', iconSrc: '' });

/** The complete application when inference plugin support is compiled out: the library without engines. */
export default function LibraryOnlyApp() {
  const [view, setView] = useState<CalmView>({ kind: 'library' });
  const [filter, setFilter] = useState<LibraryFilter>('all');
  const [query, setQuery] = useState('');
  const theme = useThemePreference();
  const { toasts, show: toast } = useToasts();
  const { status, systemResources, networkAvailable, modelLibraryLoaded, refetch: refetchStatus } = useStatus();
  const { fetchDiskSpace } = useDiskSpace();
  const { modelGroups, libraryLoadStatus, libraryDiagnostics, scanModels, fetchModels } = useModels();
  const { activeDownload, activeDownloadCount, activeDownloadError } = useActiveModelDownload();
  const {
    checkLauncherUpdates,
    checkLauncherVersion,
    isCheckingLauncherUpdates,
    launcherUpdateAvailable,
    launcherUpdateState,
    openLauncherUpdate,
  } = useLauncherUpdates();
  const { excludedModels, linkError, starredModels, toggleLink, toggleStar } = useModelPreferences({ selectedAppId: null });
  const { closeWindow, minimizeWindow, openModelsRoot, chooseLibraryRoot } = useAppWindowActions();
  const { handleImportComplete, handleImportDialogClose, handlePathsDropped, importPaths, showImportDialog } =
    useAppImportDialog({ onImportComplete: fetchModels });

  useAppStartupChecks({ activeVersion: null, checkLauncherVersion, fetchDiskSpace, refetchStatus });

  const copy = useCallback(
    (text: string, what: string) => {
      void navigator.clipboard
        .writeText(text)
        .then(() => toast(`${what} copied.`))
        .catch(() => toast(`Could not copy the ${what.toLowerCase()}.`));
    },
    [toast]
  );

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
          setView({ kind: 'library' });
        }}
        searchPlaceholder="Search the library"
        status={getHeaderStatusInfo({
          activeModelDownload: activeDownload,
          activeModelDownloadCount: activeDownloadCount,
          activeModelDownloadError: activeDownloadError,
          modelLibraryLoaded,
          networkAvailable,
        })}
        gatewayUrl={null}
        onCopy={copy}
        downloadCount={activeDownloadCount}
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
      </div>
      <Rail view={view} engines={[]} showEngines={false} ramTotalBytes={null} vramTotalBytes={null} onNavigate={setView} />
      <main className="main">
        {linkError && <p role="alert" className="note">{linkError}</p>}
        <ModelManager
          mode={view.kind === 'discover' || view.kind === 'maintenance' ? view.kind : 'library'}
          searchQuery={query}
          filter={filter}
          onFilterChange={setFilter}
          onShowDiscover={() => setView({ kind: 'discover' })}
          onShowMaintenance={() => setView({ kind: 'maintenance' })}
          onShowLibrary={() => setView({ kind: 'library' })}
          engineInfo={NO_ENGINE}
          modelGroups={modelGroups}
          libraryLoadStatus={libraryLoadStatus}
          libraryDiagnostics={libraryDiagnostics}
          starredModels={starredModels}
          excludedModels={excludedModels}
          onToggleStar={toggleStar}
          onToggleLink={toggleLink}
          selectedAppId={null}
          onAddModels={scanModels}
          onOpenModelsRoot={openModelsRoot}
          onModelsImported={fetchModels}
          activeVersion={null}
          onChooseExistingLibrary={chooseLibraryRoot}
        />
      </main>
      <MemoryBand
        resources={systemResources}
        served={[]}
        engineNames={EMPTY_NAMES}
        modelNames={EMPTY_NAMES}
        preview={null}
        onFocusModel={() => setView({ kind: 'library' })}
      />
      <Toasts toasts={toasts} />
    </div>
  );
}
