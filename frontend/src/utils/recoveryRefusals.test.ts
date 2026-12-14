import { describe, expect, it } from 'vitest';
import type { ModelCategory } from '../types/apps';
import { applyRecoveryRefusals } from './recoveryRefusals';

const token = `v1:${'a'.repeat(64)}`;
const unavailable = {
  reasonCode: 'files_not_published' as const,
  message: 'The model\'s source no longer publishes the files this download needs. Remove it.',
  actions: ['remove' as const],
};

function groups(recoveryToken: string): ModelCategory[] {
  return [{
    category: 'llm',
    models: [{
      id: 'llm/acme/model', name: 'Model', category: 'llm', provenance: 'catalog',
      isPartialDownload: true,
      recovery: { recoveryToken, repoId: 'acme/model', selectedArtifactFiles: ['weights.gguf'] },
    }],
  }];
}

describe('applyRecoveryRefusals', () => {
  it('shows the refusal in place of the refused ticket', () => {
    const [group] = applyRecoveryRefusals(groups(token), {
      'llm/acme/model': { recoveryToken: token, unavailable },
    });
    expect(group?.models[0]?.recovery).toBeUndefined();
    expect(group?.models[0]?.recoveryUnavailable).toEqual(unavailable);
  });

  it('leaves a row whose ticket changed since the refusal as the catalog reports it', () => {
    const fresh = `v1:${'b'.repeat(64)}`;
    const [group] = applyRecoveryRefusals(groups(fresh), {
      'llm/acme/model': { recoveryToken: token, unavailable },
    });
    expect(group?.models[0]?.recovery?.recoveryToken).toBe(fresh);
    expect(group?.models[0]?.recoveryUnavailable).toBeUndefined();
  });
});
