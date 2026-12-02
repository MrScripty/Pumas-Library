import { useEffect, useMemo, useState } from 'react';
import { RotateCcw, Save } from 'lucide-react';
import { ValidationError } from '../errors';
import { useRuntimeProfiles } from '../hooks/useRuntimeProfiles';
import {
  clearModelRuntimeRoute,
  saveModelRuntimeRoute,
} from './model-serve/runtimeRouteMutations';

export interface ModelRuntimeRouteEditorProps {
  modelId: string;
  modelName: string;
  primaryFile: string | null;
}

/**
 * The model's saved preset per engine (its runtime route). Running the model
 * is the run panel's job, reached from the library row.
 */
export function ModelRuntimeRouteEditor({ modelId }: ModelRuntimeRouteEditorProps) {
  const {
    profiles,
    routes,
    statuses,
    isLoading,
    error,
    refreshRuntimeProfiles,
  } = useRuntimeProfiles();
  const [profileId, setProfileId] = useState<string>('');
  const [autoLoad, setAutoLoad] = useState(true);
  const [isSaving, setIsSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  const selectedProfile = profiles.find((profile) => profile.profile_id === profileId) ?? null;
  const selectedRoute = useMemo(
    () =>
      selectedProfile
        ? routes.find(
            (route) => route.model_id === modelId && route.provider === selectedProfile.provider
          ) ?? null
        : null,
    [modelId, routes, selectedProfile]
  );
  const selectedStatus = statuses.find((status) => status.profile_id === profileId) ?? null;

  useEffect(() => {
    if (profileId && profiles.some((profile) => profile.profile_id === profileId)) {
      return;
    }

    const modelRoutes = routes.filter((route) => route.model_id === modelId);
    setProfileId(modelRoutes.length === 1 ? modelRoutes[0]?.profile_id ?? '' : '');
  }, [modelId, profileId, profiles, routes]);

  useEffect(() => {
    setAutoLoad(selectedRoute?.auto_load ?? true);
  }, [selectedRoute?.auto_load]);

  const handleSave = async () => {
    setIsSaving(true);
    setSaveError(null);
    try {
      if (!selectedProfile) {
        throw new ValidationError('Select a runtime profile before saving route', 'profileId');
      }
      await saveModelRuntimeRoute({
        provider: selectedProfile.provider,
        modelId,
        profileId: selectedProfile.profile_id,
        autoLoad,
      });
      await refreshRuntimeProfiles();
    } catch (caught) {
      setSaveError(caught instanceof Error ? caught.message : 'Failed to save runtime route');
    } finally {
      setIsSaving(false);
    }
  };

  const handleClear = async () => {
    setIsSaving(true);
    setSaveError(null);
    try {
      if (!selectedProfile) {
        throw new ValidationError('Select a runtime profile before clearing route', 'profileId');
      }
      if (!selectedRoute) {
        throw new ValidationError(
          'No runtime route is saved for this provider and model',
          'runtimeRoute'
        );
      }
      await clearModelRuntimeRoute(selectedProfile.provider, modelId);
      await refreshRuntimeProfiles();
    } catch (caught) {
      setSaveError(caught instanceof Error ? caught.message : 'Failed to clear runtime route');
    } finally {
      setIsSaving(false);
    }
  };

  return (
    <div className="space-y-4">
      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        <label className="space-y-1 text-xs text-[hsl(var(--text-muted))]">
          <span>Runtime Profile</span>
          <select
            value={profileId}
            onChange={(event) => setProfileId(event.target.value)}
            className="w-full px-2 py-1.5 rounded bg-[hsl(var(--surface-high))] border border-[hsl(var(--border-default))] text-[hsl(var(--text-primary))]"
          >
            <option value="">Select profile</option>
            {profiles.map((profile) => (
              <option key={profile.profile_id} value={profile.profile_id}>
                {profile.name}
              </option>
            ))}
          </select>
        </label>

        <label className="space-y-1 text-xs text-[hsl(var(--text-muted))]">
          <span>Auto Load</span>
          <div className="flex h-[34px] items-center gap-2">
            <input
              type="checkbox"
              checked={autoLoad}
              onChange={(event) => setAutoLoad(event.target.checked)}
            />
            <span className="text-[hsl(var(--text-secondary))]">
              Register and load when supported
            </span>
          </div>
        </label>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-3 gap-3 text-xs">
        <div>
          <div className="text-[hsl(var(--text-muted))]">Provider</div>
          <div className="mt-1 text-[hsl(var(--text-primary))]">
            {selectedProfile?.provider ?? 'default'}
          </div>
        </div>
        <div>
          <div className="text-[hsl(var(--text-muted))]">Mode</div>
          <div className="mt-1 text-[hsl(var(--text-primary))]">
            {selectedProfile?.provider_mode ?? 'default'}
          </div>
        </div>
        <div>
          <div className="text-[hsl(var(--text-muted))]">State</div>
          <div className="mt-1 text-[hsl(var(--text-primary))]">
            {selectedStatus?.state ?? (isLoading ? 'loading' : 'unknown')}
          </div>
        </div>
      </div>

      {(error || saveError) && (
        <div className="text-xs text-[hsl(var(--accent-error))]">{saveError ?? error}</div>
      )}

      <div className="flex justify-end gap-2">
        <button
          type="button"
          onClick={() => void handleClear()}
          disabled={isSaving || !selectedRoute}
          className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-md border border-[hsl(var(--border-default))] text-xs text-[hsl(var(--text-secondary))] hover:text-[hsl(var(--text-primary))] disabled:opacity-50"
        >
          <RotateCcw className="w-3.5 h-3.5" />
          Clear
        </button>
        <button
          type="button"
          onClick={() => void handleSave()}
          disabled={isSaving}
          className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-md bg-[hsl(var(--launcher-accent-primary))] text-xs text-white disabled:opacity-50"
        >
          <Save className="w-3.5 h-3.5" />
          {isSaving ? 'Saving' : 'Save'}
        </button>
      </div>
    </div>
  );
}
