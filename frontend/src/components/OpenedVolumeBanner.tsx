/**
 * Says that one library volume is open in place of the person's own library
 * (ADR 0019), with the way back, or why a volume could not be opened so.
 */
import { useState } from 'react';
import { HardDrive } from 'lucide-react';
import { restartWithVolume, useOpenedVolume } from '../hooks/useLauncherRootRecovery';

export function OpenedVolumeBanner() {
  const { folder, refused } = useOpenedVolume();
  const [failure, setFailure] = useState<string | null>(null);
  const [restarting, setRestarting] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  if (folder === null && (refused === null || dismissed)) return null;

  const openOwn = async () => {
    if (restarting) return;
    setRestarting(true);
    const problem = await restartWithVolume(null);
    setFailure(problem);
    if (problem) setRestarting(false);
  };

  return (
    <div className="relative z-10 flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-[hsl(var(--border-default))] bg-[hsl(var(--surface-control))] px-4 py-2 text-xs text-[hsl(var(--text-primary))]">
      <HardDrive className="i sm" aria-hidden="true" />
      {folder !== null ? (
        <>
          <p className="min-w-0 flex-1 basis-60">
            Only the drive in <span className="break-all font-medium">{folder}</span> is open. What you change on it
            shows in its own library when it is connected there.
          </p>
          <button type="button" className="btn" aria-disabled={restarting} onClick={() => void openOwn()}>
            {restarting ? 'Restarting…' : 'Open my library'}
          </button>
        </>
      ) : (
        <>
          <p role="status" className="min-w-0 flex-1 basis-60">
            The drive was not opened by itself, so this is your own library. {refused}
          </p>
          <button type="button" className="btn quiet" onClick={() => setDismissed(true)}>
            Dismiss
          </button>
        </>
      )}
      {failure && (
        <p role="alert" className="text-[hsl(var(--accent-error))]">
          {failure}
        </p>
      )}
    </div>
  );
}
