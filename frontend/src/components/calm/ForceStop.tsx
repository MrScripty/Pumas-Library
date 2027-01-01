import { useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../../api/adapter';
import type { UnloadInProgress } from '../../types/api-serving';

interface ForceStopProps {
  modelId: string;
  profileId: string;
  modelName: string;
  /** The other models in the same engine process, by name. They can end too. */
  alsoStops: string[];
  /** In a list row. */
  slim?: boolean;
}

/**
 * Stops a model without waiting for its responses. When other models share its
 * engine, it says so and asks first.
 */
export function ForceStop({ modelId, profileId, modelName, alsoStops, slim = false }: ForceStopProps) {
  const button = `btn${slim ? ' slim' : ''}`;
  const [asking, setAsking] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);
  const keepWaiting = useRef<HTMLButtonElement>(null);
  // The button that had the focus is gone.
  useEffect(() => {
    if (asking) keepWaiting.current?.focus();
  }, [asking]);
  const stop = async () => {
    setAsking(false);
    setStopping(true);
    setRefusal(null);
    try {
      const answer = await getElectronAPI()?.unserve_model({ model_id: modelId, profile_id: profileId, force: true });
      // Why a model stays is in the serving status.
      if (!answer) setRefusal('The model was not stopped.');
    } catch (error) {
      setRefusal(error instanceof Error ? error.message : 'The model was not stopped.');
    } finally {
      setStopping(false);
    }
  };
  if (asking) {
    return (
      <span role="group" aria-label={`Force stop ${modelName}?`} className="unload">
        <span role="status">
          {alsoStops.join(', ')} {alsoStops.length === 1 ? 'runs' : 'run'} in the same engine and can stop too.
        </span>
        <button type="button" className={button} onClick={() => void stop()}>
          Force stop anyway
        </button>
        <button ref={keepWaiting} type="button" className={button} onClick={() => setAsking(false)}>
          Keep waiting
        </button>
      </span>
    );
  }
  return (
    <>
      {refusal && <span className="warn" role="status">{refusal}</span>}
      <button
        type="button"
        className={button}
        aria-label={`Force stop ${modelName}`}
        disabled={stopping}
        onClick={() => (alsoStops.length > 0 ? setAsking(true) : void stop())}
      >
        {stopping ? 'Stopping' : 'Force stop'}
      </button>
    </>
  );
}

/** What an unload does now. */
export function unloadText({ waits_for: waitsFor, forced }: UnloadInProgress): string {
  if (forced) return 'Unloading now';
  if (waitsFor === 0) return 'Unloading';
  return `Unloading, waiting for ${waitsFor} ${waitsFor === 1 ? 'response' : 'responses'}`;
}

/** An unload that goes on, and the way not to wait for it. */
export function UnloadProgress({
  unload,
  modelName,
  nameOf,
}: {
  unload: UnloadInProgress;
  modelName: string;
  nameOf: (modelId: string) => string;
}) {
  return (
    <span className="meta unload">
      <span role="status">{unloadText(unload)}</span>
      {!unload.forced && (
        <ForceStop
          modelId={unload.model_id}
          profileId={unload.profile_id}
          modelName={modelName}
          alsoStops={(unload.also_stops ?? []).map(nameOf)}
          slim
        />
      )}
    </span>
  );
}
