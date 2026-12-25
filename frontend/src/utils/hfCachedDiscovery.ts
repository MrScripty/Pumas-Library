import { APIError } from '../errors';
import type {
  CachedDiscoverySeenWith,
  CachedDiscoverySource,
  CachedDiscoveryVisibility,
  RemoteModelInfo,
  RemoteSearchSource,
} from '../types/apps';

const SOURCES: readonly CachedDiscoverySource[] = ['anonymous-hf-detail-cache', 'authenticated-hf-detail-cache', 'hf-search-cache', 'hf-file-tree-cache'];
const VISIBILITIES: readonly CachedDiscoveryVisibility[] = ['public-ungated', 'gated', 'private', 'unknown'];
const SEEN_WITH: readonly CachedDiscoverySeenWith[] = ['anonymous', 'token'];

export function effectiveSearchSource(query: string, source: RemoteSearchSource): RemoteSearchSource {
  return source === 'cached' || query.trim().startsWith('cache:') ? 'cached' : 'huggingface';
}

export function presentSearchResults(models: RemoteModelInfo[], source: RemoteSearchSource): RemoteModelInfo[] {
  return models.map((model) => {
    // Public cardData and any preexisting consumer annotation cannot choose the
    // display source for an ordinary search response.
    if (source !== 'cached') {
      const ordinary = { ...model };
      delete ordinary.cachedDiscovery;
      return ordinary;
    }
    const value = model.modelCard?.['pumas_discovery'];
    if (!value || typeof value !== 'object' || Array.isArray(value)) {
      throw new APIError('Cached search returned incomplete provenance.', 'search_hf_models');
    }
    const record = value as Record<string, unknown>;
    const validDate = (value: unknown): value is string => typeof value === 'string' && Number.isFinite(Date.parse(value));
    const recordSource = record['source'];
    const visibility = record['visibility_observed'];
    const seenWith = record['seen_with'];
    // A detail record's source names how it was seen; only a search row
    // written before tags existed has none (null).
    const seenWithMatchesSource = recordSource === 'anonymous-hf-detail-cache' ? seenWith === 'anonymous'
      : recordSource === 'authenticated-hf-detail-cache' ? seenWith === 'token'
        : seenWith === null || SEEN_WITH.includes(seenWith as CachedDiscoverySeenWith);
    if (!SOURCES.includes(recordSource as CachedDiscoverySource) || record['discovery_only'] !== true
        || !VISIBILITIES.includes(visibility as CachedDiscoveryVisibility)
        || !seenWithMatchesSource
        || typeof record['source_url'] !== 'string' || record['source_url'].length > 2048
        || !validDate(record['observed_at'])
        || !['fresh', 'stale'].includes(record['freshness'] as string)
        || (record['fresh_until'] !== null && !validDate(record['fresh_until']))
        || (record['revision_observed'] !== null && (typeof record['revision_observed'] !== 'string'
          || !/^(?:[a-fA-F0-9]{40}|[a-fA-F0-9]{64})$/.test(record['revision_observed'])))) {
      throw new APIError('Cached search returned incomplete provenance.', 'search_hf_models');
    }
    let url: URL;
    try { url = new URL(record['source_url']); } catch { throw new APIError('Cached search returned an invalid source.', 'search_hf_models'); }
    if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password || url.search || url.hash
        || !url.pathname.endsWith(`/models/${model.repoId}`)) {
      throw new APIError('Cached search returned an invalid source.', 'search_hf_models');
    }
    return { ...model, compatibleEngines: [], downloadOptions: [], cachedDiscovery: {
      source: recordSource as CachedDiscoverySource,
      seenWith: seenWith as CachedDiscoverySeenWith | null,
      visibilityObserved: visibility as CachedDiscoveryVisibility,
      sourceUrl: record['source_url'],
      observedAt: record['observed_at'],
      freshness: record['freshness'] as 'fresh' | 'stale',
      freshUntil: record['fresh_until'],
      revisionObserved: record['revision_observed'],
    } };
  });
}
