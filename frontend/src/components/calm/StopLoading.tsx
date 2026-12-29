import { useEffect, useState } from 'react';
import { Square } from 'lucide-react';
import { getElectronAPI } from '../../api/adapter';
import type { LoadInProgress } from '../../types/api-serving';
import { RowAct } from './RowAct';
import { durationText } from './usage/usageText';

/**
 * How long a model has been loading, and the way to end it. A load has no time
 * limit while its engine says that it goes on, so only the owner can tell when
 * it takes too long.
 */
export function StopLoading({ load, modelName }: { load: LoadInProgress; modelName: string }) {
  const [now, setNow] = useState(Date.now);
  const [stopping, setStopping] = useState(false);
  const [refusal, setRefusal] = useState<string | null>(null);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, []);
  const stop = async () => {
    setStopping(true);
    setRefusal(null);
    try {
      const answer = await getElectronAPI()?.unserve_model({ model_id: load.model_id, profile_id: load.profile_id });
      if (!answer?.unloaded) setRefusal(answer?.error ?? 'The load was not stopped.');
    } catch (error) {
      setRefusal(error instanceof Error ? error.message : 'The load was not stopped.');
    } finally {
      setStopping(false);
    }
  };
  return (
    <span className="meta">
      {refusal && <span className="warn" role="status">{refusal}</span>}
      <span>{durationText(Math.max(0, (now - Date.parse(load.started_at)) / 1000))}</span>
      {load.can_be_stopped && (
        <RowAct label={`Stop loading ${modelName}`} disabled={stopping} onClick={() => void stop()}>
          <Square className="i sm" aria-hidden="true" />
        </RowAct>
      )}
    </span>
  );
}
