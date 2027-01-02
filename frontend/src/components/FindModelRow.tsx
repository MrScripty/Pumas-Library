/**
 * One Hugging Face search result in the calm Find models view: kind, name,
 * developer, formats, quantizations, size, downloads, update date, the engines
 * the backend says run it (its task and formats), and one button per download
 * choice, marked when the library already holds it. A download in progress
 * shows the same progress, pause, resume and hold-to-cancel controls as a
 * Library row.
 */

import { Check, ChevronDown, Download, ExternalLink, KeyRound, Pause, Play, Plus, UserRound } from 'lucide-react';
import type { MouseEvent } from 'react';
import type { RemoteModelInfo } from '../types/apps';
import type { DownloadStatus } from '../hooks/modelDownloadState';
import { formatBytes } from '../utils/formatters';
import { formatDownloadSize, formatDownloads, formatReleaseDate } from '../utils/modelFormatters';
import { HoldToDeleteButton, Popover, Tooltip, type PopoverTriggerProps } from './ui';
import { ModelKindIcon } from './ModelKindIcon';
import { RemoteModelDownloadMenu } from './RemoteModelDownloadMenu';
import {
  collectSelectedRemoteFilenames,
  formatDownloadRetryHint,
  getRemoteDownloadFlags,
  getRemoteDownloadOptions,
  getRemoteQuantLabels,
  getSelectedRemoteTotalBytes,
  hasExactDownloadDetails,
  hasRemoteFileGroups,
  type RemoteDownloadFlags,
  type RemoteDownloadOption,
} from './RemoteModelListItemState';
import { DownloadProgress, type DownloadPhase } from './calm/DownloadProgress';
import { EngineIcon } from './calm/EngineIcon';
import { hueStyle } from './calm/EngineGlyph';
import { RowAct } from './calm/RowAct';
import type { RowEngineInfo } from './LocalModelRow';

/**
 * Up to this many single-file choices show as their own buttons, as in the
 * mockup; more, or multi-file groups, are chosen in the download menu. A
 * presentation choice only: the menu always lists every choice.
 */
const INLINE_CHOICES = 3;

const SEEN_WITH_LABEL = {
  anonymous: 'anonymously',
  token: 'with your Hugging Face token',
  unrecorded: 'not recorded',
} as const;

const VISIBILITY_LABEL = {
  'public-ungated': 'public',
  gated: 'gated',
  private: 'private',
  unknown: 'not recorded',
} as const;

export interface FindModelRowProps {
  model: RemoteModelInfo;
  downloadKey: string;
  downloadStatus?: DownloadStatus | undefined;
  activeArtifactLabels?: string[];
  modelError?: string | undefined;
  isHydratingDetails: boolean;
  hasHydratedDetails?: boolean;
  hydrationError?: string | undefined;
  /** A saved observation: no download choices until a live search. */
  isCached?: boolean;
  isMenuOpen: boolean;
  selectedGroups: Set<string>;
  onToggleMenu: () => void;
  onCloseMenu: () => void;
  onToggleGroup: (label: string) => void;
  onClearSelection: () => void;
  onHydrateModelDetails?: ((model: RemoteModelInfo) => Promise<void>) | undefined;
  onStartDownload: (model: RemoteModelInfo, quant?: string | null, filenames?: string[] | null) => Promise<void>;
  onCancelDownload: (downloadKey: string) => Promise<void>;
  onPauseDownload: (downloadKey: string) => Promise<void>;
  onResumeDownload: (downloadKey: string) => Promise<void>;
  onOpenUrl: (url: string) => void;
  onSearchDeveloper?: ((developer: string) => void) | undefined;
  onHfAuthClick?: (() => void) | undefined;
  /** How an engine is drawn, as on Library rows; names come from the backend. */
  engineInfo?: ((provider: string) => RowEngineInfo) | undefined;
}

/** "4.1 GB", "1.20-8.50 GB", or null when no size is known yet. */
function sizeRangeText(model: RemoteModelInfo): string | null {
  const sizes = (model.downloadOptions ?? [])
    .map((option) => option.sizeBytes)
    .filter((size): size is number => typeof size === 'number' && size > 0);
  if (sizes.length > 1) {
    const value = (bytes: number) => {
      const gb = bytes / 1024 ** 3;
      return gb >= 10 ? gb.toFixed(1) : gb.toFixed(2);
    };
    return `${value(Math.min(...sizes))}-${value(Math.max(...sizes))} GB`;
  }
  if (sizes.length === 1) {
    return formatDownloadSize(sizes[0]);
  }
  if (typeof model.totalSizeBytes === 'number' && model.totalSizeBytes > 0) {
    return formatDownloadSize(model.totalSizeBytes);
  }
  return null;
}

function optionSize(option: RemoteDownloadOption): string | null {
  return typeof option.sizeBytes === 'number' && option.sizeBytes > 0 ? formatDownloadSize(option.sizeBytes) : null;
}

/** "Download Q4_K_M, 4.1 GB, with 20 KB of card, license and code". */
function choiceLabel(option: RemoteDownloadOption): string {
  const size = optionSize(option);
  const companion =
    typeof option.companionSizeBytes === 'number' && option.companionSizeBytes > 0
      ? `, with ${formatBytes(option.companionSizeBytes)} of card, license and code`
      : '';
  return `Download ${option.quant}, ${size ?? 'size unknown'}${companion}`;
}

/** The library already holds this choice (the backend's answer, never a repository match here). */
function isHeld(option: RemoteDownloadOption): boolean {
  return (option.libraryModelIds?.length ?? 0) > 0;
}

function downloadPhase(flags: RemoteDownloadFlags): DownloadPhase | null {
  if (flags.isQueued) return 'queued';
  if (flags.isDownloading) return 'active';
  if (flags.isPaused) return 'paused';
  if (flags.isErrored) return 'failed';
  return null;
}

export function FindModelRow({
  model,
  downloadKey,
  downloadStatus,
  activeArtifactLabels = [],
  modelError,
  isHydratingDetails,
  hasHydratedDetails = false,
  hydrationError,
  isCached = false,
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
  engineInfo,
}: FindModelRowProps) {
  const flags = getRemoteDownloadFlags(downloadStatus);
  const phase = downloadPhase(flags);
  const retryHint = formatDownloadRetryHint(downloadStatus);
  const hasExactDetails = !isCached && (hasHydratedDetails || hasExactDownloadDetails(model));
  const downloadOptions = isCached
    ? []
    : hasHydratedDetails ? model.downloadOptions ?? [] : getRemoteDownloadOptions(model);
  const hasFileGroups = hasRemoteFileGroups(downloadOptions);
  const quantLabels = isCached ? model.quants : getRemoteQuantLabels(downloadOptions, hasFileGroups);
  const selectedTotalBytes = getSelectedRemoteTotalBytes(downloadOptions, selectedGroups);
  const isActive = flags.isDownloading;
  const isStopped = flags.isPaused || flags.isErrored;
  // While a download runs or waits, its controls take the row; another
  // choice is queued from the menu.
  const inlineChoices =
    !isActive && !isStopped && hasExactDetails && !hasFileGroups &&
    downloadOptions.length > 0 && downloadOptions.length <= INLINE_CHOICES
      ? downloadOptions
      : [];
  const canQueueAnother = !isCached && isActive && downloadOptions.length > 0;
  const canChoose =
    !isCached && !isActive && !isStopped &&
    ((!hasExactDetails && Boolean(onHydrateModelDetails)) || hasExactDetails || downloadOptions.length > 0);
  const sizeText = isCached ? 'Download details require online check' : sizeRangeText(model);
  const formats = model.formats.length ? model.formats.map((format) => format.toUpperCase()).join(', ') : 'Unknown format';
  const engines = (model.runtimeProviders ?? []).filter((provider) => provider.runnable);
  const engineNames = engines.map((provider) => provider.display_name || provider.provider).join(', ');
  // The backend could not read the result's task, so these engines only load its format.
  const formatOnly = model.servingTask?.state === 'unknown';

  const openMenu = (triggerProps: PopoverTriggerProps) => (event: MouseEvent<HTMLButtonElement>) => {
    triggerProps.onClick(event);
    if (!isMenuOpen && !hasExactDetails && !hydrationError && onHydrateModelDetails) {
      void onHydrateModelDetails(model);
    }
  };

  const renderActions = (triggerProps?: PopoverTriggerProps) => (
    <>
      {inlineChoices.map((option) => {
        const size = optionSize(option);
        if (isHeld(option)) {
          return (
            <Tooltip key={option.quant} content="Already in your library">
              <span className="qbtn have" aria-label={`${option.quant}, already in your library`}>
                <Check className="i xs" aria-hidden="true" />
                {option.quant}
              </span>
            </Tooltip>
          );
        }
        const label = choiceLabel(option);
        return (
          <Tooltip key={option.quant} content={label}>
            <button
              type="button"
              className="qbtn"
              aria-label={label}
              onClick={() => {
                onCloseMenu();
                void onStartDownload(model, option.quant);
              }}
            >
              <Download className="i xs" aria-hidden="true" />
              {option.quant}
              {size && <span className="s">{size}</span>}
            </button>
          </Tooltip>
        );
      })}
      {canChoose && triggerProps && (
        // One trigger across hydration, so an open menu stays open while its
        // details load: a quiet chevron beside the inline choices, a labelled
        // button when it is the only way to download.
        <button
          type="button"
          {...triggerProps}
          onClick={openMenu(triggerProps)}
          className={inlineChoices.length > 0 ? 'act' : 'qbtn'}
          aria-label="Download options"
          title={inlineChoices.length > 0 ? 'More download choices' : 'Choose what to download'}
        >
          {inlineChoices.length > 0 ? (
            <ChevronDown className="i sm" aria-hidden="true" />
          ) : (
            <>
              <Download className="i xs" aria-hidden="true" />
              Download
              <ChevronDown className="i xs" aria-hidden="true" />
            </>
          )}
        </button>
      )}
      {canQueueAnother && triggerProps && (
        <button
          type="button"
          {...triggerProps}
          className="act"
          aria-label="Queue another download"
          title="Queue another download"
        >
          <Plus className="i sm" aria-hidden="true" />
        </button>
      )}
      {isActive && !flags.isQueued && !flags.isPausing && (
        <RowAct label={isCached ? 'Pause existing download' : 'Pause download'} onClick={() => void onPauseDownload(downloadKey)}>
          <Pause className="i sm" aria-hidden="true" />
        </RowAct>
      )}
      {isStopped && (
        <RowAct
          label={isCached ? 'Resume existing download' : flags.isPaused ? 'Resume download' : 'Retry download'}
          onClick={() => void onResumeDownload(downloadKey)}
        >
          <Play className="i sm" aria-hidden="true" />
        </RowAct>
      )}
      {(isActive || isStopped) && (
        <HoldToDeleteButton
          className="act"
          onDelete={() => onCancelDownload(downloadKey)}
          tooltip={
            isCached
              ? 'Hold to cancel the existing download'
              : isStopped
                ? 'Hold to cancel the download and delete its partial files'
                : 'Hold to cancel the download'
          }
        />
      )}
      <RowAct label={`Open ${model.name} on Hugging Face`} reveal onClick={() => onOpenUrl(model.url)}>
        <ExternalLink className="i sm" aria-hidden="true" />
      </RowAct>
    </>
  );

  return (
    <li className="result" data-repo={model.repoId}>
      <span className="kind" role="img" aria-label={model.kind || 'Unknown kind'} title={model.kind || undefined}>
        <ModelKindIcon kind={model.kind} />
      </span>
      <span className="name">
        <span className="n1" title={model.name}>{model.name}</span>
        <span className="meta">
          {model.developer && (onSearchDeveloper ? (
            <Tooltip content={`Search models by ${model.developer}`}>
              <button
                type="button"
                className="dev"
                aria-label={`Search models by ${model.developer}`}
                onClick={() => onSearchDeveloper(model.developer)}
              >
                <UserRound className="i xs" aria-hidden="true" />
                {model.developer}
              </button>
            </Tooltip>
          ) : (
            <span>
              <UserRound className="i xs" aria-hidden="true" />
              {model.developer}
            </span>
          ))}
          <span className="fmt" title="Formats">{formats}</span>
          {quantLabels.length > 0 && inlineChoices.length === 0 && (
            <span title="Quantizations">{quantLabels.join(', ')}</span>
          )}
          {sizeText && <span title="Download size">{sizeText}</span>}
          {typeof model.downloads === 'number' && (
            <span aria-label={`${formatDownloads(model.downloads)} downloads`} title="Downloads">
              <Download className="i xs" aria-hidden="true" />
              <span aria-hidden="true">{formatDownloads(model.downloads)}</span>
            </span>
          )}
          {model.releaseDate && <span>Updated {formatReleaseDate(model.releaseDate)}</span>}
          {!isCached && model.cached && model.observedAt && (
            <span title="From Pumas' saved results, not from this search's answer by Hugging Face">
              Saved, last seen <time dateTime={model.observedAt}>{formatReleaseDate(model.observedAt)}</time>
            </span>
          )}
          {!isCached && model.cached && model.seenWith === 'token' && (
            <span title="It may be private or gated for others">Seen with your Hugging Face token</span>
          )}
          {engines.length > 0 && (
            <span className="engines-meta" title={model.servingTask?.reason ?? 'Engines that run it'}>
              {formatOnly && <span aria-hidden="true">Loads its format:</span>}
              <span className="sr">{formatOnly ? 'Loads its format, task unknown:' : 'Runs on'} {engineNames}</span>
              {engines.map((provider) => {
                const iconSrc = engineInfo?.(provider.provider).iconSrc;
                return (
                  <span key={provider.provider} className="emeta" style={hueStyle(provider.provider)} aria-hidden="true">
                    {iconSrc && <EngineIcon src={iconSrc} />}
                    {provider.display_name || provider.provider}
                  </span>
                );
              })}
            </span>
          )}
        </span>
      </span>
      <span className="status">
        {phase && (
          <DownloadProgress
            name={model.name}
            phase={phase}
            percent={flags.hasKnownTotal ? Math.round((downloadStatus?.progress ?? 0) * 100) : null}
            downloadedBytes={downloadStatus?.downloadedBytes}
            speed={downloadStatus?.speed}
            notices={downloadStatus?.notices}
          />
        )}
      </span>
      {isCached || (!canChoose && !canQueueAnother) ? (
        <div className="quants">{renderActions()}</div>
      ) : (
        <Popover
          isOpen={isMenuOpen}
          label={`Download options for ${model.name}`}
          onOpenChange={(open) => {
            if (open === isMenuOpen) return;
            if (open) onToggleMenu();
            else onCloseMenu();
          }}
          rootClassName="quants menu-anchor"
          contentClassName="menu"
          trigger={(triggerProps) => renderActions(triggerProps)}
        >
          <RemoteModelDownloadMenu
            downloadOptions={downloadOptions}
            hasExactDetails={hasExactDetails}
            hasFileGroups={hasFileGroups}
            isHydratingDetails={isHydratingDetails}
            hydrationError={hydrationError}
            onLoadDetails={onHydrateModelDetails ? () => { void onHydrateModelDetails(model); } : undefined}
            model={model}
            selectedGroups={selectedGroups}
            selectedTotalBytes={selectedTotalBytes}
            onClearSelection={onClearSelection}
            onCloseMenu={onCloseMenu}
            onStartDownload={onStartDownload}
            onToggleGroup={onToggleGroup}
            collectSelectedFilenames={() => collectSelectedRemoteFilenames(downloadOptions, selectedGroups)}
          />
        </Popover>
      )}
      {model.cachedDiscovery && (
        <div className="row-extra cached" aria-label="Cached discovery observation">
          <p className="h">
            {model.cachedDiscovery.freshness === 'stale' ? 'Cached observation · stale' : 'Cached observation · kept until the cache size limit removes it'}
          </p>
          <p className="wrap">Source: {model.cachedDiscovery.sourceUrl}</p>
          <p>Seen: {SEEN_WITH_LABEL[model.cachedDiscovery.seenWith ?? 'unrecorded']}</p>
          {model.cachedDiscovery.visibilityObserved !== 'public-ungated' && (
            <p>Access when observed: {VISIBILITY_LABEL[model.cachedDiscovery.visibilityObserved]}</p>
          )}
          <p>Observed: <time dateTime={model.cachedDiscovery.observedAt}>{model.cachedDiscovery.observedAt}</time></p>
          {model.cachedDiscovery.freshUntil && (
            <p>Cache freshness until: <time dateTime={model.cachedDiscovery.freshUntil}>{model.cachedDiscovery.freshUntil}</time></p>
          )}
          <p className="wrap">Revision observed: <code>{model.cachedDiscovery.revisionObserved ?? 'Not recorded'}</code></p>
          <p>Saved metadata does not confirm current access, download selection or backend readiness.</p>
        </div>
      )}
      {isCached && <div className="row-extra note">Switch to Hugging Face search for current download details.</div>}
      {activeArtifactLabels.length > 0 && (
        <div className="row-extra note">
          Downloading: {activeArtifactLabels.map((label) => (
            <span key={label} className="artifact" title={`Active artifact ${label}`}>{label}</span>
          ))}
        </div>
      )}
      {downloadStatus?.waitingForVolume && (
        <div className="row-extra note" role="status">Waiting for its drive: {downloadStatus.waitingForVolume}</div>
      )}
      {retryHint && <div className="row-extra warn" role="status">{retryHint}</div>}
      {modelError && (
        <div role="alert" className="row-extra error">
          {modelError}
          {/\b401\b/.test(modelError) && onHfAuthClick && (
            <button type="button" className="btn quiet" onClick={onHfAuthClick}>
              <KeyRound className="i xs" aria-hidden="true" />
              Sign in to Hugging Face
            </button>
          )}
        </div>
      )}
    </li>
  );
}
