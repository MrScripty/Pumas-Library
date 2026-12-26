import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ModelMetadataModal } from './ModelMetadataModal';

const {
  getInferenceSettingsMock,
  getLibraryModelMetadataMock,
  resolveModelPackageFactsMock,
  updateInferenceSettingsMock,
  updateModelNotesMock,
} = vi.hoisted(() => ({
  getInferenceSettingsMock: vi.fn(),
  getLibraryModelMetadataMock: vi.fn(),
  resolveModelPackageFactsMock: vi.fn(),
  updateInferenceSettingsMock: vi.fn(),
  updateModelNotesMock: vi.fn(),
}));

vi.mock('../api/models', () => ({
  modelsAPI: {
    getInferenceSettings: getInferenceSettingsMock,
    getLibraryModelMetadata: getLibraryModelMetadataMock,
    refetchMetadataFromHF: vi.fn(),
    resolveModelPackageFacts: resolveModelPackageFactsMock,
    updateInferenceSettings: updateInferenceSettingsMock,
    updateModelNotes: updateModelNotesMock,
    // The prepared-files panel has its own tests; here the model has none.
    getModelPreparedFiles: async (modelId: string) => ({ model_id: modelId, sets: [], total_bytes: 0 }),
  },
}));

describe('ModelMetadataModal', () => {
  beforeEach(() => vi.resetAllMocks());
  it('renders as a named dialog and closes from the backdrop or Escape key', async () => {
    const onClose = vi.fn();
    getLibraryModelMetadataMock.mockResolvedValue({
      success: true,
      model_id: 'model-1',
      component_manifest: [],
    });
    getInferenceSettingsMock.mockResolvedValue({
      success: true,
      model_id: 'model-1',
      inference_settings: [],
    });

    render(<ModelMetadataModal modelId="model-1" modelName="Test Model" onClose={onClose} />);

    const dialog = screen.getByRole('dialog', { name: 'Test Model' });
    await screen.findByText('No embedded metadata available');
    const backdrop = dialog.parentElement?.querySelector<HTMLElement>('[data-modal-backdrop]');
    if (!backdrop) {
      throw new TypeError('Expected metadata modal backdrop');
    }

    fireEvent.mouseDown(backdrop);
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(document, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it('saves a model thinking level and clears a sampling override back to the model default', async () => {
    const modelId = 'llm/inkling/mini';
    getLibraryModelMetadataMock.mockResolvedValue(metadata(modelId));
    getInferenceSettingsMock.mockResolvedValue({
      success: true,
      model_id: modelId,
      applied_by_pumas: true,
      inference_settings: [
        {
          key: 'reasoning_effort',
          label: 'Thinking Level',
          param_type: 'String',
          default: null,
          constraints: { allowed_values: ['none', 'low', 'high'] },
          blank_means: 'Model default',
          runtimes: [{ provider: 'basalt', applied: true }],
        },
        {
          key: 'temperature',
          label: 'Temperature',
          param_type: 'Number',
          default: 0.7,
          blank_means: 'Model default',
          runtimes: [{ provider: 'basalt', applied: true }],
        },
      ],
    });
    updateInferenceSettingsMock.mockResolvedValue(undefined);
    render(<ModelMetadataModal modelId={modelId} modelName="Inkling 2 Mini" onClose={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Inference' }));
    const thinking = await screen.findByRole('combobox', { name: /Thinking Level/ });
    expect(thinking).toHaveDisplayValue('Model default');
    // Settings Pumas applies belong to the backend's schema: none can be removed.
    expect(screen.queryByTitle('Remove parameter')).toBeNull();
    fireEvent.change(thinking, { target: { value: 'high' } });
    fireEvent.change(screen.getByRole('spinbutton', { name: /Temperature/ }), { target: { value: '' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));

    await screen.findByText('Saved');
    // Only values are submitted; runtime declarations are read-only.
    expect(updateInferenceSettingsMock).toHaveBeenCalledWith(modelId, [
      { key: 'reasoning_effort', label: 'Thinking Level', param_type: 'String', default: 'high', constraints: { allowed_values: ['none', 'low', 'high'] } },
      { key: 'temperature', label: 'Temperature', param_type: 'Number', default: null },
    ]);
  });

  it('says why notes are refused while the model is on a drive that is away', async () => {
    const modelId = 'llm/test/away';
    getLibraryModelMetadataMock.mockResolvedValue(metadata(modelId));
    getInferenceSettingsMock.mockResolvedValue({
      success: true, model_id: modelId, applied_by_pumas: true, inference_settings: [],
    });
    updateModelNotesMock.mockRejectedValueOnce(new Error(
      "Error invoking remote method 'api:call': Error: Validation error for library_volumes: llm/test/away cannot be changed now: Cola is not available: the drive may be unplugged",
    ));
    render(<ModelMetadataModal modelId={modelId} modelName="Away" onClose={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Notes' }));
    fireEvent.change(await screen.findByRole('textbox'), { target: { value: 'mine' } });
    fireEvent.click(screen.getByRole('button', { name: /Save/ }));
    expect(await screen.findByText(
      'Notes were not saved: llm/test/away cannot be changed now: Cola is not available: the drive may be unplugged. Your draft is preserved.',
    )).toBeInTheDocument();
    expect(screen.getByRole('textbox')).toHaveValue('mine');
  });

  it('shows the backend reason when a save is refused', async () => {
    const modelId = 'llm/test/refused';
    getLibraryModelMetadataMock.mockResolvedValue(metadata(modelId));
    getInferenceSettingsMock.mockResolvedValue({
      success: true,
      model_id: modelId,
      applied_by_pumas: true,
      inference_settings: [
        { key: 'top_p', label: 'Top P', param_type: 'Number', default: null, blank_means: 'Model default' },
      ],
    });
    updateInferenceSettingsMock.mockRejectedValueOnce(new Error(
      "Error invoking remote method 'api:call': Error: Invalid parameters: Inference setting top_p was refused: the value is outside the allowed range",
    ));
    // A transport failure after the request left: the outcome is unknown.
    updateInferenceSettingsMock.mockRejectedValueOnce(new Error('RPC request timeout'));
    render(<ModelMetadataModal modelId={modelId} modelName="Refused" onClose={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Inference' }));
    fireEvent.change(await screen.findByRole('spinbutton', { name: /Top P/ }), { target: { value: '0' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));

    expect(await screen.findByText(
      'Save refused: Inference setting top_p was refused: the value is outside the allowed range. Your settings draft is preserved.',
    )).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    expect(await screen.findByText(/Save could not be confirmed/)).toBeInTheDocument();
  });

  it('submits a removed setting for other apps with no value on an applied model', async () => {
    const modelId = 'llm/test/removal';
    getLibraryModelMetadataMock.mockResolvedValue(metadata(modelId));
    getInferenceSettingsMock.mockResolvedValue({
      success: true,
      model_id: modelId,
      applied_by_pumas: true,
      inference_settings: [
        { key: 'top_p', label: 'Top P', param_type: 'Number', default: null, blank_means: 'Model default', runtimes: [{ provider: 'llama_cpp', applied: true }] },
        { key: 'gpu_layers', label: 'GPU Layers', param_type: 'Integer', default: -1, runtimes: [{ provider: 'llama_cpp', applied: false, refusal: 'not_accepted_by_runtime', note: 'Stored for other apps; Pumas does not send it' }] },
      ],
    });
    updateInferenceSettingsMock.mockResolvedValue({ success: true });
    render(<ModelMetadataModal modelId={modelId} modelName="Removal" onClose={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Inference' }));
    fireEvent.click(await screen.findByTitle('Remove parameter'));
    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));

    await waitFor(() => expect(updateInferenceSettingsMock).toHaveBeenCalledWith(modelId, [
      { key: 'top_p', label: 'Top P', param_type: 'Number', default: null },
      { key: 'gpu_layers', label: 'GPU Layers', param_type: 'Integer', default: null },
    ]));
  });

  it('lets the user extend settings Pumas stores for other apps', async () => {
    const modelId = 'llm/other/app-model';
    getLibraryModelMetadataMock.mockResolvedValue(metadata(modelId));
    getInferenceSettingsMock.mockResolvedValue({
      success: true,
      model_id: modelId,
      applied_by_pumas: false,
      inference_settings: [
        { key: 'temperature', label: 'Temperature', param_type: 'Number', default: 0.7 },
      ],
    });
    render(<ModelMetadataModal modelId={modelId} modelName="Other" onClose={vi.fn()} />);

    fireEvent.click(await screen.findByRole('button', { name: 'Inference' }));
    expect(await screen.findByText(/stores these settings for other apps/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /Add Parameter/ })).toBeInTheDocument();
    expect(screen.getByTitle('Remove parameter')).toBeInTheDocument();
  });

  it('lazy loads read-only execution facts when the execution tab is selected', async () => {
    getLibraryModelMetadataMock.mockResolvedValue({
      success: true,
      model_id: 'model-1',
      stored_metadata: { model_id: 'model-1' },
      component_manifest: [],
    });
    getInferenceSettingsMock.mockResolvedValue({
      success: true,
      model_id: 'model-1',
      inference_settings: [],
    });
    resolveModelPackageFactsMock.mockResolvedValue({
      package_facts_contract_version: 3,
      model_ref: { model_id: 'model-1' },
      artifact: {
        artifact_kind: 'hf_compatible_directory',
        entry_path: 'model.safetensors',
        storage_kind: 'library_owned',
        validation_state: 'valid',
      },
      components: [],
      transformers: {
        config_status: 'present',
        config_model_type: 'llama',
        generation_config_status: 'present',
      },
      task: { task_type_primary: 'text_generation' },
      generation_defaults: { status: 'present' },
      custom_code: { requires_custom_code: false },
      backend_hints: { accepted: ['transformers'] },
    });

    render(<ModelMetadataModal modelId="model-1" modelName="Test Model" onClose={vi.fn()} />);

    expect(resolveModelPackageFactsMock).not.toHaveBeenCalled();

    fireEvent.click(await screen.findByRole('button', { name: 'Execution Facts' }));

    expect(resolveModelPackageFactsMock).toHaveBeenCalledWith('model-1');
    expect(await screen.findByText('Package Facts Contract Version')).toBeInTheDocument();
    expect(screen.getByText('3')).toBeInTheDocument();
    expect(screen.getByText('Artifact')).toBeInTheDocument();
  });

  it.each(['rejected', 'wrong-model'] as const)('shows %s settings as unavailable, not editable empty success', async (failure) => {
    getLibraryModelMetadataMock.mockResolvedValue(metadata('model-1'));
    if (failure === 'rejected') getInferenceSettingsMock.mockRejectedValue(new Error('read failed'));
    else getInferenceSettingsMock.mockResolvedValue({ success: true, model_id: 'other', inference_settings: [] });
    render(<ModelMetadataModal modelId="model-1" modelName="Model" onClose={vi.fn()} />);
    await screen.findByText('No embedded metadata available');
    fireEvent.click(screen.getByRole('button', { name: 'Inference' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Unable to load inference settings');
    expect(screen.queryByRole('button', { name: /Save/ })).not.toBeInTheDocument();
  });

  it('names an unreadable chat template as the reason settings cannot load', async () => {
    getLibraryModelMetadataMock.mockResolvedValue(metadata('model-1'));
    getInferenceSettingsMock.mockRejectedValue(new Error(
      "Error invoking remote method 'api:call': Error: Validation error for chat_template: The chat template of /m/model.gguf could not be read: unexpected end of file",
    ));
    render(<ModelMetadataModal modelId="model-1" modelName="Model" onClose={vi.fn()} />);
    await screen.findByText('No embedded metadata available');
    fireEvent.click(screen.getByRole('button', { name: 'Inference' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Unable to load inference settings: The chat template of /m/model.gguf could not be read: unexpected end of file',
    );
  });

  it.each(['success', 'failure'] as const)('does not apply superseded %s reads to a replacement model', async (outcome) => {
    const oldMetadata = deferred();
    const oldSettings = deferred();
    getLibraryModelMetadataMock.mockReturnValueOnce(oldMetadata.promise).mockResolvedValue(metadata('model-2'));
    getInferenceSettingsMock.mockReturnValueOnce(oldSettings.promise).mockResolvedValue({ success: true, model_id: 'model-2', inference_settings: [] });
    const { rerender } = render(<ModelMetadataModal modelId="model-1" modelName="First" onClose={vi.fn()} />);
    rerender(<ModelMetadataModal modelId="model-2" modelName="Second" onClose={vi.fn()} />);
    await screen.findByText('No embedded metadata available');
    await act(async () => {
      if (outcome === 'failure') {
        oldMetadata.reject(new Error('old metadata failed'));
        oldSettings.reject(new Error('old settings failed'));
      } else {
        oldMetadata.resolve({ ...metadata('model-1'), embedded_metadata: { file_type: 'gguf', metadata: { stale: 'Old content' } } });
        oldSettings.resolve({ success: true, model_id: 'model-1', inference_settings: [] });
      }
    });
    expect(screen.getByRole('dialog', { name: 'Second' })).toBeInTheDocument();
    expect(screen.getByText('No embedded metadata available')).toBeInTheDocument();
    expect(screen.queryByText('Old content')).not.toBeInTheDocument();
    expect(screen.queryByText('old metadata failed')).not.toBeInTheDocument();
  });

  it('resets loaded metadata and edit state when the model changes', async () => {
    getLibraryModelMetadataMock.mockResolvedValueOnce({ ...metadata('model-1'), embedded_metadata: { file_type: 'gguf', metadata: { old: 'Old content' } } }).mockResolvedValue(metadata('model-2'));
    getInferenceSettingsMock.mockResolvedValueOnce({ success: true, model_id: 'model-1', inference_settings: [] }).mockResolvedValue({ success: true, model_id: 'model-2', inference_settings: [] });
    const { rerender } = render(<ModelMetadataModal modelId="model-1" modelName="First" onClose={vi.fn()} />);
    await screen.findByText('Old content');
    fireEvent.click(screen.getByRole('button', { name: 'Inference' }));
    rerender(<ModelMetadataModal modelId="model-2" modelName="Second" onClose={vi.fn()} />);
    await screen.findByText('No embedded metadata available');
    expect(screen.queryByText('Old content')).not.toBeInTheDocument();
  });

  it('rejects metadata for a different model', async () => {
    getLibraryModelMetadataMock.mockResolvedValue(metadata('other'));
    getInferenceSettingsMock.mockResolvedValue({ success: true, model_id: 'model-1', inference_settings: [] });
    render(<ModelMetadataModal modelId="model-1" modelName="Model" onClose={vi.fn()} />);
    expect(await screen.findByText('Failed to load metadata')).toBeInTheDocument();
  });
});

function metadata(modelId: string) {
  return { success: true, model_id: modelId };
}

function deferred() {
  let resolve!: (value: unknown) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<unknown>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}
