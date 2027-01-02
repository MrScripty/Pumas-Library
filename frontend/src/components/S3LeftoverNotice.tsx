import { useEffect } from 'react';
import { importAPI } from '../api/import';
import { formatBytes } from '../utils/formatters';
import { leftoverBytes, useS3Leftovers } from '../hooks/useS3Leftovers';

/** How often the notice asks whether an import that runs unwatched has ended. */
const IMPORT_POLL_MS = 5000;

interface S3LeftoverNoticeProps {
  /** The list is read again when this changes. */
  refreshKey: string;
  onReview: () => void;
}

/** Says in the library that unfinished S3 imports still take up space. */
export function S3LeftoverNotice({ refreshKey, onReview }: S3LeftoverNoticeProps) {
  const { leftovers, reload } = useS3Leftovers(refreshKey);
  // An import goes on when its dialog is closed. What it leaves behind shows
  // here as soon as it has ended.
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let active = true;
    let seenRunning = false;
    const poll = async () => {
      let running: boolean;
      try {
        running = (await importAPI.getS3ModelImport()).status === 'running';
      } catch {
        // One missed answer does not end the wait for an import that runs.
        // Otherwise there is no backend or no S3 support: nothing to wait for.
        running = seenRunning;
      }
      if (!active) return;
      if (running) {
        seenRunning = true;
        timer = setTimeout(() => { void poll(); }, IMPORT_POLL_MS);
      } else if (seenRunning) {
        void reload();
      }
    };
    void poll();
    return () => { active = false; clearTimeout(timer); };
  }, [refreshKey, reload]);
  const bytes = leftoverBytes(leftovers);
  if (bytes === 0) return null;
  return (
    <div className="message warn">
      <span role="status">
        {leftovers.length === 1 ? 'An unfinished S3 import' : 'Unfinished S3 imports'} left {formatBytes(bytes)} on this
        computer.
      </span>
      <span className="msg-actions">
        <button type="button" className="btn quiet" onClick={onReview}>
          Review files
        </button>
      </span>
    </div>
  );
}
