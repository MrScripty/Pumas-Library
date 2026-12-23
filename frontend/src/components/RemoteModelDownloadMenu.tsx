import { Loader2 } from 'lucide-react';
import type { RemoteModelInfo } from '../types/apps';
import { formatBytes } from '../utils/formatters';
import { formatDownloadSize } from '../utils/modelFormatters';

type DownloadOption = NonNullable<RemoteModelInfo['downloadOptions']>[number];

/** The backend sizes the card, license, code and metadata that download with an option. */
function companionSizeLabel(bytes: number | null | undefined): string {
  return typeof bytes === 'number' && bytes > 0
    ? ` + ${formatBytes(bytes)} card, license & code`
    : '';
}

/** Marks a choice the backend says the library already holds. */
function heldLabel(option: DownloadOption): string {
  return (option.libraryModelIds?.length ?? 0) > 0 ? ' · in your library' : '';
}

interface RemoteModelDownloadMenuProps {
  downloadOptions: DownloadOption[];
  hasExactDetails: boolean;
  hasFileGroups: boolean;
  isHydratingDetails: boolean;
  hydrationError?: string;
  onLoadDetails?: () => void;
  model: RemoteModelInfo;
  selectedGroups: Set<string>;
  selectedTotalBytes: number;
  onClearSelection: () => void;
  onCloseMenu: () => void;
  onStartDownload: (
    model: RemoteModelInfo,
    quant?: string | null,
    filenames?: string[] | null
  ) => Promise<void>;
  onToggleGroup: (label: string) => void;
  collectSelectedFilenames: () => string[];
}

export function RemoteModelDownloadMenu({
  downloadOptions,
  hasExactDetails,
  hasFileGroups,
  isHydratingDetails,
  hydrationError,
  onLoadDetails,
  model,
  selectedGroups,
  selectedTotalBytes,
  onClearSelection,
  onCloseMenu,
  onStartDownload,
  onToggleGroup,
  collectSelectedFilenames,
}: RemoteModelDownloadMenuProps) {
  return (
    <>
      {isHydratingDetails && !hasExactDetails ? (
        <div className="menu-note" role="status">
          <Loader2 className="i xs spin" aria-hidden="true" />
          Loading exact download details...
        </div>
      ) : hydrationError || (!hasExactDetails && onLoadDetails) ? (
        <div className="menu-note">
          {hydrationError ? <p role="alert">{hydrationError}</p> : <p>Load download details to choose files.</p>}
          {onLoadDetails && <button type="button" onClick={onLoadDetails} className="btn quiet">
            {hydrationError ? 'Retry download details' : 'Load download details'}
          </button>}
        </div>
      ) : downloadOptions.length === 0 ? (
        <p className="menu-note">No downloadable files were found.</p>
      ) : hasFileGroups ? (
        <>
          {downloadOptions.map((option) => {
            const label = option.fileGroup?.label ?? option.quant;
            const shardCount = option.fileGroup?.shardCount ?? 1;
            const checked = selectedGroups.has(label);
            return (
              <label
                key={label}
                className="menu-item check"
              >
                <input
                  type="checkbox"
                  checked={checked}
                  onChange={() => onToggleGroup(label)}
                />
                <span className="t" title={label}>
                  {label}
                  {shardCount > 1 ? ` (${shardCount} shards)` : ''}
                </span>
                <span className="n">
                  {typeof option.sizeBytes === 'number' && option.sizeBytes > 0
                    ? formatDownloadSize(option.sizeBytes)
                    : ''}
                  {companionSizeLabel(option.companionSizeBytes)}
                  {heldLabel(option)}
                </span>
              </label>
            );
          })}
          <div className="menu-foot">
            <button
              type="button"
              disabled={selectedGroups.size === 0}
              onClick={() => {
                onCloseMenu();
                const filenames = collectSelectedFilenames();
                if (filenames.length > 0) {
                  void onStartDownload(model, null, filenames);
                }
                onClearSelection();
              }}
              className="btn primary"
            >
              Download selected
              {selectedTotalBytes > 0 ? ` (${formatDownloadSize(selectedTotalBytes)})` : ''}
            </button>
            <button
              type="button"
              onClick={() => {
                onCloseMenu();
                void onStartDownload(model, null, null);
                onClearSelection();
              }}
              className="menu-item"
            >
              All files
              {model.totalSizeBytes ? ` (${formatDownloadSize(model.totalSizeBytes)})` : ''}
            </button>
          </div>
        </>
      ) : (
        <>
          {downloadOptions.map((option) => (
            <button
              key={option.quant}
              type="button"
              onClick={() => {
                onCloseMenu();
                void onStartDownload(model, option.quant);
              }}
              className="menu-item"
            >
              {option.quant}
              {typeof option.sizeBytes === 'number' && option.sizeBytes > 0
                ? ` (${formatDownloadSize(option.sizeBytes)}${companionSizeLabel(option.companionSizeBytes)})`
                : ' (Unknown)'}
              {heldLabel(option)}
            </button>
          ))}
          <button
            type="button"
            onClick={() => {
              onCloseMenu();
              void onStartDownload(model, null);
            }}
            className="menu-item"
          >
            All files
            {model.totalSizeBytes ? ` (${formatDownloadSize(model.totalSizeBytes)})` : ''}
          </button>
        </>
      )}
    </>
  );
}
