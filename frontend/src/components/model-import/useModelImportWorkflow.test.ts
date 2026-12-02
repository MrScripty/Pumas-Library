import { act, renderHook } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  DetectShardedSetsResponse,
  EmbeddedMetadataResponse,
  FileTypeValidationResponse,
  HFMetadataLookupResponse,
  ImportBatchResponse,
  ImportPathClassification,
  ModelImportPlan,
  SourceImportRequest,
  StartSourceImportResponse,
} from '../../types/api';

const {
  classifyImportPathsMock,
  detectShardedSetsMock,
  getEmbeddedMetadataMock,
  importBatchMock,
  lookupHFMetadataForBundleDirectoryMock,
  lookupHFMetadataMock,
  planModelImportMock,
  startSourceImportMock,
  validateFileTypeMock,
} = vi.hoisted(() => ({
  planModelImportMock: vi.fn<(_path: string) => Promise<ModelImportPlan | null>>(),
  startSourceImportMock: vi.fn<(_request: SourceImportRequest) => Promise<StartSourceImportResponse>>(),
  classifyImportPathsMock: vi.fn<(_paths: string[]) => Promise<ImportPathClassification[]>>(),
  detectShardedSetsMock: vi.fn<(_paths: string[]) => Promise<DetectShardedSetsResponse>>(),
  getEmbeddedMetadataMock: vi.fn<(_path: string) => Promise<EmbeddedMetadataResponse>>(),
  importBatchMock: vi.fn<(_specs: unknown[]) => Promise<ImportBatchResponse>>(),
  lookupHFMetadataForBundleDirectoryMock: vi.fn<(_path: string) => Promise<HFMetadataLookupResponse>>(),
  lookupHFMetadataMock: vi.fn<(_filename: string, _path?: string | null) => Promise<HFMetadataLookupResponse>>(),
  validateFileTypeMock: vi.fn<(_path: string) => Promise<FileTypeValidationResponse>>(),
}));

vi.mock('../../api/import', () => ({
  importAPI: {
    classifyImportPaths: classifyImportPathsMock,
    detectShardedSets: detectShardedSetsMock,
    getEmbeddedMetadata: getEmbeddedMetadataMock,
    importBatch: importBatchMock,
    lookupHFMetadata: lookupHFMetadataMock,
    lookupHFMetadataForBundleDirectory: lookupHFMetadataForBundleDirectoryMock,
    planModelImport: planModelImportMock,
    startSourceImport: startSourceImportMock,
    validateFileType: validateFileTypeMock,
  },
}));

import { useModelImportWorkflow } from './useModelImportWorkflow';

async function flushEffects(times = 1) {
  for (let index = 0; index < times; index += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

const classifyResults: ImportPathClassification[] = [
  {
    path: '/imports/model-00001-of-00002.gguf',
    kind: 'single_file',
    suggested_family: 'qwen',
    suggested_official_name: 'Qwen 3 8B',
    model_type: 'llm',
    bundle_format: null,
    pipeline_class: null,
    component_manifest: null,
    reasons: [],
    candidates: [],
  },
  {
    path: '/imports/model-00002-of-00002.gguf',
    kind: 'single_file',
    suggested_family: 'qwen',
    suggested_official_name: 'Qwen 3 8B',
    model_type: 'llm',
    bundle_format: null,
    pipeline_class: null,
    component_manifest: null,
    reasons: [],
    candidates: [],
  },
  {
    path: '/imports/container',
    kind: 'multi_model_container',
    suggested_family: null,
    suggested_official_name: null,
    model_type: null,
    bundle_format: null,
    pipeline_class: null,
    component_manifest: null,
    reasons: ['contains multiple models'],
    candidates: [],
  },
  {
    path: '/imports/ambiguous',
    kind: 'ambiguous',
    suggested_family: null,
    suggested_official_name: null,
    model_type: null,
    bundle_format: null,
    pipeline_class: null,
    component_manifest: null,
    reasons: ['conflicting metadata'],
    candidates: [],
  },
];

function getClassifyResult(index: number): ImportPathClassification {
  const classifyResult = classifyResults[index];
  if (classifyResult === undefined) {
    throw new TypeError(`Expected classify result at index ${index}`);
  }

  return classifyResult;
}

describe('useModelImportWorkflow', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('classifies import paths and derives sharded and review state', async () => {
    classifyImportPathsMock.mockResolvedValue(classifyResults);
    detectShardedSetsMock.mockResolvedValue({
      success: true,
      groups: {
        qwen: {
          files: [
            '/imports/model-00001-of-00002.gguf',
            '/imports/model-00002-of-00002.gguf',
          ],
          validation: {
            complete: true,
            missing_shards: [],
            total_expected: 2,
            total_found: 2,
          },
        },
      },
    });
    const onImportComplete = vi.fn();
    const importPaths = classifyResults.map((entry) => entry.path);

    const { result } = renderHook(() => useModelImportWorkflow({
      importPaths,
      onImportComplete,
    }));

    await flushEffects(3);

    expect(result.current.step).toBe('review');
    expect(result.current.entries).toHaveLength(2);
    expect(result.current.reviewFindings).toHaveLength(2);
    expect(result.current.shardedSets).toHaveLength(1);

    expect(result.current.blockedFindings).toEqual([
      expect.objectContaining({ path: '/imports/ambiguous', kind: 'ambiguous' }),
    ]);
    expect(result.current.containerFindings).toEqual([
      expect.objectContaining({ path: '/imports/container', kind: 'multi_model_container' }),
    ]);
    expect(result.current.entries.every((entry) => entry.shardedSetKey === 'qwen')).toBe(true);
    expect(result.current.standaloneEntries).toHaveLength(0);
    expect(detectShardedSetsMock).toHaveBeenCalledWith([
      '/imports/model-00001-of-00002.gguf',
      '/imports/model-00002-of-00002.gguf',
    ]);
    expect(onImportComplete).not.toHaveBeenCalled();
  });

  it('identifies gguf files through the backend and still advances lookup progress', async () => {
    classifyImportPathsMock.mockResolvedValue([getClassifyResult(0)]);
    detectShardedSetsMock.mockResolvedValue({ success: true, groups: {} });
    validateFileTypeMock.mockResolvedValue({
      success: true,
      valid: true,
      detected_type: 'gguf',
    });
    getEmbeddedMetadataMock.mockResolvedValue({
      success: true,
      file_type: 'gguf',
      metadata: {
        'general.repo_url': 'https://huggingface.co/Qwen/Qwen3-8B-GGUF',
      },
    });
    planModelImportMock.mockResolvedValue(null);
    lookupHFMetadataMock.mockResolvedValue({
      success: true,
      found: true,
      metadata: {
        repo_id: 'Qwen/Qwen3-8B-GGUF',
        official_name: 'Qwen3-8B-GGUF',
        family: 'qwen3',
        match_method: 'hash',
        match_confidence: 1.0,
        requires_confirmation: false,
      },
    });
    const onImportComplete = vi.fn();
    const importPaths = ['/imports/model-00001-of-00002.gguf'];

    const { result } = renderHook(() => useModelImportWorkflow({
      importPaths,
      onImportComplete,
    }));

    await flushEffects(3);

    expect(result.current.step).toBe('review');
    expect(result.current.entries).toHaveLength(1);

    await act(async () => {
      result.current.proceedToLookup();
    });

    await flushEffects(4);

    expect(result.current.step).toBe('lookup');
    expect(result.current.lookupProgress).toEqual({ current: 1, total: 1 });
    expect(result.current.entries[0]?.metadataStatus).toBe('found');
    expect(result.current.entries[0]?.hfMetadata?.repo_id).toBe('Qwen/Qwen3-8B-GGUF');
    expect(result.current.verifiedCount).toBe(1);

    expect(planModelImportMock).toHaveBeenCalledTimes(1);
    expect(lookupHFMetadataMock).toHaveBeenCalledTimes(1);
    expect(lookupHFMetadataForBundleDirectoryMock).not.toHaveBeenCalled();
    expect(onImportComplete).not.toHaveBeenCalled();
  });

  it('imports successful batches and reports completion counts', async () => {
    classifyImportPathsMock.mockResolvedValue([getClassifyResult(0)]);
    detectShardedSetsMock.mockResolvedValue({ success: true, groups: {} });
    importBatchMock.mockResolvedValue({
      success: true,
      imported: 1,
      failed: 0,
      results: [
        {
          path: '/imports/model-00001-of-00002.gguf',
          success: true,
          model_id: 'qwen/qwen-3-8b',
          security_tier: 'safe',
        },
      ],
    });
    const onImportComplete = vi.fn();
    const importPaths = ['/imports/model-00001-of-00002.gguf'];

    const { result } = renderHook(() => useModelImportWorkflow({
      importPaths,
      onImportComplete,
    }));

    await flushEffects(3);

    expect(result.current.step).toBe('review');
    expect(result.current.entries).toHaveLength(1);

    await act(async () => {
      await result.current.startImport();
    });

    await flushEffects(2);

    expect(result.current.step).toBe('complete');
    expect(result.current.importedCount).toBe(1);
    expect(result.current.failedCount).toBe(0);
    expect(result.current.entries[0]?.status).toBe('success');

    expect(importBatchMock).toHaveBeenCalledWith([
      expect.objectContaining({
        path: '/imports/model-00001-of-00002.gguf',
        family: 'qwen',
        official_name: 'Qwen 3 8B',
        model_type: 'llm',
      }),
    ]);
    expect(onImportComplete).toHaveBeenCalledTimes(1);
  });

  it('reports a source import as a started download, not a finished import', async () => {
    classifyImportPathsMock.mockResolvedValue([getClassifyResult(0)]);
    detectShardedSetsMock.mockResolvedValue({ success: true, groups: {} });
    validateFileTypeMock.mockResolvedValue({ success: true, valid: true, detected_type: 'gguf' });
    getEmbeddedMetadataMock.mockResolvedValue({ success: true, file_type: 'gguf', metadata: {} });
    lookupHFMetadataMock.mockResolvedValue({ success: true, found: false });
    planModelImportMock.mockResolvedValue({
      path: '/imports/model-00001-of-00002.gguf',
      identification: {
        status: 'confirmed',
        candidates: [],
        local_files: [],
        embedded_metadata: {},
        reasons: [],
      },
      package: {
        repo_id: 'Qwen/Qwen3-8B-GGUF',
        revision: '0123456789abcdef0123456789abcdef01234567',
        requested_files: ['model.gguf'],
        model_id: 'llm/qwen3/qwen3-8b-gguf',
        selected_artifact_id: 'qwen3-8b-gguf',
        model_type: 'llm',
        destination: '/library/llm/qwen3/qwen3-8b-gguf',
        files: [],
        missing_files: [],
      },
      ingest: 'download',
      requires_fetch_consent: false,
      reasons: [],
    });
    startSourceImportMock.mockResolvedValue({
      success: true,
      import: {
        path: '/imports/model-00001-of-00002.gguf',
        download_id: 'download-1',
        model_id: 'llm/qwen3/qwen3-8b-gguf',
        repo_id: 'Qwen/Qwen3-8B-GGUF',
        revision: '0123456789abcdef0123456789abcdef01234567',
        ingested_files: ['model.gguf'],
        fetched_files: [],
      },
    });
    const onImportComplete = vi.fn();
    const importPaths = ['/imports/model-00001-of-00002.gguf'];
    const { result } = renderHook(() => useModelImportWorkflow({ importPaths, onImportComplete }));
    await flushEffects(3);
    await act(async () => {
      result.current.proceedToLookup();
    });
    await flushEffects(4);

    await act(async () => {
      await result.current.startImport();
    });
    await flushEffects(2);

    expect(startSourceImportMock).toHaveBeenCalledWith({
      path: '/imports/model-00001-of-00002.gguf',
      repo_id: 'Qwen/Qwen3-8B-GGUF',
      revision: '0123456789abcdef0123456789abcdef01234567',
      fetch_missing: false,
      paths: [],
    });
    expect(importBatchMock).not.toHaveBeenCalled();
    expect(result.current.importedCount).toBe(0);
    expect(result.current.entries[0]?.sourceDownload).toEqual({
      downloadId: 'download-1',
      repoId: 'Qwen/Qwen3-8B-GGUF',
    });
    expect(onImportComplete).toHaveBeenCalledTimes(1);
  });

  it('plans and imports a shard set once, as one model', async () => {
    const shards = ['/imports/model-00001-of-00002.gguf', '/imports/model-00002-of-00002.gguf'];
    classifyImportPathsMock.mockResolvedValue([getClassifyResult(0), getClassifyResult(1)]);
    detectShardedSetsMock.mockResolvedValue({
      success: true,
      groups: {
        qwen: {
          files: shards,
          validation: { complete: true, missing_shards: [], total_expected: 2, total_found: 2 },
        },
      },
    });
    validateFileTypeMock.mockResolvedValue({ success: true, valid: true, detected_type: 'gguf' });
    getEmbeddedMetadataMock.mockResolvedValue({ success: true, file_type: 'gguf', metadata: {} });
    lookupHFMetadataMock.mockResolvedValue({ success: true, found: false });
    planModelImportMock.mockResolvedValue({
      path: shards[0] ?? '',
      identification: {
        status: 'confirmed',
        candidates: [],
        local_files: [],
        embedded_metadata: {},
        reasons: [],
      },
      package: {
        repo_id: 'Qwen/Qwen3-8B-GGUF',
        revision: '0123456789abcdef0123456789abcdef01234567',
        requested_files: shards,
        model_id: 'llm/qwen3/qwen3-8b-gguf',
        selected_artifact_id: 'qwen3-8b-gguf',
        model_type: 'llm',
        destination: '/library/llm/qwen3/qwen3-8b-gguf',
        files: [],
        missing_files: [],
      },
      ingest: 'download',
      requires_fetch_consent: false,
      reasons: [],
    });
    startSourceImportMock.mockResolvedValue({ success: true });
    const onImportComplete = vi.fn();
    const { result } = renderHook(() => useModelImportWorkflow({
      importPaths: shards,
      onImportComplete,
    }));
    await flushEffects(3);
    await act(async () => {
      result.current.proceedToLookup();
    });
    await flushEffects(6);
    await act(async () => {
      await result.current.startImport();
    });
    await flushEffects(2);

    expect(planModelImportMock).toHaveBeenCalledTimes(1);
    expect(planModelImportMock).toHaveBeenCalledWith(shards[0], shards);
    expect(startSourceImportMock).toHaveBeenCalledTimes(1);
    expect(startSourceImportMock).toHaveBeenCalledWith(expect.objectContaining({ paths: shards }));
    expect(importBatchMock).not.toHaveBeenCalled();
  });

  it('asks consent for a directory import that lacks files', async () => {
    classifyImportPathsMock.mockResolvedValue([
      {
        path: '/imports/tiny-sd-turbo',
        kind: 'single_model_directory',
        suggested_family: 'tiny',
        suggested_official_name: 'tiny-sd-turbo',
        model_type: 'diffusion',
        bundle_format: null,
        pipeline_class: null,
        component_manifest: null,
        reasons: [],
        candidates: [],
      },
    ]);
    detectShardedSetsMock.mockResolvedValue({ success: true, groups: {} });
    planModelImportMock.mockResolvedValue({
      path: '/imports/tiny-sd-turbo',
      identification: {
        status: 'confirmed',
        candidates: [],
        local_files: [],
        embedded_metadata: {},
        reasons: [],
      },
      package: {
        repo_id: 'cc-nms/tiny-sd-turbo',
        revision: '046d65c30faa2b49f4aca8bad97a614bde55a620',
        requested_files: ['unet/diffusion_pytorch_model.fp16.safetensors'],
        model_id: 'diffusion/cc-nms/tiny-sd-turbo',
        selected_artifact_id: 'tiny-sd-turbo',
        model_type: 'diffusion',
        destination: '/library/diffusion/cc-nms/tiny-sd-turbo',
        files: [],
        missing_files: ['README.md'],
      },
      ingest: 'download',
      requires_fetch_consent: true,
      reasons: [],
    });
    startSourceImportMock.mockResolvedValue({ success: true });
    const importPaths = ['/imports/tiny-sd-turbo'];
    const onImportComplete = vi.fn();
    const { result } = renderHook(() => useModelImportWorkflow({ importPaths, onImportComplete }));
    await flushEffects(3);
    await act(async () => {
      result.current.proceedToLookup();
    });
    await flushEffects(4);

    expect(result.current.fetchConsentCount).toBe(1);
    act(() => {
      result.current.toggleFetchMissingConsent();
    });
    await act(async () => {
      await result.current.startImport();
    });
    await flushEffects(2);

    expect(startSourceImportMock).toHaveBeenCalledWith(expect.objectContaining({
      path: '/imports/tiny-sd-turbo',
      fetch_missing: true,
    }));
    expect(importBatchMock).not.toHaveBeenCalled();
  });
});
