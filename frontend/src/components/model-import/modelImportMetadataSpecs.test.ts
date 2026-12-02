import { describe, expect, it } from 'vitest';
import type { ModelImportPlan } from '../../types/api';
import { buildImportBatchSpecs, isSourceImport } from './modelImportWorkflowHelpers';
import type { ImportEntryStatus } from './modelImportWorkflowTypes';

describe('modelImportMetadataSpecs', () => {
  it('builds import batch specs from reviewed entries', () => {
    const specs = buildImportBatchSpecs([
      {
        path: '/imports/flux',
        originPath: '/imports/flux',
        filename: 'flux',
        kind: 'external_diffusers_bundle',
        status: 'pending',
        securityAcknowledged: true,
        suggestedFamily: 'imported',
        suggestedOfficialName: 'FLUX.1 dev',
        modelType: 'llm',
        hfMetadata: {
          repo_id: 'black-forest-labs/FLUX.1-dev',
          official_name: 'FLUX.1-dev',
          family: 'flux',
          model_type: 'ignored',
          subtype: 'dev',
          tags: ['text-to-image'],
        },
      },
      {
        path: '/imports/model.gguf',
        originPath: '/imports/model.gguf',
        filename: 'model.gguf',
        kind: 'single_file',
        status: 'pending',
        securityAcknowledged: true,
        suggestedFamily: 'imported',
        suggestedOfficialName: 'Qwen3 8B',
        modelType: 'llm',
        hfMetadata: {
          repo_id: 'Qwen/Qwen3-8B-GGUF',
          official_name: 'Qwen3-8B-GGUF',
          family: 'qwen',
          model_type: 'vlm',
          tags: ['multimodal'],
        },
      },
      {
        path: '/imports/manual.gguf',
        originPath: '/imports/manual.gguf',
        filename: 'manual.gguf',
        kind: 'single_file',
        status: 'pending',
        securityAcknowledged: false,
        suggestedFamily: 'manual-family',
        suggestedOfficialName: 'Manual Name',
        modelType: 'embedding',
      },
    ]);

    expect(specs).toEqual([
      {
        path: '/imports/flux',
        family: 'black-forest-labs',
        official_name: 'FLUX.1-dev',
        repo_id: 'black-forest-labs/FLUX.1-dev',
        model_type: 'diffusion',
        subtype: 'dev',
        tags: ['text-to-image'],
        security_acknowledged: true,
      },
      {
        path: '/imports/model.gguf',
        family: 'qwen',
        official_name: 'Qwen3-8B-GGUF',
        repo_id: 'Qwen/Qwen3-8B-GGUF',
        model_type: 'vlm',
        tags: ['multimodal'],
        security_acknowledged: true,
      },
      {
        path: '/imports/manual.gguf',
        family: 'manual-family',
        official_name: 'Manual Name',
        model_type: 'embedding',
        security_acknowledged: false,
      },
    ]);
  });

  it('never forwards a match that requires confirmation', () => {
    const [spec] = buildImportBatchSpecs([
      {
        path: '/imports/reranker.gguf',
        originPath: '/imports/reranker.gguf',
        filename: 'reranker.gguf',
        kind: 'single_file',
        status: 'pending',
        suggestedFamily: 'qwen3',
        suggestedOfficialName: 'qwen3 reranker',
        modelType: 'reranker',
        hfMetadata: {
          repo_id: 'arthurcollet/Qwen3-Reranker-0.6B-mlx-6bit',
          official_name: 'Qwen3-Reranker-0.6B-mlx-6bit',
          family: 'mlx',
          match_method: 'filename_fuzzy',
          match_confidence: 0.5,
          requires_confirmation: true,
        },
      },
    ]);
    expect(spec?.repo_id).toBeUndefined();
    expect(spec?.family).toBe('qwen3');
    expect(spec?.official_name).toBe('qwen3 reranker');
  });

  it('ingests a confirmed source as a download only with consent for missing files', () => {
    const plan: ModelImportPlan = {
      path: '/imports/model.gguf',
      identification: {
        status: 'confirmed',
        source: null,
        candidates: [],
        local_files: [],
        embedded_metadata: {},
        reasons: [],
      },
      package: {
        repo_id: 'Qwen/Qwen3-8B-GGUF',
        revision: '0123456789abcdef0123456789abcdef01234567',
        requested_files: ['qwen3-8b-q4_k_m.gguf'],
        model_id: 'llm/qwen3/qwen3-8b-gguf',
        selected_artifact_id: 'qwen3-8b-gguf',
        model_type: 'llm',
        destination: '/library/llm/qwen3/qwen3-8b-gguf',
        files: [],
        missing_files: ['README.md'],
      },
      ingest: 'download',
      requires_fetch_consent: true,
      reasons: [],
    };
    const entry: ImportEntryStatus = {
      path: '/imports/model.gguf',
      originPath: '/imports/model.gguf',
      filename: 'model.gguf',
      kind: 'single_file',
      status: 'pending',
      suggestedFamily: 'qwen',
      suggestedOfficialName: 'Qwen3 8B',
      importPlan: plan,
    };
    expect(isSourceImport(entry, false)).toBe(false);
    expect(isSourceImport(entry, true)).toBe(true);
    expect(isSourceImport({ ...entry, importPlan: { ...plan, requires_fetch_consent: false } }, false))
      .toBe(true);
    expect(isSourceImport({ ...entry, importPlan: { ...plan, ingest: 'copy' } }, true)).toBe(false);
  });
});
