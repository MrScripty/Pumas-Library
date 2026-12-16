import { AlertTriangle, Clock, Database, Download, RefreshCw, WifiOff, type LucideIcon } from 'lucide-react';
import type { ActiveModelDownload } from '../hooks/useActiveModelDownload';
import { formatBytes, formatSpeed } from '../utils/formatters';
import { getInstallActivityPresentation } from '../utils/installActivityPresentation';
import { getInstallationDownloadPresentation } from '../utils/installationDownloadPresentation';

export interface InstallationProgress {
  tag: string;
  started_at: string;
  stage: 'resolving' | 'download' | 'extract' | 'venv' | 'dependencies' | 'setup';
  stage_progress: number;
  overall_progress: number;
  current_item: string | null;
  download_active?: boolean;
  download_measurement_available?: boolean | null;
  download_speed: number | null;
  eta_seconds: number | null;
  total_size: number | null;
  downloaded_bytes: number;
  dependency_count: number | null;
  completed_dependencies: number;
  completed_items: Array<{
    name: string;
    type: string;
    size: number | null;
    completed_at: string;
  }>;
  error: string | null;
  completed_at?: string;
  success?: boolean;
  log_path?: string | null;
}

/** The runtime install the title bar describes. */
export interface HeaderInstallSource {
  appId: string | null;
  installingTag: string | null;
  installationProgress: InstallationProgress | null;
}

/**
 * The open engine's own install while it has one, else the first install
 * the backend lists, so an install stays visible from every view. With
 * neither, the open engine's (possibly finished) progress is kept.
 */
export function selectHeaderInstall(
  selected: HeaderInstallSource,
  listed: readonly { appId: string; tag: string; progress: InstallationProgress | null }[]
): HeaderInstallSource {
  const selectedActive = Boolean(
    selected.installingTag || (selected.installationProgress && !selected.installationProgress.completed_at)
  );
  const first = listed[0];
  if (selectedActive || !first) {
    return selected;
  }
  return { appId: first.appId, installingTag: first.tag, installationProgress: first.progress };
}

export interface HeaderStatusInfo {
  icon: LucideIcon;
  spinning: boolean;
  /** The status itself; a change is announced. */
  text: string;
  /**
   * Figures that change while it lasts (a percentage, a speed). Shown beside
   * the text and readable on demand, but not announced at every update.
   */
  detail?: string;
}

function pluralize(count: number, singular: string): string {
  return `${count} ${count === 1 ? singular : `${singular}s`}`;
}

function joinDownloadParts(parts: string[]): string {
  if (parts.length <= 1) {
    return parts[0] ?? '';
  }

  return `${parts.slice(0, -1).join(', ')} & ${parts[parts.length - 1]}`;
}

function getCombinedDownloadStatus({
  appId,
  activeModelDownload,
  activeModelDownloadCount,
  installationProgress,
  runtimePending = false,
  runtimeInstallCount = 0,
}: {
  appId?: string | null;
  activeModelDownload?: ActiveModelDownload | null;
  activeModelDownloadCount: number;
  installationProgress?: InstallationProgress | null;
  runtimePending?: boolean;
  runtimeInstallCount?: number;
}): HeaderStatusInfo | null {
  const runtimeActive = runtimePending || Boolean(installationProgress && !installationProgress.completed_at);
  const modelCount = activeModelDownload ? Math.max(activeModelDownloadCount, 1) : 0;
  const runtimeCount = runtimeActive ? Math.max(runtimeInstallCount, 1) : 0;

  if (!runtimeActive) {
    return null;
  }

  const parts = [
    ...(modelCount > 0 ? [pluralize(modelCount, 'model')] : []),
    ...(runtimeCount > 0 ? [pluralize(runtimeCount, 'runtime')] : []),
  ];
  const modelSpeed = activeModelDownload?.speed && activeModelDownload.speed > 0
    ? activeModelDownload.speed
    : 0;
  const runtimeSpeed = installationProgress?.download_speed && installationProgress.download_speed > 0
    ? installationProgress.download_speed
    : 0;
  const totalSpeed = modelSpeed + runtimeSpeed;
  const downloadPresentation = getInstallationDownloadPresentation(appId, installationProgress);
  const runtimeDownloadExpected = installationProgress?.download_active === true ||
    installationProgress?.stage === 'download';
  const hasDownloadActivity =
    Boolean(activeModelDownload?.status === 'downloading') ||
    installationProgress?.stage === 'download' ||
    runtimeDownloadExpected ||
    totalSpeed > 0 ||
    downloadPresentation?.kind === 'measuring';
  // A measured speed is a figure beside the status, not announced; without
  // one, the runtime download's own state (such as measuring) is the status.
  const presentationInfo = totalSpeed > 0 || !downloadPresentation
    ? ''
    : ` · ${downloadPresentation.label.toLowerCase()}`;
  const activityVerb = hasDownloadActivity
    ? 'Downloading'
    : installationProgress?.stage === 'resolving' ? 'Preparing' : 'Installing';

  return {
    icon: Download,
    spinning: installationProgress?.stage === 'resolving',
    text: `${activityVerb} ${joinDownloadParts(parts)}${presentationInfo}`,
    ...(totalSpeed > 0 ? { detail: formatSpeed(totalSpeed) } : {}),
  };
}

/** The name the Library row shows, else the repository's last segment. */
function getActiveDownloadName(activeModelDownload: ActiveModelDownload): string {
  return activeModelDownload.modelName
    || activeModelDownload.repoId?.split('/').pop()
    || activeModelDownload.repoId
    || 'model';
}

/** "18.3 MB/s" once the backend has measured a speed above zero, else null. */
function getActiveDownloadSpeed(activeModelDownload: ActiveModelDownload): string | null {
  const speed = activeModelDownload.speed;
  return typeof speed === 'number' && Number.isFinite(speed) && speed > 0 ? formatSpeed(speed) : null;
}

/**
 * How far one download has come: its percentage when the total is known,
 * else the bytes that have arrived (never an invented 0%).
 */
function getActiveDownloadAmount(activeModelDownload: ActiveModelDownload): string | null {
  if (activeModelDownload.totalBytes !== null && activeModelDownload.totalBytes > 0) {
    return `${Math.max(0, Math.min(100, Math.round(activeModelDownload.progress * 100)))}%`;
  }
  return activeModelDownload.downloadedBytes !== null
    ? `${formatBytes(Math.max(0, activeModelDownload.downloadedBytes))} downloaded`
    : null;
}

function getActiveDownloadStatus(
  activeModelDownload: ActiveModelDownload,
  activeModelDownloadCount: number
): HeaderStatusInfo {
  const modelName = getActiveDownloadName(activeModelDownload);

  if (activeModelDownload.status === 'downloading') {
    // One download names its model and says how far it has come; several
    // are counted. The speed is the backend's, summed over every active
    // download, and absent until the backend has measured one.
    const several = activeModelDownloadCount > 1;
    const detail = [
      several ? null : getActiveDownloadAmount(activeModelDownload),
      getActiveDownloadSpeed(activeModelDownload),
    ].filter((part): part is string => part !== null).join(' · ');
    return {
      icon: Download,
      spinning: false,
      text: `Downloading ${several ? `${activeModelDownloadCount} models` : modelName}`,
      ...(detail ? { detail } : {}),
    };
  }

  if (activeModelDownload.status === 'queued') {
    return {
      icon: Download,
      spinning: false,
      text: `Queued model download · ${modelName}`,
    };
  }

  if (activeModelDownload.status === 'pausing') {
    return {
      icon: Download,
      spinning: false,
      text: `Pausing model download · ${modelName}`,
    };
  }

  return {
    icon: Download,
    spinning: false,
    text: `Cancelling model download · ${modelName}`,
  };
}

export function getHeaderStatusInfo({
  appId,
  activeModelDownload,
  activeModelDownloadCount,
  activeModelDownloadError = null,
  installationProgress,
  installingTag,
  modelLibraryLoaded,
  networkAvailable,
  runtimeInstallCount = 0,
}: {
  appId?: string | null;
  activeModelDownload?: ActiveModelDownload | null;
  activeModelDownloadCount: number;
  /** How many runtime installs the backend lists; the text counts them all. */
  runtimeInstallCount?: number;
  /** Why the download list could not be read; null when it was read. */
  activeModelDownloadError?: string | null;
  installationProgress?: InstallationProgress | null;
  installingTag?: string | null;
  modelLibraryLoaded?: boolean | null;
  networkAvailable?: boolean | null;
}): HeaderStatusInfo {
  const activity = getInstallActivityPresentation({ appId, installingTag, progress: installationProgress });
  const combinedDownloadStatus = getCombinedDownloadStatus({
    appId,
    activeModelDownload,
    activeModelDownloadCount,
    installationProgress,
    runtimePending: activity.active,
    runtimeInstallCount,
  });
  if (activity.active && activeModelDownload && activeModelDownload.status !== 'downloading') {
    const modelStatus = getActiveDownloadStatus(activeModelDownload, activeModelDownloadCount);
    const downloadPresentation = appId === 'torch'
      ? getInstallationDownloadPresentation(appId, installationProgress)
      : null;
    // A measured rate changes every update: it is a detail, not announced.
    const measured = downloadPresentation?.kind === 'measured';
    const downloadStatus = downloadPresentation && !measured
      ? ` · Torch download: ${downloadPresentation.label}`
      : '';
    const detail = [modelStatus.detail, measured ? `Torch download ${downloadPresentation.label}` : null]
      .filter(Boolean)
      .join(' · ');
    return {
      ...modelStatus,
      text: `${modelStatus.text}${downloadStatus} · ${appId === 'torch' ? 'Torch ' : ''}runtime: ${activity.phase}`,
      ...(detail ? { detail } : {}),
    };
  }
  const runtimeDownloadActive = installationProgress?.download_active === true ||
    installationProgress?.stage === 'download' ||
    (installationProgress?.download_speed ?? 0) > 0 ||
    getInstallationDownloadPresentation(appId, installationProgress) !== null;
  const modelDownloadActive = activeModelDownload?.status === 'downloading';
  if (
    appId === 'torch' && activity.active && installationProgress && combinedDownloadStatus &&
    (runtimeDownloadActive || modelDownloadActive)
  ) {
    return {
      ...combinedDownloadStatus,
      text: `${combinedDownloadStatus.text} · Torch: ${activity.phase}`,
    };
  }
  if (activity.active && !installationProgress && activeModelDownload && combinedDownloadStatus) {
    return {
      ...combinedDownloadStatus,
      text: `${combinedDownloadStatus.text} · ${activity.phase}`,
    };
  }
  if (activity.active && (appId === 'torch' || !installationProgress)) {
    return {
      icon: activity.indeterminate ? RefreshCw : Download,
      spinning: activity.indeterminate,
      text: appId === 'torch'
        ? `Installing Torch ${installingTag ?? installationProgress?.tag} · ${activity.phase}`
        : activity.phase,
    };
  }
  if (combinedDownloadStatus) {
    return combinedDownloadStatus;
  }

  if (activeModelDownload) {
    return getActiveDownloadStatus(activeModelDownload, activeModelDownloadCount);
  }

  if (
    networkAvailable === null ||
    networkAvailable === undefined ||
    modelLibraryLoaded === null ||
    modelLibraryLoaded === undefined
  ) {
    return {
      icon: RefreshCw,
      spinning: true,
      text: 'Checking network and model library...',
    };
  }

  if (!networkAvailable) {
    return {
      icon: WifiOff,
      spinning: false,
      text: 'Network unavailable',
    };
  }

  if (!modelLibraryLoaded) {
    return {
      icon: Clock,
      spinning: false,
      text: 'Model library database unavailable',
    };
  }

  if (activeModelDownloadError) {
    return {
      icon: AlertTriangle,
      spinning: false,
      text: `Download status unavailable: ${activeModelDownloadError}`,
    };
  }

  return {
    icon: Database,
    spinning: false,
    text: 'Network online · model library ready',
  };
}
