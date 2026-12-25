/**
 * Remote Model Search Hook
 *
 * Searches Hugging Face for models. The backend decides what is asked and what
 * the models it already knows answer: this shows the known ones at once and
 * the search's own answer when it arrives.
 * Extracted from ModelManager.tsx
 */

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { api, isAPIAvailable } from '../api/adapter';
import type { RemoteModelInfo, RemoteSearchSource } from '../types/apps';
import { effectiveSearchSource, presentSearchResults } from '../utils/hfCachedDiscovery';
import { getLogger } from '../utils/logger';
import { APIError } from '../errors';
import { hasExactDownloadDetails } from '../utils/hfDownloadDetails';

const logger = getLogger('useRemoteModelSearch');
const EMPTY_RESULTS: RemoteModelInfo[] = [];

/** The state of a repository a row shows, as far as Hugging Face's results tell. */
function revisionOf(model: RemoteModelInfo): string | null {
  return model.releaseDate ?? null;
}

/** Rows that arrive after a row's download details were loaded keep them, unless the repository changed. */
function keepLoadedDetails(
  models: RemoteModelInfo[], shown: RemoteModelInfo[], loadedRepoIds: Set<string>,
): RemoteModelInfo[] {
  return models.map((model) => {
    const loaded = loadedRepoIds.has(model.repoId) ? shown.find((entry) => entry.repoId === model.repoId) : undefined;
    return loaded?.downloadOptions && revisionOf(loaded) === revisionOf(model)
      ? { ...model, downloadOptions: loaded.downloadOptions, totalSizeBytes: loaded.totalSizeBytes ?? null }
      : model;
  });
}

interface UseRemoteModelSearchOptions {
  enabled: boolean;
  searchQuery: string;
  /** Pause before the offline view searches. Others are paced by the backend. */
  debounceMs?: number;
  source?: RemoteSearchSource;
}

export function useRemoteModelSearch({
  enabled,
  searchQuery,
  debounceMs = 300,
  source = 'huggingface',
}: UseRemoteModelSearchOptions) {
  const [results, setResults] = useState<RemoteModelInfo[]>([]);
  const [resultContext, setResultContext] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Why Hugging Face did not answer, when known models were shown instead.
  const [notice, setNotice] = useState<string | null>(null);
  // This search box, so the backend sends only the last of its searches.
  const [session] = useState(() => `find-models-${Math.random().toString(36).slice(2)}`);
  const [isLoading, setIsLoading] = useState(false);
  const [hydratingRepoIds, setHydratingRepoIds] = useState<Set<string>>(new Set());
  const [hydratedRepoIds, setHydratedRepoIds] = useState<Set<string>>(new Set());
  const [hydrationErrors, setHydrationErrors] = useState<Record<string, string>>({});
  const generationRef = useRef(0);
  const resultsRef = useRef<RemoteModelInfo[]>([]);
  const hydratedRepoIdsRef = useRef<Set<string>>(new Set());
  const hydrationContextRef = useRef<string | null>(null);
  const inFlightHydrationsRef = useRef<Map<string, Promise<void>>>(new Map());
  // An explicit refresh asks the backend to fetch the search again instead
  // of reusing its cached result; cached results never expire by age.
  const [refreshCount, setRefreshCount] = useState(0);
  // The query a refresh was asked for: a query edited meanwhile is an
  // ordinary search, not a refresh.
  const refreshRequestedRef = useRef<string | null>(null);
  // Whether a search may still wait in the backend to be sent.
  const searchPendingRef = useRef(false);
  // The revision of each row of the newest result, also before it is rendered.
  const revisionsRef = useRef<Map<string, string | null>>(new Map());
  // Rows whose loaded details went out of date with a newer result.
  const [outdatedDetails, setOutdatedDetails] = useState<string[]>([]);
  const selectedSource = effectiveSearchSource(searchQuery, source);
  const requestContext = JSON.stringify([enabled, selectedSource, searchQuery.trim()]);
  const visibleResults = resultContext === requestContext ? results : EMPTY_RESULTS;

  // No search follows the pending one: call it off, so that it is not sent.
  const callOffSearch = useCallback(() => {
    if (!searchPendingRef.current) return;
    searchPendingRef.current = false;
    void api.search_hf_models('', null, 1, 0, false, { local: 'only', session }).catch((error: unknown) => {
      logger.warn('A search that is no longer needed may still be sent', { error: error instanceof Error ? error.message : error });
    });
  }, [session]);

  useEffect(() => () => {
    generationRef.current += 1;
    inFlightHydrationsRef.current.clear();
    callOffSearch();
  }, [callOffSearch]);

  useLayoutEffect(() => {
    resultsRef.current = visibleResults;
  }, [visibleResults]);

  useLayoutEffect(() => {
    hydrationContextRef.current = requestContext;
    return () => { hydrationContextRef.current = null; };
  }, [requestContext]);

  // Get unique kinds from results
  const kinds = useMemo(() => {
    const kindSet = new Set<string>();
    visibleResults.forEach((model) => {
      if (model.kind && model.kind !== 'unknown') {
        kindSet.add(model.kind);
      }
    });
    return ['all', ...Array.from(kindSet).sort()];
  }, [visibleResults]);

  useEffect(() => {
    generationRef.current += 1;
    inFlightHydrationsRef.current.clear();
    setHydratingRepoIds(new Set());
    setHydratedRepoIds(new Set());
    hydratedRepoIdsRef.current.clear();
    setHydrationErrors({});
    setResults([]);
    setError(null);
    setNotice(null);
    setIsLoading(false);

    setOutdatedDetails([]);
    revisionsRef.current.clear();

    const trimmedQuery = searchQuery.trim();
    if (!enabled || !trimmedQuery || selectedSource === 'cached') callOffSearch();
    if (!enabled) {
      return;
    }

    if (!trimmedQuery && selectedSource !== 'cached') {
      return;
    }

    let isActive = true;
    const generation = generationRef.current;
    const handle = setTimeout(async () => {
      if (!isAPIAvailable()) {
        if (isActive) {
          setError('Hugging Face search is unavailable.');
          setResults([]);
          setIsLoading(false);
        }
        return;
      }

      setIsLoading(true);
      setError(null);
      const isCurrent = () => isActive && generation === generationRef.current;
      const show = (models: RemoteModelInfo[]) => {
        const presented = presentSearchResults(models, selectedSource);
        const outdated = presented.filter((model) => hydratedRepoIdsRef.current.has(model.repoId)
          && revisionsRef.current.get(model.repoId) !== revisionOf(model))
          .map((model) => model.repoId);
        if (outdated.length > 0) {
          outdated.forEach((repoId) => hydratedRepoIdsRef.current.delete(repoId));
          setHydratedRepoIds(new Set(hydratedRepoIdsRef.current));
          setOutdatedDetails(outdated);
        }
        revisionsRef.current = new Map(presented.map((model) => [model.repoId, revisionOf(model)]));
        setResults((shown) => keepLoadedDetails(presented, shown, hydratedRepoIdsRef.current));
        setResultContext(requestContext);
      };
      try {
        // Discovery may reuse local details, but must not fetch a tree/config
        // for each result. A selected menu requests its details separately.
        let result;
        if (selectedSource === 'cached') {
          const query = trimmedQuery.startsWith('cache:') ? trimmedQuery : `cache:${trimmedQuery}`;
          result = await api.search_hf_models(query, null, 25, 0);
        } else {
          const refresh = refreshRequestedRef.current === trimmedQuery;
          refreshRequestedRef.current = null;
          let answered = false;
          void api.search_hf_models(trimmedQuery, null, 25, 0, false, { local: 'only' }).then((known) => {
            if (isCurrent() && !answered && known.success && known.models.length > 0) show(known.models);
          }).catch((error: unknown) => {
            logger.warn('Known models are unavailable', { error: error instanceof Error ? error.message : error });
          });
          // Superseded while still the current search: calls overtook each
          // other on the way, so ask again.
          do {
            searchPendingRef.current = true;
            result = await api.search_hf_models(trimmedQuery, null, 25, 0, refresh, { local: 'include', session });
          } while (result.superseded && isCurrent());
          if (isCurrent()) searchPendingRef.current = false;
          answered = result.success;
        }
        if (!isCurrent()) {
          return;
        }
        if (result.success) {
          show(result.models);
          setNotice(result.notice?.message ?? null);
        } else {
          // Known models already shown stay, below the reason.
          setError(result.error || 'Search failed.');
        }
      } catch (error) {
        if (!isActive) {
          return;
        }
        if (error instanceof APIError) {
          logger.error('API error searching Hugging Face models', { error: error.message, endpoint: error.endpoint, query: trimmedQuery });
          setError(error.message);
        } else if (error instanceof Error) {
          logger.error('Unexpected error searching Hugging Face models', { error: error.message, query: trimmedQuery });
          setError(error.message);
        } else {
          logger.error('Unknown error searching Hugging Face models', { error, query: trimmedQuery });
          setError('Search failed.');
        }
      } finally {
        if (isActive) {
          setIsLoading(false);
        }
      }
    }, selectedSource === 'cached' ? debounceMs : 0);

    return () => {
      isActive = false;
      clearTimeout(handle);
    };
  }, [enabled, searchQuery, debounceMs, selectedSource, requestContext, refreshCount, session, callOffSearch]);

  // The offline view (including a typed `cache:` query) sends nothing
  // upstream, so it has nothing to refresh.
  const canRefresh = enabled && selectedSource !== 'cached' && searchQuery.trim() !== '';
  const refresh = useCallback(() => {
    if (!canRefresh) return;
    refreshRequestedRef.current = searchQuery.trim();
    setRefreshCount((count) => count + 1);
  }, [canRefresh, searchQuery]);

  // `refresh` asks the backend again for a result whose details are already
  // loaded, so its "already in your library" marks follow a finished download.
  const loadModelDetails = useCallback(async (model: RemoteModelInfo, refresh: boolean): Promise<void> => {
    if (!enabled || selectedSource === 'cached' || hydrationContextRef.current !== requestContext) return;
    const currentModel = resultsRef.current.find(entry => entry.repoId === model.repoId);
    if (!currentModel) return;
    if (!refresh && (hasExactDownloadDetails(currentModel) || hydratedRepoIdsRef.current.has(model.repoId))) {
      return;
    }
    if (!isAPIAvailable()) {
      setHydrationErrors(prev => ({ ...prev, [model.repoId]: 'Hugging Face download details are unavailable.' }));
      return;
    }

    const repoId = model.repoId;
    const existing = inFlightHydrationsRef.current.get(repoId);
    if (existing) {
      // A request already in flight may predate the finished download: ask
      // again once it settles.
      return refresh ? existing.then(() => loadModelDetails(model, true)) : existing;
    }

    const generation = generationRef.current;
    const isCurrent = () => generation === generationRef.current && hydrationContextRef.current === requestContext;
    const revision = revisionsRef.current.get(repoId);
    let outdated = false;
    // Register before invocation: even a synchronous transport throw must
    // settle the registered request, so a later explicit retry remains usable.
    const request = Promise.resolve().then(async () => {
      if (!isCurrent()) return;
      setHydrationErrors(prev => {
        const next = { ...prev };
        delete next[repoId];
        return next;
      });
      setHydratingRepoIds((prev) => {
        const next = new Set(prev);
        next.add(repoId);
        return next;
      });

      try {
        const response = await api.get_hf_download_details(repoId, currentModel.quants);
        if (!response.success) {
          throw new APIError(response.error, 'get_hf_download_details');
        }
        if (!isCurrent()) {
          return;
        }
        const details = response.details;
        if (details.repoId !== repoId) {
          throw new APIError('Download details did not match the requested repository.', 'get_hf_download_details');
        }
        // A newer result arrived meanwhile: these may be the older files.
        const newest = revisionsRef.current.get(repoId);
        if (newest !== undefined && newest !== revision) {
          outdated = true;
          return;
        }
        const downloadOptions = details.downloadOptions.map((option) => ({
          ...option,
          fileGroup: option.fileGroup
            ? { ...option.fileGroup, filenames: [...option.fileGroup.filenames] }
            : option.fileGroup,
        }));
        hydratedRepoIdsRef.current.add(repoId);
        setHydratedRepoIds(new Set(hydratedRepoIdsRef.current));

        setResults((prev) =>
          prev.map((entry) =>
            entry.repoId === repoId
              ? {
                  ...entry,
                  downloadOptions,
                  totalSizeBytes: details.totalSizeBytes,
                }
              : entry
          )
        );
      } catch (hydrateError) {
        const latest = resultsRef.current.find((entry) => entry.repoId === repoId);
        if (!isCurrent() || !latest) {
          return;
        }

        logger.warn('Failed to hydrate Hugging Face download details', {
          repoId,
          error: hydrateError instanceof Error ? hydrateError.message : hydrateError,
        });
        // A failed background refresh keeps the choices the row already has.
        if (refresh && hasExactDownloadDetails(latest)) {
          return;
        }
        setHydrationErrors(prev => ({ ...prev, [repoId]: hydrateError instanceof Error
          ? hydrateError.message : 'Download details are unavailable.' }));
      } finally {
        if (isCurrent()) {
          inFlightHydrationsRef.current.delete(repoId);
          setHydratingRepoIds((prev) => {
            const next = new Set(prev);
            next.delete(repoId);
            return next;
          });
        }
      }
    }).then(() => (outdated ? loadModelDetails(model, true) : undefined));

    inFlightHydrationsRef.current.set(repoId, request);
    return request;
  }, [enabled, selectedSource, requestContext]);

  // Details a person asked for are loaded again when a newer result replaced
  // them, unless that result brought its own.
  useEffect(() => {
    for (const repoId of outdatedDetails) {
      const model = resultsRef.current.find((entry) => entry.repoId === repoId);
      if (model) void loadModelDetails(model, false);
    }
  }, [outdatedDetails, loadModelDetails]);

  const hydrateModelDetails = useCallback(
    (model: RemoteModelInfo): Promise<void> => loadModelDetails(model, false),
    [loadModelDetails],
  );

  /** Reloads the download details of the listed results after their downloads finish. */
  const refreshDownloadDetails = useCallback((repoIds: string[]): void => {
    for (const repoId of repoIds) {
      const model = resultsRef.current.find((entry) => entry.repoId === repoId);
      if (model) void loadModelDetails(model, true);
    }
  }, [loadModelDetails]);

  return {
    results: visibleResults,
    isCachedSearch: selectedSource === 'cached',
    kinds,
    error,
    notice,
    isLoading,
    hydratingRepoIds,
    hydratedRepoIds,
    hydrationErrors,
    hydrateModelDetails,
    refreshDownloadDetails,
    refresh,
    canRefresh,
  };
}
