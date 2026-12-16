import { describe, expect, it } from 'vitest';
import { getLocalModelRowState } from './LocalModelRowState';
import type { ModelInfo } from '../types/apps';

function createModel(overrides: Partial<ModelInfo> = {}): ModelInfo {
  return {
    id: 'model-1',
    name: 'Test Model',
    category: 'llm',
    ...overrides,
  };
}

describe('getLocalModelRowState', () => {
  it('retains the progress ring for partial downloads that are no longer active', () => {
    const rowState = getLocalModelRowState({
      excludedModels: new Set(),
      expandedRelated: new Set(),
      model: createModel({
        isDownloading: false,
        isPartialDownload: true,
        downloadProgress: 0.42,
      }),
      relatedModelsById: {},
      starredModels: new Set(),
      canPauseDownload: true,
      canRecoverDownload: true,
      canResumeDownload: true,
    });

    expect(rowState.hasRetainedProgressRing).toBe(true);
    expect(rowState.ringDegrees).toBe(151);
  });

  it('does not show a complete ring when indexed partial downloads have no numeric progress', () => {
    const rowState = getLocalModelRowState({
      excludedModels: new Set(),
      expandedRelated: new Set(),
      model: createModel({
        isDownloading: false,
        isPartialDownload: true,
      }),
      relatedModelsById: {},
      starredModels: new Set(),
      canPauseDownload: true,
      canRecoverDownload: true,
      canResumeDownload: true,
    });

    expect(rowState.hasRetainedProgressRing).toBe(true);
    expect(rowState.ringDegrees).toBe(0);
  });

  it.each([
    [{ downloadProgress: 0.42, downloadedBytes: 10 }, { kind: 'percent', percent: 42, belowOne: false }],
    [{ downloadProgress: 0.996 }, { kind: 'percent', percent: 99, belowOne: false }],
    [{ downloadProgress: 0.003 }, { kind: 'percent', percent: 0, belowOne: true }],
    [{ downloadProgress: 0 }, { kind: 'percent', percent: 0, belowOne: false }],
    [{ downloadedBytes: 2048 }, { kind: 'bytes', bytes: 2048 }],
    [{ downloadedBytes: 0 }, { kind: 'bytes', bytes: 0 }],
    [{}, { kind: 'unknown' }],
  ] as const)('projects a partial download\'s reported progress (%o)', (fields, expected) => {
    const rowState = getLocalModelRowState({
      excludedModels: new Set(),
      expandedRelated: new Set(),
      model: createModel({ isPartialDownload: true, ...fields }),
      relatedModelsById: {},
      starredModels: new Set(),
      canPauseDownload: true,
      canRecoverDownload: true,
      canResumeDownload: true,
    });

    expect(rowState.partialProgress).toEqual(expected);
  });

  it('does not infer recovery authority or a reason from a partial model without a current projection', () => {
    const rowState = getLocalModelRowState({
      excludedModels: new Set(),
      expandedRelated: new Set(),
      model: createModel({
        isDownloading: false,
        isPartialDownload: true,
        modelDir: '/models/partial',
      }),
      relatedModelsById: {},
      starredModels: new Set(),
      canPauseDownload: true,
      canRecoverDownload: true,
      canResumeDownload: true,
    });

    expect(rowState.canRecoverPartial).toBe(false);
    expect(rowState.canRemovePartial).toBe(false);
    expect(rowState.recoveryUnavailable).toBe(false);
    expect(rowState.partialError).toBeUndefined();
  });

  it('projects the backend reason and offered actions for a partial it cannot resume', () => {
    const message = 'The model folder is a link or is not where the library expects it.';
    const base = {
      excludedModels: new Set<string>(),
      expandedRelated: new Set<string>(),
      relatedModelsById: {},
      starredModels: new Set<string>(),
      canPauseDownload: true,
      canRecoverDownload: true,
      canResumeDownload: true,
    };
    const model = createModel({
      provenance: 'catalog',
      isDownloading: false,
      isPartialDownload: true,
      recoveryUnavailable: { reasonCode: 'source_not_recorded', message, actions: ['remove'] },
    });

    const rowState = getLocalModelRowState({ ...base, model });
    expect(rowState.canRecoverPartial).toBe(false);
    expect(rowState.recoveryUnavailable).toBe(true);
    expect(rowState.canRemovePartial).toBe(true);
    expect(rowState.partialError).toBe(message);

    // The current backend reason outranks an earlier attempt's error, which
    // nothing would clear once Resume is gone.
    const failed = getLocalModelRowState({
      ...base,
      model,
      downloadErrors: { [model.id]: 'The partial download could not be resumed.' },
    });
    expect(failed.partialError).toBe(message);

    // A row that can still be resumed shows the last attempt's error.
    const retryable = getLocalModelRowState({
      ...base,
      model: {
        ...model,
        recoveryUnavailable: undefined,
        recovery: {
          recoveryToken: `v1:${'a'.repeat(64)}`,
          repoId: 'acme/model',
          selectedArtifactFiles: ['weights.gguf'],
        },
      },
      downloadErrors: { [model.id]: 'Disk full' },
    });
    expect(retryable.canRecoverPartial).toBe(true);
    expect(retryable.partialError).toBe('Disk full');

    // A reason the user can fix offers checking again, not removal, and
    // keeps the remove control on hover only.
    const transient = getLocalModelRowState({
      ...base,
      model: {
        ...model,
        recoveryUnavailable: { reasonCode: 'library_not_confirmed', message, actions: ['retry'] },
      },
    });
    expect(transient.recoveryUnavailable).toBe(true);
    expect(transient.canRemovePartial).toBe(false);
    expect(transient.canRetryRecovery).toBe(true);

    // Cached rows are display-only and carry no current backend reason.
    const cached = getLocalModelRowState({ ...base, model: { ...model, provenance: 'cached' } });
    expect(cached.recoveryUnavailable).toBe(false);
    expect(cached.partialError).toBeUndefined();

    // While a tracked download owns the row, the download controls apply.
    const active = getLocalModelRowState({ ...base, model: { ...model, isDownloading: true } });
    expect(active.recoveryUnavailable).toBe(false);
    expect(active.canRemovePartial).toBe(false);
  });

  it('does not retain the progress ring while a download is active', () => {
    const rowState = getLocalModelRowState({
      excludedModels: new Set(),
      expandedRelated: new Set(),
      model: createModel({
        isDownloading: true,
        isPartialDownload: true,
        downloadProgress: 0.42,
        downloadRepoId: 'org/model',
        downloadStatus: 'downloading',
      }),
      relatedModelsById: {},
      starredModels: new Set(),
      canPauseDownload: true,
      canRecoverDownload: true,
      canResumeDownload: true,
    });

    expect(rowState.isActiveDownload).toBe(true);
    expect(rowState.hasRetainedProgressRing).toBe(false);
  });
});
