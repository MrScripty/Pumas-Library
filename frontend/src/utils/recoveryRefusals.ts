import type { CatalogRecoveryUnavailable } from '@pumas/desktop-contract';
import type { ModelCategory } from '../types/apps';

/**
 * A resume the backend refused with a reason it can find only when resuming
 * (for example, files its source no longer publishes). The catalog cannot see
 * that, so it keeps issuing the same ticket; the refusal stands for exactly
 * that ticket.
 */
export interface RecoveryRefusal {
  recoveryToken: string;
  unavailable: CatalogRecoveryUnavailable;
}

/**
 * Show each refused ticket's backend reason and actions in place of the
 * ticket. A row whose ticket has changed since the refusal is shown as the
 * catalog reports it.
 */
export function applyRecoveryRefusals(
  groups: ModelCategory[],
  refusals: Readonly<Record<string, RecoveryRefusal>>
): ModelCategory[] {
  if (Object.keys(refusals).length === 0) return groups;
  return groups.map((group) => ({
    ...group,
    models: group.models.map((model) => {
      const refusal = refusals[model.id];
      if (!refusal || model.recovery?.recoveryToken !== refusal.recoveryToken) return model;
      return { ...model, recovery: undefined, recoveryUnavailable: refusal.unavailable };
    }),
  }));
}
