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
  /** The backend's reason for the last refused change, per provider. */
  refusals: ReadonlyMap<string, string>;
  busy: ReadonlySet<string>;
  /** Resolves to whether the backend applied the change. */
  change: (providerId: string, change: ProviderChange) => Promise<boolean>;
  refresh: (providerId: string) => Promise<boolean>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * The cloud providers (ADR 0018), kept live from
 * `/events/remote-provider-updates`, whose every event holds all of them. This
 * hook holds backend answers only; it decides nothing.
 */
export function useRemoteProviders(): RemoteProvidersState {
  const [providers, setProviders] = useState<readonly RemoteProviderView[] | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refusals, setRefusals] = useState<ReadonlyMap<string, string>>(new Map());
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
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
    providerId: string,
    command: (api: NonNullable<ReturnType<typeof getElectronAPI>>) => Promise<RemoteProviderOutcome>,
  ) => {
    const api = getElectronAPI();
    let refusal: string | null = api ? null : NO_BACKEND;
    if (api) {
      setBusy((current) => new Set(current).add(providerId));
      try {
        const before = streamed.current;
        const outcome = await command(api);
        const { provider } = outcome;
        if (mounted.current && provider && streamed.current === before) {
          setProviders((current) => current?.map((known) => (known.id === provider.id ? provider : known)) ?? current);
        }
        if (!outcome.success) refusal = outcome.reason ?? 'The backend refused without giving a reason.';
      } catch (error) {
        refusal = message(error, 'The request did not reach the backend.');
      }
    }
    if (mounted.current) {
      setBusy((current) => {
        const next = new Set(current);
        next.delete(providerId);
        return next;
      });
      setRefusals((current) => {
        const next = new Map(current);
        if (refusal) next.set(providerId, refusal);
        else next.delete(providerId);
        return next;
      });
    }
    return refusal === null;
  }, []);

  const change = useCallback(
    (providerId: string, wanted: ProviderChange) =>
      run(providerId, (api) => api.set_remote_provider({ provider_id: providerId, ...wanted })),
    [run],
  );
  const refresh = useCallback(
    (providerId: string) => run(providerId, (api) => api.refresh_remote_catalog(providerId)),
    [run],
  );

  return { providers, loadError, refusals, busy, change, refresh };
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
