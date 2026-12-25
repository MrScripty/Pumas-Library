import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  RemoteCatalogView,
  RemoteProviderOutcome,
  RemoteProviderView,
  SetRemoteProviderParams,
} from '@pumas/desktop-contract';
import { getElectronAPI } from '../api/adapter';
import { getLogger } from '../utils/logger';

const logger = getLogger('useRemoteProviders');

const NO_BACKEND = 'Cloud models need the desktop app’s backend.';

/** The owner's change to one provider, without its id. */
export type ProviderChange = Omit<SetRemoteProviderParams, 'provider_id'>;

export interface RemoteProvidersState {
  /** `null` until the first answer. */
  providers: readonly RemoteProviderView[] | null;
  loadError: string | null;
  /** Providers with a change under way. A refresh blocks none. */
  busy: ReadonlySet<string>;
  /** Providers with a refresh asked for here and not answered yet. */
  refreshing: ReadonlySet<string>;
  /** Both resolve to the backend's reason for refusing, or `null`. */
  change: (providerId: string, change: ProviderChange) => Promise<string | null>;
  refresh: (providerId: string) => Promise<string | null>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

type SetIds = (update: (current: ReadonlySet<string>) => ReadonlySet<string>) => void;

/** Holds `id` in a set while `work` runs. */
async function held<T>(setIds: SetIds, id: string, work: () => Promise<T>): Promise<T> {
  setIds((current) => new Set(current).add(id));
  try {
    return await work();
  } finally {
    setIds((current) => new Set([...current].filter((other) => other !== id)));
  }
}

/**
 * The cloud providers (ADR 0018), kept live from
 * `/events/remote-provider-updates`, whose every event holds all of them. This
 * hook holds backend answers only; it decides nothing.
 */
export function useRemoteProviders(): RemoteProvidersState {
  const [providers, setProviders] = useState<readonly RemoteProviderView[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
  const [refreshing, setRefreshing] = useState<ReadonlySet<string>>(new Set());
  const mounted = useRef(true);
  // Counts streamed updates, so an older snapshot never replaces a newer one.
  const streamed = useRef(0);

  const load = useCallback(async () => {
    const api = getElectronAPI();
    if (!api?.get_remote_providers) {
      setLoadError(NO_BACKEND);
      setProviders([]);
      return;
    }
    const before = streamed.current;
    try {
      const outcome = await api.get_remote_providers();
      if (!mounted.current) return;
      if (streamed.current === before) setProviders(outcome.providers);
      setLoadError(null);
    } catch (error) {
      if (!mounted.current) return;
      logger.warn('get_remote_providers failed', { error });
      setLoadError(message(error, 'Cloud providers could not be loaded.'));
      setProviders((current) => current ?? []);
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    void load();
    const unsubscribe = getElectronAPI()?.onRemoteProviderUpdate(
      (outcome) => {
        streamed.current += 1;
        setProviders(outcome.providers);
        setLoadError(null);
      },
      (reason) => {
        logger.warn('Cloud provider update not delivered; reloading', { reason });
        void load();
      },
    );
    return () => {
      mounted.current = false;
      unsubscribe?.();
    };
  }, [load]);

  const run = useCallback(async (
    command: (api: NonNullable<ReturnType<typeof getElectronAPI>>) => Promise<RemoteProviderOutcome>,
  ): Promise<string | null> => {
    const api = getElectronAPI();
    if (!api) return NO_BACKEND;
    try {
      const before = streamed.current;
      const outcome = await command(api);
      const { provider } = outcome;
      if (mounted.current && provider && streamed.current === before) {
        // Newer than a snapshot that was asked for before this answer.
        streamed.current += 1;
        setProviders((current) => current?.map((known) => (known.id === provider.id ? provider : known)) ?? current);
      }
      return outcome.success ? null : outcome.reason ?? 'The backend refused without giving a reason.';
    } catch (error) {
      return message(error, 'The request did not reach the backend.');
    }
  }, []);

  const change = useCallback(
    (providerId: string, wanted: ProviderChange) => held(setBusy, providerId, () => (
      run((api) => api.set_remote_provider({ provider_id: providerId, ...wanted }))
    )),
    [run],
  );
  const refresh = useCallback(
    (providerId: string) => held(setRefreshing, providerId, () => (
      run((api) => api.refresh_remote_catalog(providerId))
    )),
    [run],
  );

  return { providers, loadError, busy, refreshing, change, refresh };
}

export interface RemoteCatalogState {
  /** `null` until the first answer. */
  catalog: RemoteCatalogView | null;
  error: string | null;
  reload: () => void;
}

/**
 * One enabled provider's catalog. It is read again when `version` changes: the
 * caller passes what the backend said about the last read.
 */
export function useRemoteCatalog(providerId: string, version: string): RemoteCatalogState {
  const [catalog, setCatalog] = useState<RemoteCatalogView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reloads, setReloads] = useState(0);

  useEffect(() => {
    let current = true;
    const api = getElectronAPI();
    if (!api) {
      setError(NO_BACKEND);
      return undefined;
    }
    api.get_remote_catalog(providerId).then(
      (outcome) => {
        if (!current) return;
        if (outcome.success && outcome.catalog) {
          setCatalog(outcome.catalog);
          setError(null);
        } else {
          setError(outcome.reason ?? 'The backend refused without giving a reason.');
        }
      },
      (failure: unknown) => {
        if (current) setError(message(failure, 'The models could not be loaded.'));
      },
    );
    return () => {
      current = false;
    };
  }, [providerId, version, reloads]);

  const reload = useCallback(() => setReloads((count) => count + 1), []);
  return { catalog, error, reload };
}
