import { useCallback, useEffect, useRef, useState } from 'react';
import type { S3LeftoversOutcome } from '@pumas/desktop-contract';
import { importAPI } from '../api/import';

export type S3Leftover = Extract<S3LeftoversOutcome, { status: 'listed' }>['leftovers'][number];

export interface S3Leftovers {
  leftovers: readonly S3Leftover[];
  /** Smaller leftovers that the list left out. */
  omitted: number;
  /** Why the list could not be read. */
  error: string | null;
  reload: () => Promise<void>;
}

/**
 * What unfinished S3 imports left on the disk. The backend finds the files,
 * also after a restart; this reads its list again when `refreshKey` changes.
 */
export function useS3Leftovers(refreshKey: unknown): S3Leftovers {
  const [listed, setListed] = useState<Omit<S3Leftovers, 'reload'>>({ leftovers: [], omitted: 0, error: null });
  // Only the newest read counts, and none after unmount.
  const newest = useRef<object | null>(null);
  useEffect(() => () => { newest.current = null; }, []);

  const reload = useCallback(async () => {
    const read = {};
    newest.current = read;
    let next: Omit<S3Leftovers, 'reload'>;
    try {
      const outcome = await importAPI.listS3ImportLeftovers();
      next = {
        leftovers: outcome.status === 'listed' ? outcome.leftovers : [],
        omitted: outcome.status === 'listed' ? outcome.omitted : 0,
        error: outcome.status === 'failed' ? outcome.error.message : null,
      };
    } catch {
      // No backend, or one without this list. The S3 dialog reports that itself.
      next = { leftovers: [], omitted: 0, error: null };
    }
    if (newest.current === read) setListed(next);
  }, []);

  useEffect(() => { void reload(); }, [reload, refreshKey]);
  return { ...listed, reload };
}

/** The bytes of every listed leftover together. */
export function leftoverBytes(leftovers: readonly S3Leftover[]): number {
  return leftovers.reduce((total, leftover) => total + Number(leftover.bytes), 0);
}
