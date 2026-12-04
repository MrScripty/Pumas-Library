import type { LibraryUpgradeConfirmation, LibraryUpgradeResult } from '../../../electron/src/library-upgrade-contract';
import type {
  ModelImportSelection,
  StaleInstanceReleaseConfirmation,
  StaleInstanceReleaseResult,
} from '@pumas/desktop-contract';
import type {
  GetPluginsResponse,
} from './api-plugins';
import type {
  CheckLauncherUpdatesResponse,
  LauncherVersionResponse,
} from './api-processes';
import type {
  CloseWindowResponse,
  LauncherRootSelectionResult,
  LauncherRootStartupState,
  OpenActiveInstallResponse,
  OpenPathResponse,
  OpenUrlResponse,
} from './api-window';

export type LauncherRootCommittedPresentation =
  | Exclude<LauncherRootStartupState['status'], 'initializing'>
  | 'bridge-unavailable';

export interface DesktopBridgeUtilityAPI {
  // ========================================
  // Size Calculation
  // ========================================
  calculate_release_size(
    tag: string,
    forceRefresh?: boolean,
    appId?: string
  ): Promise<{
    success: boolean;
    total_bytes?: number;
    error?: string;
  }>;

  // ========================================
  // Launcher Updates
  // ========================================
  get_launcher_version(): Promise<LauncherVersionResponse>;
  check_launcher_updates(forceRefresh?: boolean): Promise<CheckLauncherUpdatesResponse>;

  // ========================================
  // Utility
  // ========================================
  open_url(url: string): Promise<OpenUrlResponse>;
  open_path(path: string): Promise<OpenPathResponse>;
  get_launcher_root_state: () => Promise<LauncherRootStartupState>;
  get_launcher_root_bootstrap: () => LauncherRootStartupState;
  select_launcher_root: () => Promise<LauncherRootSelectionResult>;
  upgrade_launcher_library: (confirmation: LibraryUpgradeConfirmation) => Promise<LibraryUpgradeResult>;
  /** Release the selected library's instance entry left by a Pumas process that is no longer running. */
  release_stale_launcher_instance: (
    confirmation: StaleInstanceReleaseConfirmation
  ) => Promise<StaleInstanceReleaseResult>;
  notify_launcher_root_presentation_committed: (
    presentation: LauncherRootCommittedPresentation
  ) => Promise<void>;
  onLauncherRootPresentationTimeout: (callback: () => void) => () => void;
  open_active_install(appId?: string): Promise<OpenActiveInstallResponse>;
  close_window(): Promise<CloseWindowResponse>;

  // Model Import
  // ========================================
  /** Open native file picker for model import */
  open_model_import_dialog(): Promise<ModelImportSelection>;

  // ========================================
  // Plugin System
  // ========================================
  /** Get all registered plugins */
  get_plugins(): Promise<GetPluginsResponse>;






}
