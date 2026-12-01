import type { RouterProfileSyncStatus, ServedModelStatus } from '../types/api-serving';
import type { ServingControlObservation } from '../hooks/useServingStatus';

export interface ModelServingState {
  loadedById: Map<string, ServedModelStatus>;
  loadingIds: Set<string>;
  unavailableIds: Set<string>;
}

/** Which models are loaded, loading, or of unknown state, from the serving feed. */
export function projectServingState(
  servedModels: readonly ServedModelStatus[],
  routerProfiles: readonly RouterProfileSyncStatus[],
  observation: ServingControlObservation
): ModelServingState {
  const loadedById = new Map<string, ServedModelStatus>();
  const loadingIds = new Set<string>();
  const unavailableIds = new Set<string>();
  const unavailableProfiles = new Set(
    routerProfiles
      .filter((profile) => profile.observation_state !== 'current')
      .map((profile) => profile.profile_id)
  );
  for (const status of servedModels) {
    if (observation.kind === 'unavailable' || unavailableProfiles.has(status.profile_id)) {
      unavailableIds.add(status.model_id);
      continue;
    }
    if (status.load_state === 'loaded' && !loadedById.has(status.model_id)) {
      loadedById.set(status.model_id, status);
    }
    if (status.load_state === 'requested' || status.load_state === 'loading') {
      loadingIds.add(status.model_id);
    }
  }
  return { loadedById, loadingIds, unavailableIds };
}
