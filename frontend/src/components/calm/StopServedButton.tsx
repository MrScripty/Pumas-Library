import { Square, TriangleAlert } from 'lucide-react';
import type { ServedModelStatus } from '../../types/api-serving';
import type { RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import type { ServingControlObservation } from '../../hooks/useServingStatus';
import { useModelServingActions } from '../model-serve/useModelServingActions';
import { Tooltip } from '../ui';

interface StopServedButtonProps {
  modelName: string;
  served: ServedModelStatus;
  profiles: readonly RuntimeProfileConfig[];
  servedModels: ServedModelStatus[];
  observation: ServingControlObservation;
  /** Called after the request settles; the serving feed shows the outcome. */
  onSettled: () => void;
}

/**
 * Stops one loaded model from its library row through the same serving
 * action hook the run panel uses, so pending and uncertain stops keep their
 * accepted semantics.
 */
export function StopServedButton({ modelName, served, profiles, servedModels, observation, onSettled }: StopServedButtonProps) {
  const profile = profiles.find((candidate) => candidate.profile_id === served.profile_id);
  const actions = useModelServingActions(
    served.model_id,
    {
      profileId: served.profile_id,
      provider: served.provider,
      providerMode: profile?.provider_mode,
      modelAlias: served.model_alias ?? null,
    },
    servedModels,
    observation
  );
  const stopping = actions.actionPhase === 'stopping';
  const label = stopping ? `Stopping ${modelName}` : `Stop ${modelName} and free its memory`;
  const failure =
    actions.serveError?.message ??
    (actions.actionPhase === 'uncertain' ? (actions.message ?? 'The engine did not confirm the stop.') : null);

  return (
    <>
      {failure && (
        <Tooltip content={failure}>
          <span className="warn" role="status">
            <TriangleAlert className="i sm" aria-hidden="true" />
            <span className="sr">Could not stop {modelName}: {failure}</span>
          </span>
        </Tooltip>
      )}
    <Tooltip content={label}>
      <button
        type="button"
        className="act go"
        aria-label={label}
        disabled={stopping}
        onClick={async () => {
          try {
            await actions.unloadModel();
          } finally {
            onSettled();
          }
        }}
      >
        <Square className="i sm" aria-hidden="true" />
      </button>
    </Tooltip>
    </>
  );
}
