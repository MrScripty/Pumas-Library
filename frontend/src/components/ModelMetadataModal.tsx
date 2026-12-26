/**
 * Modal for displaying model metadata (stored and embedded),
 * editing inference settings, and managing user-authored notes.
 *
 * Displays metadata for a library model when ctrl+clicked.
 */

import React, { useEffect, useState } from 'react';
import { Loader2 } from 'lucide-react';
import { modelsAPI } from '../api/models';
import { useModelExecutionFacts } from '../hooks/useModelExecutionFacts';
import type { BundleComponentManifestEntry, InferenceParamSchema } from '../types/api';
import { getStoredNotes, type MetadataSource } from './ModelMetadataFieldConfig';
import { ModelCategoryControl } from './ModelCategoryControl';
import { ModelStorageControl } from './ModelStorageControl';
import { ModelMetadataModalContent } from './ModelMetadataModalContent';
import { ModelMetadataModalFrame } from './ModelMetadataModalFrame';

interface ModelMetadataModalProps {
  modelId: string;
  modelName: string;
  onClose: () => void;
}

/**
 * The backend's refusal from a bridged error message: a refused setting
 * ("Inference setting <key> was refused: <reason>"), a chat template it could
 * not read, or a model whose library volume takes no change now ("<model>
 * cannot be changed now: <reason>"). Null for any other failure, whose outcome is unknown (a
 * timeout may follow a completed write).
 */
function changeRefusal(message: string): string | null {
  const refusal =
    /(?:Inference setting .+? was refused|The chat template of .+? could not be read|\S+ cannot be changed now): .+$/
    .exec(message);
  return refusal?.[0].trim() ?? null;
}

export const ModelMetadataModal: React.FC<ModelMetadataModalProps> = (props) => (
  <ModelMetadataModalSession key={props.modelId} {...props} />
);

const ModelMetadataModalSession: React.FC<ModelMetadataModalProps> = ({
  modelId,
  modelName,
  onClose,
}) => {
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [storedMetadata, setStoredMetadata] = useState<Record<string, unknown> | null>(null);
  const [embeddedMetadata, setEmbeddedMetadata] = useState<Record<string, unknown> | null>(null);
  const [embeddedFileType, setEmbeddedFileType] = useState<string | null>(null);
  const [primaryFile, setPrimaryFile] = useState<string | null>(null);
  const [componentManifest, setComponentManifest] = useState<BundleComponentManifestEntry[]>([]);
  const [showComponents, setShowComponents] = useState(false);
  const [activeSource, setActiveSource] = useState<MetadataSource>('embedded');
  const [showAllFields, setShowAllFields] = useState(false);
  const [refetching, setRefetching] = useState(false);
  const [refetchError, setRefetchError] = useState<string | null>(null);
  const [expandedFieldKeys, setExpandedFieldKeys] = useState<Set<string>>(new Set());
  const [copiedFieldKey, setCopiedFieldKey] = useState<string | null>(null);
  const { executionFacts, executionFactsError, executionFactsLoading } =
    useModelExecutionFacts(modelId, activeSource);

  // Inference settings state
  const [inferenceSettings, setInferenceSettings] = useState<InferenceParamSchema[]>([]);
  const [inferenceSettingsError, setInferenceSettingsError] = useState<string | null>(null);
  // The backend declares whether Pumas applies these settings (a fixed schema)
  // or stores them for other apps (a schema the user may extend).
  const [settingsAppliedByPumas, setSettingsAppliedByPumas] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saveSuccess, setSaveSuccess] = useState(false);
  const [addingParam, setAddingParam] = useState(false);
  // Settings for other apps removed from a model whose settings Pumas
  // applies: a save there replaces only what it submits, so a removal is
  // submitted as the setting with no value.
  const [removedSettings, setRemovedSettings] = useState<InferenceParamSchema[]>([]);
  const [newParam, setNewParam] = useState({ key: '', label: '', param_type: 'Integer' as InferenceParamSchema['param_type'] });
  const [notesDraft, setNotesDraft] = useState('');
  const [notesPreview, setNotesPreview] = useState(false);
  const [notesSaving, setNotesSaving] = useState(false);
  const [notesSaveError, setNotesSaveError] = useState<string | null>(null);
  const [notesSaveSuccess, setNotesSaveSuccess] = useState(false);

  const serializeFieldValue = (value: unknown): string => {
    const serialized: unknown = JSON.stringify(value, null, 2);
    return typeof serialized === 'string' ? serialized : String(value);
  };

  const handleRefetchFromHF = async () => {
    setRefetching(true);
    setRefetchError(null);
    try {
      const result = await modelsAPI.refetchMetadataFromHF(modelId);
      if (result.success && result.metadata) {
        setStoredMetadata(result.metadata);
        setNotesDraft(getStoredNotes(result.metadata));
        setActiveSource('stored');
      } else {
        setRefetchError(result.error || 'Failed to refetch metadata');
      }
    } catch (e) {
      setRefetchError(e instanceof Error ? e.message : 'Unknown error');
    } finally {
      setRefetching(false);
    }
  };

  // The backend decides the category, its source, and the task and
  // modalities that follow it; re-read those instead of guessing them.
  const refreshCategoryFields = async () => {
    try {
      const fresh = await modelsAPI.getLibraryModelMetadata(modelId);
      if (fresh.model_id !== modelId || !fresh.stored_metadata) return;
      const stored = fresh.stored_metadata;
      setStoredMetadata((prev) => ({
        ...(prev ?? {}),
        model_type: stored['model_type'],
        model_type_resolution_source: stored['model_type_resolution_source'],
        model_type_resolution_confidence: stored['model_type_resolution_confidence'],
        task_type_primary: stored['task_type_primary'],
        input_modalities: stored['input_modalities'],
        output_modalities: stored['output_modalities'],
        review_reasons: stored['review_reasons'],
      }));
    } catch {
      setError('The category was saved, but the metadata could not be reloaded. Close and reopen this model.');
    }
  };

  useEffect(() => {
    // The bridge cannot cancel reads. Observe completion, but only this mounted
    // model session may apply it; replacement also discards model-specific drafts.
    let superseded = false;
    async function fetchMetadata() {
      setLoading(true);
      setError(null);
      try {
        const [metadataRead, settingsRead] = await Promise.allSettled([
          modelsAPI.getLibraryModelMetadata(modelId),
          modelsAPI.getInferenceSettings(modelId),
        ]);
        if (superseded) return;
        if (metadataRead.status === 'rejected') {
          setError('Failed to load metadata');
          return;
        }
        const metaResult = metadataRead.value;

        if (metaResult.model_id === modelId) {
          setStoredMetadata(metaResult.stored_metadata ?? null);
          setNotesDraft(getStoredNotes(metaResult.stored_metadata ?? null));
          if (metaResult.embedded_metadata) {
            setEmbeddedMetadata(metaResult.embedded_metadata.metadata);
            setEmbeddedFileType(metaResult.embedded_metadata.file_type);
          }
          setPrimaryFile(metaResult.primary_file ?? null);
          setComponentManifest([...(metaResult.component_manifest ?? [])]);
        } else {
          setError('Failed to load metadata');
        }

        if (settingsRead.status === 'fulfilled'
            && settingsRead.value.model_id === modelId) {
          setSettingsAppliedByPumas(settingsRead.value.applied_by_pumas);
          setInferenceSettings(settingsRead.value.inference_settings.map((param) => ({
            ...param,
            constraints: param.constraints == null ? param.constraints : {
              ...param.constraints,
              allowed_values: param.constraints.allowed_values == null
                ? param.constraints.allowed_values : [...param.constraints.allowed_values],
            },
          })));
        } else {
          // A chat template the backend could not read is named with its
          // reason; reopening will not help until the file is readable.
          const refusal = settingsRead.status === 'rejected' && settingsRead.reason instanceof Error
            ? changeRefusal(settingsRead.reason.message)
            : null;
          setInferenceSettingsError(refusal
            ? `Unable to load inference settings: ${refusal}`
            : 'Unable to load inference settings. Close and reopen this model to retry.');
        }
      } catch (e) {
        if (!superseded) setError(e instanceof Error ? e.message : 'Unknown error');
      } finally {
        if (!superseded) setLoading(false);
      }
    }
    void fetchMetadata();
    return () => { superseded = true; };
  }, [modelId]);

  useEffect(() => {
    setNotesDraft('');
    setNotesPreview(false);
    setNotesSaveError(null);
    setNotesSaveSuccess(false);
  }, [modelId]);

  // ========================================
  // Inference settings handlers
  // ========================================

  const handleParamDefaultChange = (index: number, value: string) => {
    setInferenceSettings((prev) => {
      const next = [...prev];
      const param = next[index];
      if (!param) {
        return prev;
      }
      const updated = { ...param };
      if (value === '' && (param.param_type !== 'String' || param.blank_means != null)) {
        updated.default = null;
      } else if (param.param_type === 'Integer') {
        const parsed = parseInt(value, 10);
        updated.default = isNaN(parsed) ? value : parsed;
      } else if (param.param_type === 'Number') {
        const parsed = parseFloat(value);
        updated.default = isNaN(parsed) ? value : parsed;
      } else if (param.param_type === 'Boolean') {
        updated.default = value === 'true';
      } else {
        updated.default = value;
      }
      next[index] = updated;
      return next;
    });
  };

  const handleRemoveParam = (index: number) => {
    const removed = inferenceSettings[index];
    if (settingsAppliedByPumas && removed) {
      setRemovedSettings((prev) => [...prev, { ...removed, default: null }]);
    }
    setInferenceSettings((prev) => prev.filter((_, i) => i !== index));
  };

  const handleAddParam = () => {
    if (!newParam.key.trim() || !newParam.label.trim()) return;

    const defaultVal = newParam.param_type === 'Integer' || newParam.param_type === 'Number' ? 0
      : newParam.param_type === 'Boolean' ? false : '';

    setInferenceSettings((prev) => [
      ...prev,
      {
        key: newParam.key.trim(),
        label: newParam.label.trim(),
        param_type: newParam.param_type,
        default: defaultVal,
      },
    ]);
    setNewParam({ key: '', label: '', param_type: 'Integer' });
    setAddingParam(false);
  };

  const handleSaveInferenceSettings = async () => {
    setSaving(true);
    setSaveError(null);
    setSaveSuccess(false);
    try {
      // Blank meanings and runtime declarations are read-only projections of
      // the backend surface; a save submits only the values.
      const kept = new Set(inferenceSettings.map((setting) => setting.key));
      const removals = [...new Map(removedSettings
        .filter((setting) => !kept.has(setting.key))
        .map((setting) => [setting.key, setting])).values()];
      await modelsAPI.updateInferenceSettings(
        modelId,
        [...inferenceSettings, ...removals]
          .map(({ blank_means: _blank, runtimes: _runtimes, ...setting }) => setting),
      );
      setRemovedSettings([]);
      setSaveSuccess(true);
      setTimeout(() => setSaveSuccess(false), 2000);
    } catch (e) {
      // A refusal names the setting and why; nothing was saved.
      const refusal = e instanceof Error ? changeRefusal(e.message) : null;
      setSaveError(refusal
        ? `Save refused: ${refusal}. Your settings draft is preserved.`
        : 'Save could not be confirmed. Your settings draft is preserved; reopen the model to check stored values before retrying.');
    } finally {
      setSaving(false);
    }
  };

  const savedNotes = getStoredNotes(storedMetadata);
  const notesDirty = notesDraft !== savedNotes;

  const handleSaveNotes = async () => {
    setNotesSaving(true);
    setNotesSaveError(null);
    setNotesSaveSuccess(false);
    try {
      const result = await modelsAPI.updateModelNotes(
        modelId,
        notesDraft.trim() === '' ? null : notesDraft
      );
      if (result.success) {
        const nextNotes = result.notes ?? '';
        setNotesDraft(nextNotes);
        setStoredMetadata((prev) => ({
          ...(prev ?? {}),
          notes: result.notes ?? null,
        }));
        setNotesSaveSuccess(true);
        setTimeout(() => setNotesSaveSuccess(false), 2000);
      } else {
        setNotesSaveError('Notes were not saved. Your draft is preserved.');
      }
    } catch (e) {
      const refusal = e instanceof Error ? changeRefusal(e.message) : null;
      setNotesSaveError(refusal
        ? `Notes were not saved: ${refusal}. Your draft is preserved.`
        : 'Save could not be confirmed. Your notes draft is preserved; reopen the model to check stored values before retrying.');
    } finally {
      setNotesSaving(false);
    }
  };

  const toggleFieldExpanded = (fieldKey: string) => {
    setExpandedFieldKeys((prev) => {
      const next = new Set(prev);
      if (next.has(fieldKey)) {
        next.delete(fieldKey);
      } else {
        next.add(fieldKey);
      }
      return next;
    });
  };

  const handleCopyFieldValue = async (fieldKey: string, value: unknown) => {
    try {
      const serialized = typeof value === 'string' ? value : serializeFieldValue(value);
      await navigator.clipboard.writeText(serialized);
      setCopiedFieldKey(fieldKey);
      setTimeout(() => {
        setCopiedFieldKey((current) => (current === fieldKey ? null : current));
      }, 1500);
    } catch {
      // Clipboard write failures are non-fatal; leave UI unchanged.
    }
  };

  return (
    <ModelMetadataModalFrame
      isLoading={loading}
      isRefetching={refetching}
      modelName={modelName}
      onClose={onClose}
      onRefetch={() => void handleRefetchFromHF()}
    >
          {loading ? (
            <div className="flex items-center justify-center py-8">
              <Loader2 className="w-6 h-6 animate-spin text-[hsl(var(--text-muted))]" />
              <span className="ml-2 text-[hsl(var(--text-muted))]">Loading metadata...</span>
            </div>
          ) : error ? (
            <div className="text-center py-8 text-[hsl(var(--accent-error))]">{error}</div>
          ) : (
            <>
            <ModelStorageControl modelId={modelId} modelName={modelName} />
            {typeof storedMetadata?.['model_type'] === 'string' && (
              <ModelCategoryControl
                modelId={modelId}
                category={storedMetadata['model_type']}
                resolutionSource={typeof storedMetadata['model_type_resolution_source'] === 'string'
                  ? storedMetadata['model_type_resolution_source']
                  : null}
                onChanged={() => void refreshCategoryFields()}
              />
            )}
            <ModelMetadataModalContent
              activeSource={activeSource}
              addingParam={addingParam}
              componentManifest={componentManifest}
              copiedFieldKey={copiedFieldKey}
              embeddedFileType={embeddedFileType}
              embeddedMetadata={embeddedMetadata}
              executionFacts={executionFacts}
              executionFactsError={executionFactsError}
              executionFactsLoading={executionFactsLoading}
              expandedFieldKeys={expandedFieldKeys}
            inferenceSettings={inferenceSettings}
            inferenceSettingsError={inferenceSettingsError}
            settingsAppliedByPumas={settingsAppliedByPumas}
            modelId={modelId}
            modelName={modelName}
            newParam={newParam}
              notesDirty={notesDirty}
              notesDraft={notesDraft}
              notesPreview={notesPreview}
              notesSaveError={notesSaveError}
              notesSaveSuccess={notesSaveSuccess}
              notesSaving={notesSaving}
              primaryFile={primaryFile}
              refetchError={refetchError}
              saveError={saveError}
              saveSuccess={saveSuccess}
              saving={saving}
              showAllFields={showAllFields}
              showComponents={showComponents}
              storedMetadata={storedMetadata}
              onActiveSourceChange={setActiveSource}
              onAddParam={handleAddParam}
              onCopyFieldValue={(fieldKey, value) => void handleCopyFieldValue(fieldKey, value)}
              onNewParamChange={setNewParam}
              onNotesDraftChange={setNotesDraft}
              onNotesPreviewChange={setNotesPreview}
              onParamDefaultChange={handleParamDefaultChange}
              onRemoveParam={handleRemoveParam}
              onRevertNotes={() => setNotesDraft(savedNotes)}
              onSaveInferenceSettings={handleSaveInferenceSettings}
              onSaveNotes={handleSaveNotes}
              onSetAddingParam={setAddingParam}
              onToggleComponents={() => setShowComponents((prev) => !prev)}
              onToggleFieldExpanded={toggleFieldExpanded}
              onToggleShowAllFields={() => setShowAllFields((prev) => !prev)}
            />
            </>
          )}
    </ModelMetadataModalFrame>
  );
};
