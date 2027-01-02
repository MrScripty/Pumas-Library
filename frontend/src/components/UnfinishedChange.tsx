/**
 * A model that Pumas neither moves nor deletes, because an earlier change of it
 * did not finish. The backend looks at both places of that change on request,
 * says what it found, and releases the model when it is whole.
 */
import { useState } from 'react';
import { modelsAPI } from '../api/models';
import { refreshAfterAction, useLibraryVolumes, type LibraryVolumesReport } from '../hooks/useLibraryVolumes';

interface UnfinishedChangeProps {
  modelId: string;
  modelName: string;
  report: LibraryVolumesReport | null;
  /** Left out where the reason is shown already. */
  showReason?: boolean;
}

/** For a model that could not be deleted. The reason is shown there already. */
export function UnfinishedChangeAfterDeletion(props: Pick<UnfinishedChangeProps, 'modelId' | 'modelName'>) {
  // Read again: the last report can be older than the refusal.
  const { report } = useLibraryVolumes();
  return <UnfinishedChange {...props} report={report} showReason={false} />;
}

export function UnfinishedChange({ modelId, modelName, report, showReason = true }: UnfinishedChangeProps) {
  const [checking, setChecking] = useState(false);
  const [found, setFound] = useState<string | null>(null);

  const change = report?.unfinished_changes?.find((it) => it.model_id === modelId);
  if (!change && !found) return null;

  const check = async () => {
    if (checking) return;
    setChecking(true);
    setFound(null);
    try {
      const { result } = await modelsAPI.checkUnfinishedChange(modelId);
      setFound(
        result.outcome === 'kept'
          ? `Nothing was changed. ${result.reason}.`
          : result.outcome === 'released'
            ? `${result.found}. ${modelName} can be moved and deleted again.`
            : `${modelName} can be moved and deleted again.`
      );
    } catch (cause) {
      const why = cause instanceof Error && cause.message ? cause.message : 'no reason was given';
      setFound(`It could not be checked: ${why}`);
    } finally {
      await refreshAfterAction();
      setChecking(false);
    }
  };

  return (
    <div className="flex flex-col items-start gap-1 text-xs" role="group" aria-label={`Unfinished change of ${modelName}`}>
      {change && showReason && (
        <p className="text-[hsl(var(--accent-warning))]">{change.reason}.</p>
      )}
      {change && (
        // `aria-disabled` and not `disabled`, which would drop keyboard focus.
        <button
          type="button"
          className={`btn${checking ? ' opacity-50' : ''}`}
          aria-disabled={checking}
          onClick={() => void check()}
        >
          {checking ? 'Checking…' : 'Check and release'}
        </button>
      )}
      <p role="status" className="text-[hsl(var(--text-secondary))]">
        {found}
      </p>
    </div>
  );
}
