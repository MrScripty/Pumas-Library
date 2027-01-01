import { Square, TriangleAlert } from 'lucide-react';
import type { FailedUnload, ServedModelStatus, UnloadInProgress } from '../../types/api-serving';
import type { RuntimeProfileConfig } from '../../types/api-runtime-profiles';
import type { ServingControlObservation } from '../../hooks/useServingStatus';
import { useModelServingActions } from '../model-serve/useModelServingActions';
import { Tooltip } from '../ui';
import { ForceStop, UnloadProgress } from './ForceStop';

interface StopServedButtonProps {
  modelName: string;
  served: ServedModelStatus;
  /** The model is being unloaded, by whomever. */
  unload?: UnloadInProgress | undefined;
  /** The last unload, when the model stayed. */
  failed?: FailedUnload | undefined;
  nameOf?: (modelId: string) => string;
  profiles: readonly RuntimeProfileConfig[];
  servedModels: ServedModelStatus[];
  observation: ServingControlObservation;
  /** Called after the request settles; the serving feed shows the outcome. */
  onSettled: () => void;
}

const sameName = (modelId: string) => modelId;

/**
 * Stops one loaded model from its library row through the same serving
 * action hook the run panel uses, so pending and uncertain stops keep their
 * accepted semantics.
 */
export function StopServedButton({ modelName, served, unload, failed, nameOf = sameName, profiles, servedModels, observation, onSettled }: StopServedButtonProps) {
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
    failed?.reason ??
    actions.stopFailure ??
    (actions.actionPhase === 'uncertain' ? (actions.message ?? 'The engine did not confirm the stop.') : null);
  const alsoStops = failed?.force_also_stops ?? [];

  // The button stays mounted meanwhile, so it can tell how the unload ended.
  if (unload) return <UnloadProgress unload={unload} modelName={modelName} nameOf={nameOf} />;
  if (served.load_state !== 'loaded') return <span />;
  return (
    <>
      {alsoStops.length > 0 && (
        <ForceStop
          modelId={served.model_id}
          profileId={served.profile_id}
          modelName={modelName}
          alsoStops={alsoStops.map(nameOf)}
          slim
        />
      )}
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
