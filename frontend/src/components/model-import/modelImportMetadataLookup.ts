import type { Dispatch, SetStateAction } from 'react';
import { importAPI } from '../../api/import';
import { getLogger } from '../../utils/logger';
import type { ModelImportPlan } from '../../types/api';
import type { ImportEntryKind, ImportEntryStatus } from './modelImportWorkflowTypes';

const logger = getLogger('ModelImportDialog');

export interface MetadataLookupEntry {
  filename: string;
  kind: ImportEntryKind;
  path: string;
  /** Shard set this file belongs to, and every file of the set. */
  setKey?: string;
  setPaths?: string[];
}

interface RunMetadataLookupOptions {
  entriesToProcess: MetadataLookupEntry[];
  setEntries: Dispatch<SetStateAction<ImportEntryStatus[]>>;
  setLookupProgress: Dispatch<SetStateAction<{ current: number; total: number }>>;
}

export async function runMetadataLookup({
  entriesToProcess,
  setEntries,
  setLookupProgress,
}: RunMetadataLookupOptions) {
  // One backend plan per model: a shard set is planned once, for all its files.
  const setPlans = new Map<string, Promise<ModelImportPlan | null>>();
  const planFor = (entry: MetadataLookupEntry) => {
    if (!entry.setKey || !entry.setPaths) {
      return importAPI.planModelImport(entry.path);
    }
    let plan = setPlans.get(entry.setKey);
    if (!plan) {
      plan = importAPI.planModelImport(entry.setPaths[0] ?? entry.path, entry.setPaths);
      setPlans.set(entry.setKey, plan);
    }
    return plan;
  };
  const attachPlan = async (entry: MetadataLookupEntry) => {
    const plan = await planFor(entry);
    setEntries((prev) => prev.map((candidate) => (
      candidate.path === entry.path ? { ...candidate, importPlan: plan } : candidate
    )));
    return plan;
  };

  for (let index = 0; index < entriesToProcess.length; index += 1) {
    const entry = entriesToProcess[index];
    if (!entry) continue;

    try {
      if (entry.kind === 'directory_model') {
        const plan = await attachPlan(entry);
        setEntries((prev) => prev.map((candidate) => (
          candidate.path === entry.path
            ? {
              ...candidate,
              metadataStatus: plan?.identification.status === 'confirmed' ? 'found' : 'not_found',
            }
            : candidate
        )));
        setLookupProgress({ current: index + 1, total: entriesToProcess.length });
        continue;
      }

      if (entry.kind === 'external_diffusers_bundle') {
        await attachPlan(entry);
        const result = await importAPI.lookupHFMetadataForBundleDirectory(entry.path);
        setEntries((prev) => prev.map((candidate) => {
          if (candidate.path !== entry.path) return candidate;
          if (result.success && result.found && result.metadata) {
            return {
              ...candidate,
              hfMetadata: result.metadata,
              metadataStatus: 'found',
            };
          }
          return {
            ...candidate,
            metadataStatus: result.success ? 'not_found' : 'error',
          };
        }));
        setLookupProgress({ current: index + 1, total: entriesToProcess.length });
        continue;
      }

      const typeResult = await importAPI.validateFileType(entry.path);

      setEntries((prev) => prev.map((candidate) => {
        if (candidate.path !== entry.path) return candidate;
        return {
          ...candidate,
          validFileType: typeResult.valid,
          detectedFileType: typeResult.detected_type,
          metadataStatus: typeResult.valid ? candidate.metadataStatus : 'error',
        };
      }));

      if (!typeResult.valid) {
        setLookupProgress({ current: index + 1, total: entriesToProcess.length });
        continue;
      }

      if (typeResult.detected_type === 'gguf' || typeResult.detected_type === 'safetensors') {
        // Embedded metadata is shown to the user; identification is the backend's.
        try {
          const embeddedResult = await importAPI.getEmbeddedMetadata(entry.path);
          if (embeddedResult.success && embeddedResult.metadata) {
            const metadata = embeddedResult.metadata;
            setEntries((prev) => prev.map((candidate) => (
              candidate.path === entry.path
                ? { ...candidate, embeddedMetadata: metadata, embeddedMetadataStatus: 'loaded' }
                : candidate
            )));
          }
        } catch (error) {
          logger.debug('Failed to read embedded metadata', { error });
        }
      }

      await attachPlan(entry);

      const result = await importAPI.lookupHFMetadata(entry.filename, entry.path);
      setEntries((prev) => prev.map((candidate) => {
        if (candidate.path !== entry.path) return candidate;
        if (result.success && result.found && result.metadata) {
          return {
            ...candidate,
            hfMetadata: result.metadata,
            metadataStatus: 'found',
          };
        }
        return {
          ...candidate,
          metadataStatus: 'not_found',
        };
      }));
      setLookupProgress({ current: index + 1, total: entriesToProcess.length });
    } catch (error) {
      logger.error('Metadata lookup failed', { file: entry.filename, error });
      setEntries((prev) => prev.map((candidate) => (
        candidate.path === entry.path
          ? { ...candidate, metadataStatus: 'error' }
          : candidate
      )));
      setLookupProgress({ current: index + 1, total: entriesToProcess.length });
    }
  }
}
