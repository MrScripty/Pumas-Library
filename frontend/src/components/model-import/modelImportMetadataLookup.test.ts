import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { SetStateAction } from 'react';
import type {
  EmbeddedMetadataResponse,
  FileTypeValidationResponse,
  HFMetadataLookupResponse,
  ModelImportPlan,
} from '../../types/api';
import type { ImportEntryStatus } from './modelImportWorkflowTypes';
import { runMetadataLookup } from './modelImportMetadataLookup';

const {
  getEmbeddedMetadataMock,
  lookupHFMetadataForBundleDirectoryMock,
  lookupHFMetadataMock,
  planModelImportMock,
  validateFileTypeMock,
} = vi.hoisted(() => ({
  planModelImportMock: vi.fn<(_path: string) => Promise<ModelImportPlan | null>>(),
  getEmbeddedMetadataMock: vi.fn<(_path: string) => Promise<EmbeddedMetadataResponse>>(),
  lookupHFMetadataForBundleDirectoryMock: vi.fn<(_path: string) => Promise<HFMetadataLookupResponse>>(),
  lookupHFMetadataMock: vi.fn<(_filename: string, _path?: string | null) => Promise<HFMetadataLookupResponse>>(),
  validateFileTypeMock: vi.fn<(_path: string) => Promise<FileTypeValidationResponse>>(),
}));

vi.mock('../../api/import', () => ({
  importAPI: {
    getEmbeddedMetadata: getEmbeddedMetadataMock,
    lookupHFMetadata: lookupHFMetadataMock,
    lookupHFMetadataForBundleDirectory: lookupHFMetadataForBundleDirectoryMock,
    planModelImport: planModelImportMock,
    validateFileType: validateFileTypeMock,
  },
}));

function createEntry(overrides: Partial<ImportEntryStatus> = {}): ImportEntryStatus {
  return {
    path: '/imports/model.gguf',
    originPath: '/imports/model.gguf',
    filename: 'model.gguf',
    kind: 'single_file',
    status: 'pending',
    securityTier: 'safe',
    securityAcknowledged: true,
    metadataStatus: 'pending',
    suggestedFamily: 'qwen',
    suggestedOfficialName: 'Qwen 3 8B',
    modelType: 'llm',
    ...overrides,
  };
}

function createHarness(initialEntries: ImportEntryStatus[]) {
  let entries = initialEntries;
  let lookupProgress = { current: 0, total: 0 };
  return {
    get entries() {
      return entries;
    },
    get lookupProgress() {
      return lookupProgress;
    },
    setEntries: (updater: SetStateAction<ImportEntryStatus[]>) => {
      entries = typeof updater === 'function' ? updater(entries) : updater;
    },
    setLookupProgress: (
      updater: SetStateAction<{ current: number; total: number }>
    ) => {
      lookupProgress = typeof updater === 'function'
        ? updater(lookupProgress)
        : updater;
    },
  };
}

describe('runMetadataLookup', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('projects the backend plan and never derives a repo id from embedded metadata', async () => {
    validateFileTypeMock.mockResolvedValue({
      success: true,
      valid: true,
      detected_type: 'gguf',
    });
    getEmbeddedMetadataMock.mockResolvedValue({
      success: true,
      file_type: 'gguf',
      metadata: {
        'general.repo_url': 'https://huggingface.co/Qwen/Qwen3-8B',
      },
    });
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
    planModelImportMock.mockResolvedValue(plan);
    lookupHFMetadataMock.mockResolvedValue({ success: true, found: false });
    const harness = createHarness([createEntry()]);

    await runMetadataLookup({
      entriesToProcess: [
        { path: '/imports/model.gguf', filename: 'model.gguf', kind: 'single_file' },
      ],
      setEntries: harness.setEntries,
      setLookupProgress: harness.setLookupProgress,
    });

    expect(planModelImportMock).toHaveBeenCalledWith('/imports/model.gguf');
    expect(lookupHFMetadataMock).toHaveBeenCalledTimes(1);
    expect(harness.entries[0]?.importPlan).toEqual(plan);
    expect(harness.entries[0]?.embeddedMetadataStatus).toBe('loaded');
    // The embedded URL names the original repository; it is not a match.
    expect(harness.entries[0]?.hfMetadata).toBeUndefined();
    expect(harness.entries[0]?.metadataStatus).toBe('not_found');
    expect(harness.lookupProgress).toEqual({ current: 1, total: 1 });
  });

  it('looks up external bundle directory metadata through the bundle endpoint', async () => {
    lookupHFMetadataForBundleDirectoryMock.mockResolvedValue({
      success: true,
      found: true,
      metadata: {
        repo_id: 'org/bundle',
        official_name: 'Bundle',
        family: 'org',
        match_method: 'filename_exact',
        match_confidence: 0.9,
        requires_confirmation: false,
      },
    });
    const harness = createHarness([
      createEntry({
        path: '/imports/bundle',
        filename: 'bundle',
        kind: 'external_diffusers_bundle',
      }),
    ]);

    await runMetadataLookup({
      entriesToProcess: [
        { path: '/imports/bundle', filename: 'bundle', kind: 'external_diffusers_bundle' },
      ],
      setEntries: harness.setEntries,
      setLookupProgress: harness.setLookupProgress,
    });

    expect(harness.entries[0]?.metadataStatus).toBe('found');
    expect(harness.entries[0]?.hfMetadata?.repo_id).toBe('org/bundle');
    expect(validateFileTypeMock).not.toHaveBeenCalled();
  });

  it('marks invalid single-file entries as lookup errors and still advances progress', async () => {
    validateFileTypeMock.mockResolvedValue({
      success: true,
      valid: false,
      detected_type: 'unknown',
    });
    const harness = createHarness([createEntry()]);

    await runMetadataLookup({
      entriesToProcess: [
        { path: '/imports/model.gguf', filename: 'model.gguf', kind: 'single_file' },
      ],
      setEntries: harness.setEntries,
      setLookupProgress: harness.setLookupProgress,
    });

    expect(harness.entries[0]?.validFileType).toBe(false);
    expect(harness.entries[0]?.metadataStatus).toBe('error');
    expect(harness.lookupProgress).toEqual({ current: 1, total: 1 });
  });
});
