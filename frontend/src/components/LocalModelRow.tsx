import {
  ArrowRightLeft,
  ChevronDown,
  ChevronRight,
  Cpu,
  Download,
  FlaskConical,
  Gpu,
  HardDrive,
  Info,
  Link2,
  Pause,
  Play,
  RefreshCw,
  Split,
  Star,
  TriangleAlert,
  Unlink2,
} from 'lucide-react';
import type { ModelDeletionState } from '../hooks/useModelLibraryActions';
import type { ModelInfo, RelatedModelsState } from '../types/apps';
import type { ServedModelStatus } from '../types/api-serving';
import { HoldToDeleteButton, Tooltip } from './ui';
import { getLocalModelRowState, type LocalModelRowState } from './LocalModelRowState';
import { RelatedModelsPanel } from './RelatedModelsPanel';
import { hueStyle } from './calm/EngineGlyph';
import { KindIcon, Modalities } from './calm/kinds';
import { formatGb } from './calm/format';
import { formatDownloadedBytes } from '../utils/formatters';
import type { ModelLocationView } from '../hooks/useLibraryVolumes';
import type { ReactNode } from 'react';

/** How the library names an engine in a row badge. */
export interface RowEngineInfo {
  name: string;
  iconSrc: string;
}

interface LocalModelRowProps {
  deletionState?: ModelDeletionState;
  downloadErrors?: Record<string, string>;
  excludedModels: Set<string>;
  expandedRelated: Set<string>;
  model: ModelInfo;
  isLoading: boolean;
  isServingUnavailable?: boolean;
  recoveringPartialModelIds?: Set<string>;
  relatedModelsById: Record<string, RelatedModelsState>;
  /** The engine page whose link toggle this row shows, if any. */
  selectedAppId: string | null;
  servedStatus: ServedModelStatus | null;
  starredModels: Set<string>;
  engineInfo: (provider: string) => RowEngineInfo;
  /** Rendered in place of the run button while the model is loaded. */
  stopControl?: ReactNode;
  /** Where the model's files are when not plainly in the library (ADR 0013). */
  location?: ModelLocationView | null;
  onCancelDownload?: (downloadKey: string) => void;
  /** Checks a partial download again: the backend reassesses it. */
  onCheckRecoveryAgain?: (modelId: string) => void | Promise<void>;
  onDeleteModel?: (modelId: string) => void | Promise<void>;
  onConvertModel?: (model: ModelInfo) => void;
  onOpenMetadata: (modelId: string, modelName: string) => void;
  onOpenRelatedUrl: (url: string) => void;
  onPauseDownload?: (repoId: string) => void;
  onRecoverPartialDownload?: (model: ModelInfo) => void;
  onResumeDownload?: (repoId: string) => void;
  onServeModel?: (model: ModelInfo) => void;
  onToggleLink: (modelId: string) => void;
  onToggleRelated: (modelId: string) => void;
  onToggleStar: (modelId: string) => void;
}

function Act({
  label,
  onClick,
  children,
  reveal = false,
  go = false,
  disabled = false,
  pressed,
  className = '',
}: {
  label: string;
  onClick?: () => void;
  children: ReactNode;
  reveal?: boolean;
  go?: boolean;
  disabled?: boolean;
  pressed?: boolean;
  className?: string;
}) {
  return (
    <Tooltip content={label}>
      <button
        type="button"
        className={`act${reveal ? ' reveal' : ''}${go ? ' go' : ''} ${className}`}
        aria-label={label}
        aria-pressed={pressed}
        onClick={onClick}
        disabled={disabled}
      >
        {children}
      </button>
    </Tooltip>
  );
}

function placementIcon(row: ServedModelStatus) {
  if (row.device_mode === 'cpu') return <Cpu className="i xs" aria-hidden="true" />;
  if (row.device_mode === 'hybrid') return <Split className="i xs" aria-hidden="true" />;
  return <Gpu className="i xs" aria-hidden="true" />;
}

function placementText(row: ServedModelStatus): string {
  switch (row.device_mode) {
    case 'cpu':
      return 'CPU';
    case 'hybrid':
      return 'GPU and CPU';
    case 'gpu':
    case 'specific_device':
      return 'GPU';
    default:
      return 'automatic placement';
  }
}

/** ", 42%" for the bytes of the selected artifact already present; empty when unknown. */
function partialPercent(model: ModelInfo): string {
  const progress = model.downloadProgress;
  if (typeof progress !== 'number' || !Number.isFinite(progress)) {
    return '';
  }
  const bounded = Math.min(0.99, Math.max(0, progress));
  return bounded > 0 && bounded < 0.01 ? ', <1%' : `, ${Math.round(bounded * 100)}%`;
}

/** A mark beside the progress whose tooltip lists a download's notices. */
function DownloadNoticeMark({ notices }: { notices?: string[] }) {
  if (!notices || notices.length === 0) {
    return null;
  }
  return (
    <Tooltip content={notices.join(' ')}>
      <span className="note" aria-label={`${notices.length} download notice(s)`}>
        <Info className="i xs" aria-hidden="true" />
      </span>
    </Tooltip>
  );
}

function downloadPercent(rowState: LocalModelRowState): number {
  return Math.round(rowState.ringDegrees / 3.6);
}

/**
 * "3.8 GB downloaded · 183.0 KB/s": what a download without a known total
 * reports instead of a percentage, which would read 0% while bytes arrive.
 */
export function downloadedBytesLabel(model: ModelInfo, withSpeed: boolean): string {
  return formatDownloadedBytes(model.downloadedBytes, withSpeed ? model.downloadSpeed : undefined);
}

/**
 * A model on another library volume: moving (with progress), offline or
 * stopped part way (with the backend's reason), or simply stored there.
 */
function LocationStatus({ model, location }: { model: ModelInfo; location: ModelLocationView }) {
  if (location.state === 'moving' && location.move) {
    const percent = location.move.percent;
    const label = location.move.direction === 'to_primary'
      ? `Moving back from ${location.volumeLabel}, ${percent}%`
      : `Moving to ${location.volumeLabel}, ${percent}%`;
    return (
      <div className="prog">
        <div
          className="track"
          role="progressbar"
          aria-label={`${model.name} move`}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
          aria-valuetext={label}
        >
          <div className="fill" style={{ width: `${percent}%` }} />
        </div>
        <span>{`${percent}%`}</span>
      </div>
    );
  }
  if (location.state === 'offline' || location.state === 'interrupted') {
    const text = location.state === 'offline' ? 'Offline' : 'Move interrupted';
    const reason = location.reason ?? `${location.volumeLabel} is not available.`;
    return (
      <Tooltip content={`${location.volumeLabel}: ${reason}`}>
        <span className="warn" aria-label={`${text}: ${location.volumeLabel}. ${reason}`}>
          <TriangleAlert className="i sm" aria-hidden="true" />
          <span className="txt" aria-hidden="true">{text}</span>
        </span>
      </Tooltip>
    );
  }
  return (
    <Tooltip content={`Stored on ${location.volumeLabel}`}>
      <span className="note location" aria-label={`Stored on ${location.volumeLabel}`}>
        <HardDrive className="i xs" aria-hidden="true" />
        <span className="txt" aria-hidden="true">{location.volumeLabel}</span>
      </span>
    </Tooltip>
  );
}

function RowStatus({
  model,
  rowState,
  servedStatus,
  isLoading,
  isServingUnavailable,
  engineInfo,
  location,
}: {
  model: ModelInfo;
  rowState: LocalModelRowState;
  servedStatus: ServedModelStatus | null;
  isLoading: boolean;
  isServingUnavailable: boolean;
  engineInfo: (provider: string) => RowEngineInfo;
  location: ModelLocationView | null;
}) {
  if (model.provenance === 'activity') {
    return <span className="note">Download activity · {model.downloadStatus}</span>;
  }
  if (rowState.isDownloading && !rowState.isQueued && !rowState.hasKnownTotal) {
    const stopped = rowState.isPaused || model.downloadStatus === 'error';
    const bytes = downloadedBytesLabel(model, !stopped);
    const label = model.downloadStatus === 'error'
      ? `Failed · ${bytes}`
      : rowState.isPaused
        ? `Paused · ${bytes}`
        : `Downloading · ${bytes}`;
    return (
      <div className={`prog${stopped ? ' paused' : ''}`}>
        <div
          className="track"
          role="progressbar"
          aria-label={`${model.name} download`}
          aria-valuetext={label}
        />
        <span>{bytes}</span>
        <DownloadNoticeMark notices={model.downloadNotices} />
      </div>
    );
  }
  if (rowState.isDownloading) {
    const percent = downloadPercent(rowState);
    const label = rowState.isQueued
      ? 'Queued'
      : model.downloadStatus === 'error'
        ? `Failed at ${percent}%`
        : rowState.isPaused
          ? `Paused at ${percent}%`
          : `Downloading, ${percent}%`;
    return (
      <div className={`prog${rowState.isPaused || model.downloadStatus === 'error' ? ' paused' : ''}`}>
        <div
          className="track"
          role="progressbar"
          aria-label={`${model.name} download`}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={rowState.isQueued ? undefined : percent}
          aria-valuetext={label}
        >
          <div className="fill" style={{ width: `${percent}%` }} />
        </div>
        <span>{rowState.isQueued ? 'Queued' : `${percent}%`}</span>
        <DownloadNoticeMark notices={model.downloadNotices} />
      </div>
    );
  }
  if (model.hasIntegrityIssue) {
    return (
      <Tooltip content={model.integrityIssueMessage ?? 'A file does not match its record.'}>
        <span className="warn">
          <TriangleAlert className="i sm" aria-hidden="true" />
          <span className="txt">Damaged file</span>
        </span>
      </Tooltip>
    );
  }
  if (rowState.isPartialDownload) {
    return (
      <Tooltip content={rowState.partialError ?? 'Some expected files are missing.'}>
        <span className="warn">
          <TriangleAlert className="i sm" aria-hidden="true" />
          <span className="txt">Partial download{partialPercent(model)}</span>
        </span>
      </Tooltip>
    );
  }
  if (location && location.state !== 'online') {
    return <LocationStatus model={model} location={location} />;
  }
  if (servedStatus) {
    const engine = engineInfo(servedStatus.provider);
    const memory = servedStatus.memory_bytes ? formatGb(servedStatus.memory_bytes) : null;
    const text = `Loaded in ${engine.name}, ${placementText(servedStatus)}${
      memory ? `, ${memory}` : ''
    }${servedStatus.context_size ? `, context ${servedStatus.context_size} tokens` : ''}${
      servedStatus.endpoint_url ? ` at ${servedStatus.endpoint_url}` : ''
    }.`;
    const badge = (
      <Tooltip content={text}>
        <span className="badge" style={hueStyle(servedStatus.provider)}>
          <span className="sr">{text}</span>
          <span className="e">
            <img src={engine.iconSrc} alt="" />
            <span className="pip" />
          </span>
          <span className="where">{placementIcon(servedStatus)}</span>
          <span className="txt" aria-hidden="true">{memory ?? 'Loaded'}</span>
        </span>
      </Tooltip>
    );
    return isLoading ? (
      <>
        {badge}
        <span className="badge loading">Loading</span>
      </>
    ) : (
      badge
    );
  }
  if (isLoading) {
    return <span className="badge loading">Loading</span>;
  }
  if (isServingUnavailable) {
    return (
      <span className="warn">
        <TriangleAlert className="i sm" aria-hidden="true" />
        <span className="txt">Unavailable</span>
      </span>
    );
  }
  return location ? <LocationStatus model={model} location={location} /> : null;
}

/**
 * One library model: star, kind, name, format, quantization, size, inputs to
 * outputs, what it is doing now, and its actions. Secondary actions stay out
 * of sight until the row is hovered or focused.
 */
export function LocalModelRow({
  deletionState,
  downloadErrors,
  excludedModels,
  expandedRelated,
  model,
  isLoading,
  isServingUnavailable = false,
  recoveringPartialModelIds,
  relatedModelsById,
  selectedAppId,
  servedStatus,
  starredModels,
  engineInfo,
  stopControl,
  location = null,
  onCancelDownload,
  onCheckRecoveryAgain,
  onDeleteModel,
  onConvertModel,
  onOpenMetadata,
  onOpenRelatedUrl,
  onPauseDownload,
  onRecoverPartialDownload,
  onResumeDownload,
  onServeModel,
  onToggleLink,
  onToggleRelated,
  onToggleStar,
}: LocalModelRowProps) {
  const isReadOnly = model.provenance === 'cached';
  const rowState = getLocalModelRowState({
    canPauseDownload: Boolean(onPauseDownload),
    canRecoverDownload: Boolean(onRecoverPartialDownload),
    canResumeDownload: Boolean(onResumeDownload),
    downloadErrors,
    excludedModels,
    expandedRelated,
    model,
    recoveringPartialModelIds,
    relatedModelsById,
    starredModels,
  });
  const downloadKey = model.downloadKey ?? model.downloadRepoId;
  const canConvert =
    Boolean(onConvertModel) &&
    !rowState.isPartialDownload &&
    !model.hasIntegrityIssue &&
    (model.primaryFormat === 'gguf' || model.primaryFormat === 'safetensors');
  const format = model.format
    ? model.format.toLowerCase() === 'safetensors'
      ? 'Safetensors'
      : model.format.toUpperCase()
    : '';
  const isLoaded = servedStatus?.load_state === 'loaded';
  const subtitle = [
    model.repoId?.split('/')[0],
    model.hasDependencies ? 'with dependencies' : null,
    model.adapter ? 'adapter' : null,
    model.wasDequantized ? 'dequantized' : null,
  ]
    .filter(Boolean)
    .join(', ');

  return (
    <li
      className={`row${isLoaded ? ' is-loaded' : ''}`}
      style={servedStatus ? hueStyle(servedStatus.provider) : undefined}
      data-model={model.id}
    >
      {isReadOnly ? (
        <span />
      ) : (
        <Tooltip content={rowState.isStarred ? 'Starred' : 'Star'}>
          <button
            type="button"
            className="star"
            aria-label={`Star ${model.name}`}
            aria-pressed={rowState.isStarred}
            onClick={() => onToggleStar(model.id)}
            disabled={rowState.isDownloading}
          >
            <Star className="i sm" aria-hidden="true" />
          </button>
        </Tooltip>
      )}
      <KindIcon category={model.category} />
      <span className="name">
        <span className="n1" title={model.name}>{model.name}</span>
        <span className="n2" title={subtitle || undefined}>{subtitle || ' '}</span>
      </span>
      <span className="cell fmt" title={format || undefined}>{format}</span>
      <span className="cell quant" title={model.quant || undefined}>{model.quant ?? ''}</span>
      <span className="cell size">{model.size && model.provenance !== 'activity' ? formatGb(model.size) : ''}</span>
      <Modalities inputs={model.inputModalities ?? []} outputs={model.outputModalities ?? []} />
      <span className="status">
        <RowStatus
          model={model}
          rowState={rowState}
          servedStatus={servedStatus}
          isLoading={isLoading}
          isServingUnavailable={isServingUnavailable}
          engineInfo={engineInfo}
          location={location}
        />
      </span>
      {isReadOnly ? (
        <span />
      ) : (
        <div className="actions">
          {rowState.canShowRelated && (
            <Act
              label={rowState.isExpanded ? 'Hide related models' : 'Show related models'}
              onClick={() => onToggleRelated(model.id)}
              pressed={rowState.isExpanded}
              reveal={!rowState.isExpanded}
            >
              {rowState.isExpanded ? (
                <ChevronDown className="i sm" aria-hidden="true" />
              ) : (
                <ChevronRight className="i sm" aria-hidden="true" />
              )}
            </Act>
          )}
          {rowState.isDownloading ? (
            <>
              {(rowState.canPause || rowState.canResume) && downloadKey && (
                <Act
                  label={rowState.canPause ? 'Pause download' : model.downloadStatus === 'error' ? 'Retry download' : 'Resume download'}
                  onClick={() =>
                    rowState.canPause ? onPauseDownload?.(downloadKey) : onResumeDownload?.(downloadKey)
                  }
                >
                  {rowState.canPause ? <Pause className="i sm" aria-hidden="true" /> : <Play className="i sm" aria-hidden="true" />}
                </Act>
              )}
              {onCancelDownload && downloadKey && (
                <HoldToDeleteButton
                  className="act"
                  onDelete={() => onCancelDownload(downloadKey)}
                  tooltip="Hold to cancel the download"
                />
              )}
            </>
          ) : (
            <>
              <Act label="Details and notes" reveal onClick={() => onOpenMetadata(model.id, model.name)}>
                <Info className="i sm" aria-hidden="true" />
              </Act>
              {selectedAppId && (
                <Act
                  label={rowState.isLinked ? `Linked: visible in ${selectedAppId}` : `Not linked: hidden from ${selectedAppId}`}
                  onClick={() => onToggleLink(model.id)}
                  pressed={rowState.isLinked}
                  disabled={rowState.isPartialDownload}
                  className={rowState.isLinked ? 'on' : ''}
                >
                  {rowState.isLinked ? <Link2 className="i sm" aria-hidden="true" /> : <Unlink2 className="i sm" aria-hidden="true" />}
                </Act>
              )}
              {canConvert && !isLoaded && (
                <Act
                  label={`Convert to ${model.primaryFormat === 'gguf' ? 'safetensors' : 'GGUF'}`}
                  reveal
                  onClick={() => onConvertModel?.(model)}
                >
                  <ArrowRightLeft className="i sm" aria-hidden="true" />
                </Act>
              )}
              {onDeleteModel && !isLoaded && (
                // When the backend offers removal as the way out of a partial
                // download it cannot resume, the action stays in view.
                <HoldToDeleteButton
                  className={rowState.canRemovePartial ? 'act hold' : 'act reveal hold'}
                  onDelete={() => onDeleteModel(model.id)}
                  disabled={deletionState?.status === 'deleting'}
                  tooltip={rowState.canRemovePartial ? 'Hold to remove this partial download' : 'Hold to delete'}
                />
              )}
              {rowState.canRetryRecovery && onCheckRecoveryAgain && (
                // The backend names something the user can fix; this checks
                // the download again once they have.
                <Act
                  label="Check again"
                  onClick={() => {
                    // Listing the models reports its own failures; a failed
                    // check leaves the row as it was.
                    Promise.resolve(onCheckRecoveryAgain(model.id)).catch(() => undefined);
                  }}
                >
                  <RefreshCw className="i sm" aria-hidden="true" />
                </Act>
              )}
              {(rowState.hasRetainedProgressRing || rowState.canRecoverPartial) && !rowState.recoveryUnavailable && (
                <Act
                  label={
                    !rowState.canRecoverPartial || !onRecoverPartialDownload
                      ? (rowState.partialError ?? 'Partial download')
                      : rowState.isRecoveringPartial
                        ? 'Resuming partial download...'
                        : `Resume partial download (${downloadPercent(rowState)}%)`
                  }
                  go
                  onClick={() => onRecoverPartialDownload?.(model)}
                  disabled={!rowState.canRecoverPartial || rowState.isRecoveringPartial || !onRecoverPartialDownload}
                >
                  <Download className="i sm" aria-hidden="true" />
                </Act>
              )}
              {model.hasIntegrityIssue && (
                <Act label="See which file is damaged" onClick={() => onOpenMetadata(model.id, model.name)}>
                  <TriangleAlert className="i sm" aria-hidden="true" />
                </Act>
              )}
              {isLoaded && stopControl ? (
                <>
                  {onServeModel && (
                    // The run panel of a running model is where it can be tried.
                    <Act label={`Try ${model.name}`} onClick={() => onServeModel(model)}>
                      <FlaskConical className="i sm" aria-hidden="true" />
                    </Act>
                  )}
                  {stopControl}
                </>
              ) : onServeModel ? (
                <Act
                  label={
                    isLoaded ? `${model.name} is running` : isLoading ? `${model.name} is loading` : `Run ${model.name}`
                  }
                  go
                  onClick={() => onServeModel(model)}
                  disabled={rowState.isPartialDownload}
                >
                  <Play className="i sm" aria-hidden="true" />
                </Act>
              ) : null}
            </>
          )}
        </div>
      )}
      {!isReadOnly && rowState.downloadError && (
        <div role="alert" className="row-extra error">
          {model.downloadStatus === 'error' ? 'Download failed: ' : 'Download action failed: '}
          {rowState.downloadError}
        </div>
      )}
      {!isReadOnly && rowState.partialError && !rowState.isDownloading && (
        <div className="row-extra note">{rowState.partialError}</div>
      )}
      {!isReadOnly && rowState.isDownloading && (model.downloadNotices?.length ?? 0) > 0 && (
        // Non-fatal events of the download, such as a file fetched whole.
        <ul className="row-extra note" aria-label={`${model.name} download notices`}>
          {model.downloadNotices?.map((notice) => <li key={notice}>{notice}</li>)}
        </ul>
      )}
      {!isReadOnly && deletionState?.status === 'error' && (
        <div role="alert" className="row-extra error">
          Could not delete the model: {deletionState.message}
        </div>
      )}
      {!isReadOnly && rowState.canShowRelated && rowState.isExpanded && (
        <div className="row-extra">
          <RelatedModelsPanel
            error={rowState.relatedState?.error}
            relatedModels={rowState.relatedModels}
            relatedStatus={rowState.relatedStatus}
            onOpenRelatedUrl={onOpenRelatedUrl}
          />
        </div>
      )}
    </li>
  );
}
