/**
 * Where new downloads go: the main volume, or a library volume, where the
 * files are written straight away (ADR 0019 §10). Shown only when there is a
 * choice. The backend checks the choice again and says why when it refuses.
 */
import { useId } from 'react';
import { PRIMARY_VOLUME_ID, offlineState, useLibraryVolumes, type LibraryVolume } from '../hooks/useLibraryVolumes';
import { formatGb } from './calm/format';

/** Why nothing can be downloaded to a volume now. */
function cannotTake(volume: LibraryVolume): string | null {
  if (volume.state === 'offline') return offlineState(volume.offline_category);
  return volume.changes_refused ? "can't be changed now" : null;
}

function optionText(volume: LibraryVolume): string {
  const refused = cannotTake(volume);
  if (refused) return `${volume.label} (${refused})`;
  return volume.available_bytes == null ? volume.label : `${volume.label} (${formatGb(volume.available_bytes)} free)`;
}

export function DownloadVolumeSelect({
  volumeId,
  onChange,
}: {
  volumeId: string;
  onChange: (volumeId: string) => void;
}) {
  const selectId = useId();
  const { report } = useLibraryVolumes();
  const volumes = report?.volumes ?? [];
  // A chosen volume that is no longer listed is refused by the backend; the
  // person sees that it is gone, not another choice in its place.
  const isListed = volumes.some((volume) => volume.volume_id === volumeId);
  if (volumes.length < 2 && (volumeId === PRIMARY_VOLUME_ID || !report)) return null;
  return (
    <span className="flex items-center gap-2 text-sm">
      <label htmlFor={selectId}>Download to</label>
      <select
        id={selectId}
        className="max-w-64 rounded border border-[hsl(var(--border-default))] bg-[hsl(var(--surface-control))] px-2 py-1 text-[hsl(var(--text-primary))]"
        value={volumeId}
        onChange={(event) => onChange(event.target.value)}
      >
        {!isListed && <option value={volumeId}>A volume that was removed</option>}
        {volumes.map((volume) => (
          <option
            key={volume.volume_id}
            value={volume.volume_id}
            disabled={volume.volume_id !== volumeId && cannotTake(volume) !== null}
          >
            {optionText(volume)}
          </option>
        ))}
      </select>
    </span>
  );
}
