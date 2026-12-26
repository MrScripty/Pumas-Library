/**
 * Electron Main Process
 *
 * Entry point for the Electron application.
 * Manages window lifecycle, Python sidecar, and IPC communication.
 */

import {
  app,
  BrowserWindow,
  ipcMain,
  dialog,
  Menu,
  shell,
  nativeTheme,
  protocol,
  type Event as ElectronEvent,
  type IpcMainEvent,
  type IpcMainInvokeEvent,
  type MenuItemConstructorOptions,
  type WebContents,
} from 'electron';
import * as path from 'path';
import * as fs from 'fs';
import { readDisplayScopeOf, readLibraryDisplayScope } from './library-display-scope';
import {
  argumentsForLibraryVolume,
  libraryOfVolume,
  libraryVolumeFolder,
  requestedLibraryVolume,
  startWithLibraryVolume,
} from './library-volume';
import { chooseModelImportPaths } from './model-import-picker';
import {
  persistLauncherRootOverride,
  resolveLauncherRoot,
} from './launcher-root';
import {
  createLauncherRootSelectionHandler,
  projectLauncherRootStartupState,
  type LauncherRootStartupState,
} from './launcher-root-recovery';
import {
  sanitizeOpenDialogOptions,
  validateApiCallPayload,
  validateExternalUrl,
} from './ipc-validation';
import { isIgnoredPackagedOverride, resolveBackendBinaryPath } from './backend-path';
import { PythonBridge, startupLimitMs } from './python-bridge';
import { LibraryUpgradeCoordinator, runLibraryMetadataUpgrade } from './library-upgrade';
import { StaleInstanceReleaseCoordinator, runStaleInstanceRelease } from './stale-instance-release';
import { isS3ImportMethod, receiveS3ImportRpc } from './s3-import-rpc';
import { requestSecrets } from './s3-sources-contract';
import {
  ARTIFACT_SCHEME,
  createArtifactHandler,
  isArtifactId,
  saveArtifact,
  suggestedArtifactName,
} from './generated-artifacts';
import { CARD_ASSET_SCHEME, createCardAssetHandler } from './card-assets';
import {
  LauncherRootRecoveryRequiredError,
  BackendInitializationRecoveryRequiredError,
  classifyBackendInitializationOutcome,
  observeBackendInitialization,
  projectBackendInitializationFailure,
} from './startup-task';
import {
  createWindowPresentationOwner,
  frameContainsWindowPresentationMarker,
  WINDOW_PRESENTATION_MARKER_CSS,
  type WindowPresentationOwner,
} from './window-presentation';
import {
  createAppOriginPolicy,
  installWebContentsGuards,
  IpcSenderRefusedError,
  isMainFrameSender,
  type AppOriginPolicy,
  type GuardedWebContents,
} from './window-security';
import {
  StreamSubscriptionOwner,
  UPDATE_STREAMS,
  type UpdateStream,
} from './stream-subscriptions';
import log from 'electron-log';

// Configure logging
log.transports.file.level = 'info';
log.transports.console.level = 'debug';

// Window dimensions for the Electron desktop shell.
const WINDOW_WIDTH = 800;
const WINDOW_HEIGHT = 1000;
const MIN_WINDOW_WIDTH = 360;
const MIN_WINDOW_HEIGHT = 400;
const LAUNCHER_ROOT_PRESENTATION_COMMITTED_CHANNEL =
  'launcher-root:presentation-committed';
const LAUNCHER_ROOT_PRESENTATION_TIMEOUT_CHANNEL =
  'launcher-root:presentation-timeout';
const DEV_SERVER_URL = 'http://127.0.0.1:3000';
// The presentation watchdog is for a renderer that cannot commit. It runs
// after the backend's own readiness deadline, plus time for the renderer to
// commit and paint that outcome, so a slow or hung backend is shown as its
// typed startup failure, not as a reasonless bridge-unavailable screen.
const PRESENTATION_COMMIT_GRACE_MS = 15_000;
const WINDOW_PRESENTATION_DEADLINE_MS =
  startupLimitMs(requestedLibraryVolume(process.argv)) + PRESENTATION_COMMIT_GRACE_MS;
const WINDOW_PRESENTATION_FALLBACK_GRACE_MS = 2_000;

// Python sidecar bridge
let pythonBridge: PythonBridge | null = null;
let mainWindow: BrowserWindow | null = null;
let windowPresentationOwner: WindowPresentationOwner | null = null;
let backendInitializationPromise: Promise<void> | null = null;
let launcherRootStartupState: LauncherRootStartupState = { status: 'initializing' };
interface LibraryStartupSession {
  resolution: Extract<ReturnType<typeof resolveLauncherRoot>, { status: 'resolved' }>;
  bridge: PythonBridge;
  rustBinaryPath: string;
}
let libraryStartupSession: LibraryStartupSession | null = null;
const libraryUpgrade = new LibraryUpgradeCoordinator({
  getTarget: () => {
    if (backendInitializationPromise || !libraryStartupSession ||
        pythonBridge !== libraryStartupSession.bridge || pythonBridge.isRunning() ||
        launcherRootStartupState.status !== 'recovery-required' ||
        launcherRootStartupState.reason !== 'migration-required') return null;
    return {
      launcherRoot: libraryStartupSession.resolution.launcherRoot,
      rustBinaryPath: libraryStartupSession.rustBinaryPath,
    };
  },
  upgrade: runLibraryMetadataUpgrade,
  open: (target) => openSelectedLibrary(target.launcherRoot, 'upgrade'),
  isClosing: () => applicationCleanupStarted,
  reportFailure: (stage, error) => logBackendInitializationFailure(`Library metadata upgrade ${stage} failed`, error),
});

/** Start the backend, and say what is open then. */
async function startLibrary(
  resolution: LibraryStartupSession['resolution'],
  bridge: PythonBridge
): Promise<LauncherRootStartupState> {
  const volume = await startWithLibraryVolume(bridge, () => applicationCleanupStarted);
  if (volume.libraryVolumeRefused) {
    log.warn('A library volume could not be opened by itself; the selected library is open.');
  }
  const scope = volume.libraryVolume
    ? readDisplayScopeOf(libraryOfVolume(volume.libraryVolume))
    : readLibraryDisplayScope(resolution.launcherRoot);
  return projectLauncherRootStartupState(resolution, scope, volume);
}

/** Start the selected library's backend after a recovery step changed its state. */
async function openSelectedLibrary(launcherRoot: string, during: string) {
  const session = libraryStartupSession;
  if (!session || session.resolution.launcherRoot !== launcherRoot ||
      session.bridge !== pythonBridge) throw new Error(`Selected library changed during ${during}.`);
  launcherRootStartupState = { status: 'initializing' };
  let state: LauncherRootStartupState;
  try { state = await startLibrary(session.resolution, session.bridge); }
  catch (cause) {
    launcherRootStartupState = new BackendInitializationRecoveryRequiredError(session.resolution, cause).recoveryState;
    throw cause;
  }
  if (state.status !== 'ready') throw new Error('Library readiness unavailable.');
  launcherRootStartupState = state;
  return state;
}

const staleInstanceRelease = new StaleInstanceReleaseCoordinator({
  getTarget: () => {
    if (backendInitializationPromise || !libraryStartupSession || libraryUpgrade.active ||
        pythonBridge !== libraryStartupSession.bridge || pythonBridge.isRunning() ||
        launcherRootStartupState.status !== 'recovery-required' ||
        launcherRootStartupState.reason !== 'stale-instance' ||
        !launcherRootStartupState.staleInstance) return null;
    return {
      launcherRoot: libraryStartupSession.resolution.launcherRoot,
      rustBinaryPath: libraryStartupSession.rustBinaryPath,
      staleInstance: launcherRootStartupState.staleInstance,
    };
  },
  release: (target) => runStaleInstanceRelease(target),
  open: (target) => openSelectedLibrary(target.launcherRoot, 'release'),
  isClosing: () => applicationCleanupStarted,
  reportFailure: (stage, error) => logBackendInitializationFailure(`Stale instance ${stage} failed`, error),
});

const selectLauncherRoot = createLauncherRootSelectionHandler({
  chooseLibraryRoot: async () => {
    const targetWindow = mainWindow;
    if (!targetWindow || targetWindow.isDestroyed()) {
      return { status: 'unavailable' };
    }

    const result = await dialog.showOpenDialog(targetWindow, {
      title: 'Select Existing Pumas Library',
      buttonLabel: 'Use This Library',
      properties: ['openDirectory'],
      message: 'Choose a launcher root, shared-resources directory, or shared-resources/models directory.',
    });
    if (result.canceled || result.filePaths.length === 0) {
      return { status: 'cancelled' };
    }
    return { status: 'selected', selectedPath: result.filePaths[0]! };
  },
  persistLauncherRoot: (selectedPath) => {
    persistLauncherRootOverride(app.getPath('userData'), selectedPath);
  },
  // Another library, so not the volume that is open now.
  requestRestart: () => restartWithLibraryVolume(null),
});

function restartWithLibraryVolume(folder: string | null): void {
  app.relaunch({ args: argumentsForLibraryVolume(process.argv.slice(1), folder) });
  setTimeout(() => {
    app.quit();
  }, 100);
}
const bridgeStreamControls: Record<UpdateStream, {
  start: (bridge: PythonBridge, onUpdate: (payload: unknown) => void, onLoss: (message: string) => void) => void;
  stop: (bridge: PythonBridge) => void;
}> = {
  'model-library': {
    start: (bridge, onUpdate, onLoss) => bridge.startModelLibraryUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopModelLibraryUpdateStream(),
  },
  'model-download': {
    start: (bridge, onUpdate, onLoss) => bridge.startModelDownloadUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopModelDownloadUpdateStream(),
  },
  'runtime-profile': {
    start: (bridge, onUpdate, onLoss) => bridge.startRuntimeProfileUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopRuntimeProfileUpdateStream(),
  },
  'serving-status': {
    start: (bridge, onUpdate, onLoss) => bridge.startServingStatusUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopServingStatusUpdateStream(),
  },
  'status-telemetry': {
    start: (bridge, onUpdate, onLoss) => bridge.startStatusTelemetryUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopStatusTelemetryUpdateStream(),
  },
  connector: {
    start: (bridge, onUpdate, onLoss) => bridge.startConnectorUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopConnectorUpdateStream(),
  },
  'remote-provider': {
    start: (bridge, onUpdate, onLoss) => bridge.startRemoteProviderUpdateStream(onUpdate, onLoss),
    stop: (bridge) => bridge.stopRemoteProviderUpdateStream(),
  },
};

/** Each renderer window owns its update-stream subscriptions (stream-subscriptions.ts). */
const streamSubscriptions = new StreamSubscriptionOwner({
  isAvailable: () => pythonBridge?.isRunning() ?? false,
  start: (stream, onUpdate, onLoss) => {
    if (!pythonBridge) throw new Error('Backend bridge not running');
    bridgeStreamControls[stream].start(pythonBridge, onUpdate, onLoss);
  },
  stop: (stream) => {
    if (pythonBridge) bridgeStreamControls[stream].stop(pythonBridge);
  },
}, log);
let applicationExitCode = 0;
let applicationCleanupStarted = false;

function requestApplicationExit(exitCode: number): void {
  applicationExitCode = Math.max(applicationExitCode, exitCode);
  process.exitCode = applicationExitCode;
  app.quit();
}

function logBackendInitializationFailure(message: string, error: unknown): void {
  const diagnostic = projectBackendInitializationFailure(message, error);

  if ('error' in diagnostic) {
    log.error(diagnostic.message, diagnostic.error);
  } else {
    log.error(diagnostic.message);
  }
}

function focusExistingWindow(): void {
  if (!mainWindow || mainWindow.isDestroyed()) {
    return;
  }

  windowPresentationOwner?.focusRequested();
}

function isReleaseSmokeMode(): boolean {
  return process.env.PUMAS_RELEASE_SMOKE === '1';
}

function getReleaseSmokeExitDelayMs(): number {
  const parsed = Number.parseInt(process.env.PUMAS_RELEASE_SMOKE_EXIT_MS ?? '', 10);

  if (Number.isNaN(parsed) || parsed <= 0) {
    return 1_500;
  }

  return parsed;
}

/**
 * Configure Wayland/GTK4 support for Linux
 * Must be called before app.whenReady()
 */
function configureLinuxDisplay(): void {
  if (process.platform !== 'linux') return;

  // Detect display server from environment
  const sessionType = process.env.XDG_SESSION_TYPE;

  if (sessionType === 'wayland') {
    // Enable native Wayland support
    app.commandLine.appendSwitch('ozone-platform', 'wayland');
    app.commandLine.appendSwitch('enable-features', 'WaylandWindowDecorations');
    log.info('Linux display configured: Wayland native');
  } else {
    // X11 or unknown - use X11 backend
    app.commandLine.appendSwitch('ozone-platform', 'x11');
    log.info('Linux display configured: X11');
  }

  // Use GTK4 for theming (better modern desktop support)
  app.commandLine.appendSwitch('gtk-version', '4');
}

/**
 * `--dev` (Vite dev server) is a source-checkout affordance only. A packaged
 * build never loads a remote origin with the preload attached.
 */
function isDevServerLaunch(): boolean {
  return !app.isPackaged && process.argv.includes('--dev');
}

/** `--dev`/`--debug` diagnostics (DevTools, debug logging) are unpackaged only. */
function isDebugLaunch(): boolean {
  return !app.isPackaged && (process.argv.includes('--dev') || process.argv.includes('--debug'));
}

/** The bundled frontend entry document. */
function getBundledFrontendPath(): string {
  return app.isPackaged
    ? path.join(process.resourcesPath, 'frontend', 'index.html')
    : path.join(__dirname, '..', '..', 'frontend', 'dist', 'index.html');
}

/**
 * Get the path to the frontend content
 */
function getFrontendPath(): string {
  return isDevServerLaunch() ? DEV_SERVER_URL : getBundledFrontendPath();
}

let appOriginPolicy: AppOriginPolicy | null = null;

/** Documents that may navigate, receive permissions, or call IPC. */
function getAppOriginPolicy(): AppOriginPolicy {
  appOriginPolicy ??= createAppOriginPolicy({
    frontendEntryPath: getBundledFrontendPath(),
    devServerOrigin: isDevServerLaunch() ? DEV_SERVER_URL : null,
    caseInsensitivePaths: process.platform === 'win32',
  });
  return appOriginPolicy;
}

function guardWebContents(contents: WebContents): void {
  installWebContentsGuards(contents as unknown as GuardedWebContents, {
    policy: getAppOriginPolicy(),
    openExternal: (url) => shell.openExternal(url),
    log,
  });
}

/** Refuse IPC from anything but the application document in the main window. */
function isApplicationSender(event: IpcMainInvokeEvent | IpcMainEvent): boolean {
  return isMainFrameSender(event, mainWindow, getAppOriginPolicy());
}

function requireApplicationSender(channel: string, event: IpcMainInvokeEvent): void {
  if (!isApplicationSender(event)) throw new IpcSenderRefusedError(channel);
}

/**
 * Packaged builds get a menu without DevTools or reload accelerators.
 * Unpackaged builds keep Electron's default menu for development.
 */
function configureApplicationMenu(): void {
  if (!app.isPackaged) return;
  const template: MenuItemConstructorOptions[] = [
    ...(process.platform === 'darwin' ? [{ role: 'appMenu' as const }] : []),
    { role: 'editMenu' },
    { role: 'windowMenu' },
  ];
  Menu.setApplicationMenu(Menu.buildFromTemplate(template));
}

/**
 * Resolve the runtime icon path for window/taskbar/dock usage.
 */
function getRuntimeIconPath(): string | undefined {
  const iconFile = process.platform === 'win32' ? 'icon.ico' : 'Pumas-Library_05.png';
  const iconPath = app.isPackaged
    ? path.join(process.resourcesPath, 'icons', iconFile)
    : path.join(__dirname, '..', 'build', 'icons', iconFile);

  if (fs.existsSync(iconPath)) {
    return iconPath;
  }

  log.warn(`Runtime icon not found at ${iconPath}`);
  return undefined;
}

/**
 * Create the main application window
 */
async function createWindow(): Promise<'shown' | 'fatal' | 'closed'> {
  log.info('Creating main window...');
  const windowIconPath = getRuntimeIconPath();

  const createdWindow = new BrowserWindow({
    width: WINDOW_WIDTH,
    height: WINDOW_HEIGHT,
    minWidth: MIN_WINDOW_WIDTH,
    minHeight: MIN_WINDOW_HEIGHT,
    resizable: true,
    frame: false, // Frameless window (custom title bar)
    backgroundColor: '#000000',
    icon: windowIconPath,
    show: false, // Don't show until ready
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
      devTools: !app.isPackaged,
    },
  });
  mainWindow = createdWindow;
  // Also installed from 'web-contents-created'; guards are idempotent.
  guardWebContents(createdWindow.webContents);

  let presentationTerminalSettled = false;
  let settlePresentationTerminal: (
    status: 'shown' | 'fatal' | 'closed'
  ) => void = () => {};
  const presentationTerminal = new Promise<'shown' | 'fatal' | 'closed'>((resolve) => {
    settlePresentationTerminal = (status) => {
      if (presentationTerminalSettled) {
        return;
      }
      presentationTerminalSettled = true;
      resolve(status);
    };
  });
  const presentationOwner = createWindowPresentationOwner({
    getAuthoritativeStatus: () => launcherRootStartupState.status,
    schedule: (callback, delayMs) => setTimeout(callback, delayMs),
    clearScheduled: (handle) => {
      clearTimeout(handle as ReturnType<typeof setTimeout>);
    },
    subscribeToPresentationFrames: (callback) => {
      if (createdWindow.webContents.isDestroyed()) {
        throw new Error('Application window is unavailable.');
      }
      createdWindow.webContents.beginFrameSubscription(false, callback);
    },
    unsubscribeFromPresentationFrames: () => {
      if (!createdWindow.webContents.isDestroyed()) {
        createdWindow.webContents.endFrameSubscription();
      }
    },
    insertPresentationMarker: (onInserted, onUnavailable) => {
      if (createdWindow.webContents.isDestroyed()) {
        onUnavailable();
        return;
      }
      void createdWindow.webContents.insertCSS(WINDOW_PRESENTATION_MARKER_CSS).then(
        (markerHandle) => {
          if (typeof markerHandle !== 'string' || markerHandle.length === 0) {
            onUnavailable();
            return;
          }
          onInserted(markerHandle);
        },
        onUnavailable
      );
    },
    removePresentationMarker: (markerHandle, onRemoved, onUnavailable) => {
      if (
        typeof markerHandle !== 'string' ||
        createdWindow.webContents.isDestroyed()
      ) {
        onUnavailable();
        return;
      }
      void createdWindow.webContents.removeInsertedCSS(markerHandle).then(
        onRemoved,
        onUnavailable
      );
    },
    invalidatePresentationFrame: () => {
      if (createdWindow.webContents.isDestroyed()) {
        throw new Error('Application window is unavailable.');
      }
      createdWindow.webContents.invalidate();
    },
    capturePresentationFrame: (onFrame, onUnavailable) => {
      if (createdWindow.webContents.isDestroyed()) {
        onUnavailable();
        return;
      }
      void createdWindow.webContents.capturePage(undefined, { stayHidden: true }).then(
        (image) => {
          if (image.isEmpty()) {
            onUnavailable();
            return;
          }
          onFrame(image);
        },
        onUnavailable
      );
    },
    frameContainsPresentationMarker: frameContainsWindowPresentationMarker,
    showWindow: () => {
      if (createdWindow.isDestroyed()) {
        throw new Error('Application window is unavailable.');
      }
      createdWindow.show();
      settlePresentationTerminal('shown');
      log.info('Window shown after committed launcher-root presentation');
    },
    focusWindow: () => {
      if (createdWindow.isDestroyed()) {
        throw new Error('Application window is unavailable.');
      }
      if (createdWindow.isMinimized()) {
        createdWindow.restore();
      }
      createdWindow.focus();
    },
    reportFocusUnavailable: () => {
      log.warn('Application window focus request was unavailable.');
    },
    sendVisibilityTimeout: () => {
      if (createdWindow.isDestroyed()) {
        throw new Error('Application window is unavailable.');
      }
      createdWindow.webContents.send(LAUNCHER_ROOT_PRESENTATION_TIMEOUT_CHANNEL);
    },
    showNativeFatal: () => {
      settlePresentationTerminal('fatal');
      dialog.showErrorBox(
        'Pumas Library could not start',
        'The application window could not be prepared safely.'
      );
    },
    destroyWindow: () => {
      if (!createdWindow.isDestroyed()) {
        createdWindow.destroy();
      }
    },
    quitApplication: () => {
      requestApplicationExit(1);
    },
  }, {
    presentationDeadlineMs: WINDOW_PRESENTATION_DEADLINE_MS,
    fallbackGraceMs: WINDOW_PRESENTATION_FALLBACK_GRACE_MS,
  });
  windowPresentationOwner = presentationOwner;

  // Browser readiness alone cannot reveal an unverified launcher-root presentation.
  const handleBrowserReady = () => {
    presentationOwner.browserReady();
  };
  const handleDocumentChanged = (
    _event: ElectronEvent,
    _url: string,
    isInPlace: boolean,
    isMainFrame: boolean
  ) => {
    if (isMainFrame && !isInPlace) {
      presentationOwner.documentChanged();
    }
  };
  const handleDocumentReady = (_event: ElectronEvent, isMainFrame: boolean) => {
    if (isMainFrame) {
      presentationOwner.documentReady();
    }
  };
  const handlePreloadFailure = () => {
    log.error('Application preload was unavailable.');
    presentationOwner.preloadFailed();
  };
  createdWindow.on('ready-to-show', handleBrowserReady);
  createdWindow.webContents.on('did-start-navigation', handleDocumentChanged);
  createdWindow.webContents.on('did-frame-finish-load', handleDocumentReady);
  createdWindow.webContents.on('preload-error', handlePreloadFailure);

  // Load frontend content
  const frontendPath = getFrontendPath();
  const isDev = frontendPath.startsWith('http');
  const wantsDevTools = isDebugLaunch();

  if (isDev) {
    log.info(`Loading development server: ${frontendPath}`);
    try {
      await createdWindow.loadURL(frontendPath);
    } catch {
      // Dev server not running, fall back to production build
      log.warn('Dev server not available, falling back to production build');
      const prodPath = getBundledFrontendPath();
      log.info(`Loading production build: ${prodPath}`);
      try {
        await createdWindow.loadFile(prodPath);
      } catch {
        presentationOwner.loadFailed();
        return await presentationTerminal;
      }
    }
  } else {
    log.info(`Loading production build: ${frontendPath}`);
    try {
      await createdWindow.loadFile(frontendPath);
    } catch {
      presentationOwner.loadFailed();
      return await presentationTerminal;
    }
  }

  // Open DevTools in development mode
  if (wantsDevTools) {
    createdWindow.webContents.openDevTools({ mode: 'detach' });
  }

  // Handle window closed
  createdWindow.on('closed', () => {
    presentationOwner.dispose();
    settlePresentationTerminal('closed');
    createdWindow.removeListener('ready-to-show', handleBrowserReady);
    if (!createdWindow.isDestroyed() && !createdWindow.webContents.isDestroyed()) {
      createdWindow.webContents.removeListener(
        'did-start-navigation',
        handleDocumentChanged
      );
      createdWindow.webContents.removeListener(
        'did-frame-finish-load',
        handleDocumentReady
      );
      createdWindow.webContents.removeListener('preload-error', handlePreloadFailure);
    }
    if (windowPresentationOwner === presentationOwner) {
      windowPresentationOwner = null;
    }
    if (mainWindow !== createdWindow) {
      return;
    }
    // The window's stream subscriptions are released by their owner when its
    // webContents is destroyed (and, per page, when a full-page navigation commits).
    mainWindow = null;
  });

  const presentationStatus = await presentationTerminal;
  if (presentationStatus === 'shown') {
    log.info('Main window created');
  }
  return presentationStatus;
}

/**
 * Register IPC handlers for Python API bridge
 */
function registerIPCHandlers(): void {
  log.info('Registering IPC handlers...');

  // Generic API call handler - forwards validated renderer requests to the backend sidecar.
  ipcMain.handle('api:call', async (event, method: unknown, params: unknown) => {
    requireApplicationSender('api:call', event);
    const request = validateApiCallPayload(method, params);

    if (isS3ImportMethod(request.method)) {
      return receiveS3ImportRpc(request.method, async () => {
        if (backendInitializationPromise) await backendInitializationPromise;
        if (!pythonBridge) throw new Error('Backend unavailable');
        return pythonBridge.call(request.method, request.params);
      }, requestSecrets(request.params));
    }

    if (backendInitializationPromise) {
      await backendInitializationPromise;
    }

    if (!pythonBridge) {
      throw new Error('Python bridge not initialized');
    }
    return await pythonBridge.call(request.method, request.params);
  });

  // Window control handlers
  ipcMain.handle('window:close', (event) => {
    requireApplicationSender('window:close', event);
    mainWindow?.close();
  });

  ipcMain.handle('window:minimize', (event) => {
    requireApplicationSender('window:minimize', event);
    mainWindow?.minimize();
  });

  ipcMain.handle('window:maximize', (event) => {
    requireApplicationSender('window:maximize', event);
    if (mainWindow?.isMaximized()) {
      mainWindow.unmaximize();
    } else {
      mainWindow?.maximize();
    }
  });

  // File dialog handler
  ipcMain.handle('dialog:openFile', async (event, options: unknown) => {
    requireApplicationSender('dialog:openFile', event);
    const targetWindow = mainWindow;
    if (!targetWindow || targetWindow.isDestroyed()) return { status: 'unavailable' };
    return chooseModelImportPaths(() => dialog.showOpenDialog(targetWindow, sanitizeOpenDialogOptions(options)));
  });

  ipcMain.handle('launcher:getRootState', (event) => {
    requireApplicationSender('launcher:getRootState', event);
    return launcherRootStartupState;
  });
  // A snapshot only: never wait for the backend or perform IO in synchronous IPC.
  ipcMain.on('launcher:getRootBootstrap', (event) => {
    event.returnValue = isApplicationSender(event) ? launcherRootStartupState : null;
  });

  ipcMain.handle(
    LAUNCHER_ROOT_PRESENTATION_COMMITTED_CHANNEL,
    (event, presentation: unknown) => {
      const targetWindow = mainWindow;
      const targetOwner = windowPresentationOwner;
      if (!targetWindow || targetWindow.isDestroyed() || !targetOwner) {
        return;
      }
      const outcome = targetOwner.rendererCommitted({
        currentTopDocument: isApplicationSender(event),
        presentation,
      });
      if (outcome.status === 'invalid') {
        throw new Error('Invalid launcher-root presentation state.');
      }
    }
  );

  ipcMain.handle('launcher:upgradeLibrary', (event, confirmation: unknown) => {
    if (!isApplicationSender(event)) return { status: 'unavailable' };
    return libraryUpgrade.run(confirmation);
  });

  ipcMain.handle('launcher:releaseStaleInstance', (event, confirmation: unknown) => {
    requireApplicationSender('launcher:releaseStaleInstance', event);
    return staleInstanceRelease.run(confirmation);
  });

  ipcMain.handle('launcher:chooseLibraryRoot', async (event) => {
    requireApplicationSender('launcher:chooseLibraryRoot', event);
    if (libraryUpgrade.active || staleInstanceRelease.active || applicationCleanupStarted) {
      return { status: 'recovery-required', reason: 'chooser-unavailable', authorityState: 'unchanged' };
    }
    const result = await selectLauncherRoot(launcherRootStartupState);
    if (result.status === 'restarting') {
      log.info('Persisted launcher root override');
    } else if (result.status === 'recovery-required') {
      log.error(
        `Launcher root selection requires recovery: ${result.reason} (${result.authorityState}).`
      );
    }
    return result;
  });

  // Open a library volume by itself, or with null the selected library again.
  ipcMain.handle('launcher:openLibraryVolume', (event, folder: unknown) => {
    requireApplicationSender('launcher:openLibraryVolume', event);
    const requested = folder === null ? null : libraryVolumeFolder(folder);
    if ((folder !== null && requested === null) || libraryUpgrade.active ||
        staleInstanceRelease.active || applicationCleanupStarted) return { status: 'unavailable' };
    restartWithLibraryVolume(requested);
    return { status: 'restarting' };
  });

  // Save a generated artifact where the user chooses.
  ipcMain.handle('artifact:save', async (event, id: unknown, name: unknown) => {
    requireApplicationSender('artifact:save', event);
    if (!isArtifactId(id)) return { status: 'failed', reason: 'an artifact id is 32 lowercase hexadecimal characters' };
    const targetWindow = mainWindow;
    if (!targetWindow || targetWindow.isDestroyed()) return { status: 'failed', reason: 'the window is not available' };
    const choice = await dialog.showSaveDialog(targetWindow, { defaultPath: suggestedArtifactName(id, name) });
    if (choice.canceled || !choice.filePath) return { status: 'cancelled' };
    return saveArtifact(pythonBridge?.getPort() || null, id, choice.filePath);
  });

  // Shell handlers
  ipcMain.handle('shell:openExternal', async (event, url: unknown) => {
    requireApplicationSender('shell:openExternal', event);
    await shell.openExternal(validateExternalUrl(url));
  });

  // Theme handler
  ipcMain.handle('theme:get', (event) => {
    requireApplicationSender('theme:get', event);
    return nativeTheme.shouldUseDarkColors ? 'dark' : 'light';
  });

  // Subscriptions are counted per sending window and page; see stream-subscriptions.ts.
  for (const stream of UPDATE_STREAMS) {
    ipcMain.handle(`${stream}:subscribe`, (event, page: unknown) => {
      requireApplicationSender(`${stream}:subscribe`, event);
      streamSubscriptions.subscribe(stream, event.sender, page);
    });
    ipcMain.handle(`${stream}:unsubscribe`, (event, page: unknown) => {
      requireApplicationSender(`${stream}:unsubscribe`, event);
      streamSubscriptions.unsubscribe(stream, event.sender, page);
    });
  }

  log.info('IPC handlers registered');
}

/**
 * Initialize the Rust backend sidecar process
 */
async function initializeBackend(): Promise<void> {
  if (backendInitializationPromise) {
    await backendInitializationPromise;
    return;
  }

  backendInitializationPromise = (async () => {
    log.info('Initializing backend bridge...');

    const backendPathOptions = {
      defaultBuildProfile: isDevServerLaunch() ? 'debug' as const : 'release' as const,
      isPackaged: app.isPackaged,
      overridePath: process.env.PUMAS_RPC_BINARY,
      platform: process.platform,
      resourcesPath: process.resourcesPath,
      sourceRoot: path.join(__dirname, '..', '..'),
    };
    if (isIgnoredPackagedOverride(backendPathOptions)) {
      log.warn('Ignoring PUMAS_RPC_BINARY: a packaged desktop runs only the backend it shipped with.');
    }
    const rustBinaryPath = resolveBackendBinaryPath(backendPathOptions);

    const launcherRootResolution = resolveLauncherRoot({
      appImagePath: process.env.APPIMAGE,
      devRoot: path.join(__dirname, '..', '..'),
      execPath: process.execPath,
      isPackaged: app.isPackaged,
      userDataPath: app.getPath('userData'),
    });
    if (launcherRootResolution.status === 'recovery-required') {
      launcherRootStartupState = projectLauncherRootStartupState(launcherRootResolution);
      throw new LauncherRootRecoveryRequiredError(launcherRootResolution);
    }
    const launcherRoot = launcherRootResolution.launcherRoot;
    log.info(`Resolved launcher root from ${launcherRootResolution.source}`);

    const requestedVolume = requestedLibraryVolume(process.argv);
    const bridge: PythonBridge = new PythonBridge({
      port: 0,
      debug: isDebugLaunch(),
      rustBinaryPath,
      launcherRoot,
      ...(requestedVolume ? { libraryVolume: requestedVolume } : {}),
      // Stream forwarders follow the live backend: stopped on its exit and
      // restarted for current subscribers once it (or a restart) is ready.
      onReady: () => {
        if (pythonBridge === bridge) streamSubscriptions.backendReady();
      },
      onExit: (reason) => {
        if (pythonBridge === bridge) streamSubscriptions.backendExited(reason);
      },
    });
    pythonBridge = bridge;

    libraryStartupSession = { resolution: launcherRootResolution, bridge: pythonBridge, rustBinaryPath };
    try {
      launcherRootStartupState = await startLibrary(launcherRootResolution, bridge);
    } catch (cause) {
      const error = new BackendInitializationRecoveryRequiredError(launcherRootResolution, cause);
      launcherRootStartupState = error.recoveryState;
      throw error;
    }
    log.info('Backend bridge initialized');
  })();

  try {
    await backendInitializationPromise;
  } catch (error) {
    const failedBridge = pythonBridge;
    if (failedBridge) {
      try {
        await failedBridge.stop();
        if (pythonBridge === failedBridge) {
          pythonBridge = null;
        }
      } catch {
        // Keep the owner available for application cleanup to retry shutdown.
        log.error('Failed to stop backend bridge after initialization failure.');
      }
    }
    throw error;
  } finally {
    backendInitializationPromise = null;
  }
}

/**
 * Clean up resources before quitting
 */
async function cleanup(): Promise<void> {
  log.info('Cleaning up...');
  await libraryUpgrade.settle();
  await staleInstanceRelease.settle();

  if (pythonBridge) {
    await pythonBridge.stop();
    pythonBridge = null;
  }

  log.info('Cleanup complete');
}

// Configure Linux display before app is ready
configureLinuxDisplay();

// Generated videos and meshes, and the images and media of stored model cards,
// stream from the backend through these schemes; they must be registered
// before the app is ready.
protocol.registerSchemesAsPrivileged([
  { scheme: ARTIFACT_SCHEME, privileges: { standard: true, secure: true, stream: true, supportFetchAPI: true } },
  { scheme: CARD_ASSET_SCHEME, privileges: { standard: true, secure: true, stream: true } },
]);

// Every renderer, including any future window, gets the same boundary.
app.on('web-contents-created', (_event, contents) => {
  guardWebContents(contents);
});

const hasSingleInstanceLock = app.requestSingleInstanceLock();

if (!hasSingleInstanceLock) {
  log.info('Another Pumas Library instance is already running; exiting duplicate launch.');
  app.quit();
} else {
  app.on('second-instance', () => {
    focusExistingWindow();
  });

  // App lifecycle handlers
  void app.whenReady().then(async () => {
    log.info('App ready');
    const runtimeIconPath = getRuntimeIconPath();
    const releaseSmokeMode = isReleaseSmokeMode();

    if (process.platform === 'darwin' && runtimeIconPath && app.dock) {
      app.dock.setIcon(runtimeIconPath);
    }

    try {
      configureApplicationMenu();
      protocol.handle(ARTIFACT_SCHEME, createArtifactHandler(() => pythonBridge?.getPort() || null));
      protocol.handle(CARD_ASSET_SCHEME, createCardAssetHandler(() => pythonBridge?.getPort() || null));
      // Register IPC handlers
      registerIPCHandlers();

      // Attach rejection handling before window creation can delay consumption.
      const backendInitialization = observeBackendInitialization(initializeBackend());

      if (!releaseSmokeMode) {
        void backendInitialization.then((outcome) => {
          const disposition = classifyBackendInitializationOutcome(outcome, 'desktop');
          if (disposition.status === 'ready') {
            return;
          }

          if (disposition.status === 'recovery-required') {
            log.error('Launcher root recovery is required before backend startup.');
            if (outcome.status === 'rejected') {
              logBackendInitializationFailure('Library startup requires recovery', outcome.error);
            }
            return;
          }

          logBackendInitializationFailure(
            'Failed to initialize backend bridge',
            disposition.error
          );
          requestApplicationExit(1);
        });
      }

      // Backend warmup and the hidden window presentation proceed in parallel.
      const presentationStatus = await createWindow();
      if (presentationStatus !== 'shown') {
        return;
      }

      if (releaseSmokeMode) {
        const outcome = await backendInitialization;
        const disposition = classifyBackendInitializationOutcome(
          outcome,
          'release-smoke'
        );
        if (disposition.status === 'fatal') {
          throw disposition.error;
        }

        const exitDelayMs = getReleaseSmokeExitDelayMs();
        log.info(`Release smoke startup succeeded; exiting in ${exitDelayMs}ms`);
        setTimeout(() => {
          app.quit();
        }, exitDelayMs);
        return;
      }

    } catch (error) {
      logBackendInitializationFailure('Failed to initialize app', error);
      requestApplicationExit(1);
    }
  });
}

app.on('window-all-closed', () => {
  // On macOS, apps typically stay open until explicitly quit
  // On Linux/Windows, quit when all windows are closed
  if (process.platform !== 'darwin') {
    app.quit();
  }
});

app.on('activate', async () => {
  // On macOS, recreate window when dock icon is clicked
  if (BrowserWindow.getAllWindows().length === 0) {
    await createWindow();
  }
});

app.on('before-quit', (event) => {
  event.preventDefault();
  if (applicationCleanupStarted) {
    return;
  }
  applicationCleanupStarted = true;
  void cleanup().then(
    () => {
      app.exit(applicationExitCode);
    },
    () => {
      log.error('Cleanup failed.');
      applicationExitCode = Math.max(applicationExitCode, 1);
      process.exitCode = applicationExitCode;
      app.exit(applicationExitCode);
    }
  );
});

// Handle uncaught exceptions
process.on('uncaughtException', (error) => {
  log.error('Uncaught exception:', error);
});

process.on('unhandledRejection', (reason) => {
  log.error('Unhandled rejection:', reason);
});
