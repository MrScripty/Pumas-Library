import type { ModelInfo } from '../../../types/apps';
import type { ModelSelector } from '../../../types/api-access';
import { codeWords } from '../../../utils/codeWords';

/** Words for the backend's access facts. Pure presentation. */

/** What a grant covers. A model that is not in the library shows by its id. */
export function selectorText(selector: ModelSelector, models: ReadonlyMap<string, ModelInfo>): string {
  switch (selector.kind) {
    case 'model':
      return models.get(selector.model)?.name ?? selector.model;
    case 'provider':
      return `Every ${selector.provider} model`;
    case 'all_local':
      return 'All local models';
    case 'all_remote':
      return 'All remote models';
  }
}

/** The operations of a grant; `null` is everything the models do, and an empty list nothing. */
export function operationsText(operations: readonly string[] | null | undefined): string | null {
  if (!operations) return null;
  return operations.length > 0 ? operations.map(codeWords).join(', ') : 'No uses';
}

export function formatDay(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : date.toLocaleDateString(undefined, { dateStyle: 'medium' });
}
