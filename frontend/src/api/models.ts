/**
 * Model Management API
 *
 * Handles all model-related API calls to the backend.
 */

import { api, isAPIAvailable } from './adapter';
import { APIError } from '../errors';
import type {
  CompanionBackfillReport,
  ModelDocumentsResponse,
  ModelPreparedFilesResponse,
  RemovePreparedFilesResponse,
  LibraryModelMetadataResponse,
  InferenceParamSchema,
  InferenceSettingsResponse,
  ResolvedModelPackageFacts,
  UpdateModelNotesResponse,
  SetModelCategoryResponse,
  UpdateInferenceSettingsResponse,
} from '../types/api';
import type { ModelComponents } from '../types/api-runtime-profiles';

class ModelsAPI {
  async inspectRetainedDownload(downloadId:string) {
    return this.getAPI().inspect_retained_download(downloadId);
  }
  async resolveRetainedDownload(request:import('@pumas/desktop-contract').DownloadResolutionRequest) {
    return this.getAPI().resolve_retained_download(request);
  }
  private getAPI() {
    if (!isAPIAvailable()) {
      throw new APIError('API not available');
    }
    return api;
  }

  async getModels() {
    const api = this.getAPI();
    return await api.get_models();
  }

  async scanSharedStorage() {
    const api = this.getAPI();
    return await api.scan_shared_storage();
  }

  async getRelatedModels(modelId: string, limit?: number) {
    const api = this.getAPI();
    return await api.get_related_models(modelId, limit);
  }

  async resumePartialDownload(modelId: string, recoveryToken: string) {
    const api = this.getAPI();
    return await api.resume_partial_download(modelId, recoveryToken);
  }

  /** Record which library file fills each part of a model. */
  async setModelComponents(modelId: string, components: ModelComponents) {
    return await this.getAPI().set_model_components(modelId, components);
  }

  async clearModelComponents(modelId: string) {
    return await this.getAPI().clear_model_components(modelId);
  }

  async deleteModel(modelId: string) {
    const api = this.getAPI();
    return await api.delete_model_with_cascade(modelId);
  }

  async finishRetainedImport(modelId: string) {
    const api = this.getAPI();
    return await api.finish_retained_import(modelId);
  }

  /**
   * Get metadata for a library model (both stored and embedded).
   */
  async getLibraryModelMetadata(modelId: string): Promise<LibraryModelMetadataResponse> {
    const api = this.getAPI();
    return await api.get_library_model_metadata(modelId);
  }

  async resolveModelPackageFacts(modelId: string): Promise<ResolvedModelPackageFacts> {
    const api = this.getAPI();
    return await api.resolve_model_package_facts(modelId);
  }

  /**
   * Refetch model metadata from HuggingFace.
   *
   * Uses the stored repo_id if available, otherwise falls back to
   * filename-based lookup.
   */
  async refetchMetadataFromHF(modelId: string): Promise<{
    success: boolean;
    model_id: string;
    metadata: Record<string, unknown> | null;
    error?: string;
  }> {
    const api = this.getAPI();
    return await api.refetch_model_metadata_from_hf(modelId);
  }

  /** The model card, license documents and code stored with a model. */
  async getModelDocuments(modelId: string): Promise<ModelDocumentsResponse> {
    return await this.getAPI().get_model_documents(modelId);
  }

  /** The prepared copies runtimes keep of a model's files. */
  async getModelPreparedFiles(modelId: string): Promise<ModelPreparedFilesResponse> {
    return await this.getAPI().get_model_prepared_files(modelId);
  }

  /** Remove one set of a model's prepared files, or learn why not. */
  async removeModelPreparedFiles(
    modelId: string,
    provider: string,
    setId: string
  ): Promise<RemovePreparedFilesResponse> {
    return await this.getAPI().remove_model_prepared_files(modelId, provider, setId);
  }

  /** Fetch (or, with `dryRun`, plan) the companion files a model is missing. */
  async backfillModelCompanionFiles(
    modelId: string,
    dryRun: boolean
  ): Promise<CompanionBackfillReport> {
    return await this.getAPI().backfill_model_companion_files(modelId, dryRun);
  }

  /** Fetch (or, with `dryRun`, plan) every library model's missing companion files. */
  async backfillLibraryCompanionFiles(dryRun: boolean): Promise<CompanionBackfillReport> {
    return await this.getAPI().backfill_library_companion_files(dryRun);
  }

  /**
   * Get inference settings schema for a model.
   */
  async getInferenceSettings(modelId: string): Promise<InferenceSettingsResponse> {
    const api = this.getAPI();
    return await api.get_inference_settings(modelId);
  }

  /**
   * Update (replace) inference settings schema for a model.
   */
  async updateInferenceSettings(
    modelId: string,
    inferenceSettings: InferenceParamSchema[]
  ): Promise<UpdateInferenceSettingsResponse> {
    const api = this.getAPI();
    return await api.update_inference_settings(modelId, inferenceSettings);
  }

  async updateModelNotes(
    modelId: string,
    notes?: string | null
  ): Promise<UpdateModelNotesResponse> {
    const api = this.getAPI();
    return await api.update_model_notes(modelId, notes);
  }

  /** Choose a model's category, or clear the choice (`null`) to re-detect it. */
  async setModelCategory(
    modelId: string,
    category: string | null
  ): Promise<SetModelCategoryResponse> {
    const api = this.getAPI();
    return await api.set_model_category(modelId, category);
  }

  /** Volumes, model placements and moves, as the backend reports them. */
  async listLibraryVolumes() {
    return await this.getAPI().list_library_volumes();
  }

  async registerLibraryVolume(path: string, label?: string | null, takeOver?: boolean) {
    return await this.getAPI().register_library_volume(path, label, takeOver);
  }

  async checkLibraryVolume(path: string) {
    return await this.getAPI().check_library_volume(path);
  }

  async unregisterLibraryVolume(volumeId: string) {
    return await this.getAPI().unregister_library_volume(volumeId);
  }

  /** `volumeId: 'primary'` moves the model's files to the primary volume. */
  async moveModelToVolume(modelId: string, volumeId: string) {
    return await this.getAPI().move_model_to_volume(modelId, volumeId);
  }

  async cancelModelMove(modelId: string) {
    return await this.getAPI().cancel_model_move(modelId);
  }

  /** Look whether an earlier change that did not finish is over, and release it then. */
  async checkUnfinishedChange(modelId: string) {
    return await this.getAPI().check_unfinished_change(modelId);
  }

  /** Asks first: only the `confirmation` of its reply makes it forget. */
  async forgetLibraryVolume(volumeId: string, confirmation?: string) {
    return await this.getAPI().forget_library_volume(volumeId, confirmation);
  }

  /** Settle whose records stay when a volume and the library went different ways. */
  async chooseLibraryVolumeRecords(volumeId: string, keep: 'volume' | 'library') {
    return await this.getAPI().choose_library_volume_records(volumeId, keep);
  }

  async findLibraryVolumes() {
    return await this.getAPI().find_library_volumes();
  }

  async openFoundLibraryVolume(foundId: string) {
    return await this.getAPI().open_found_library_volume(foundId);
  }

  async dismissFoundLibraryVolume(foundId: string, dismissed: boolean) {
    return await this.getAPI().dismiss_found_library_volume(foundId, dismissed);
  }
}

export const modelsAPI = new ModelsAPI();
