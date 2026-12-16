import { useEffect, useMemo, useRef, useState } from 'react';
import { Plus, RefreshCw, Server } from 'lucide-react';
import { getElectronAPI } from '../../../api/adapter';
import { useInstalledRuntimeVersions } from '../../../hooks/useInstalledRuntimeVersions';
import { useRuntimeProfiles } from '../../../hooks/useRuntimeProfiles';
import { findRuntimeProvider, useRuntimeProviders } from '../../../hooks/useRuntimeProviders';
import type {
  RuntimeProviderId,
  RuntimeProviderInfo,
} from '../../../types/api-runtime-profiles';
import {
  draftToProfile,
  newProfileDraft,
  profileToDraft,
} from './RuntimeProfileSettingsDraft';
import {
  RuntimeProfileEditor,
  RuntimeProfileList,
  type RuntimeProfileDraft,
} from './RuntimeProfileSettingsEditor';

type NewPresetRequestProps = {
  /**
   * Opens the editor on a new preset with the provider's declared defaults
   * and focuses it, once for each distinct value.
   */
  newPresetRequest?: number | null;
  /** Called with the saved preset's id after a save made for the request. */
  onPresetSaved?: (profileId: string) => void;
  /** Offered as Cancel in the editor while the request is open. */
  onCancelNewPreset?: () => void;
};

type RuntimeProfileSettingsSectionProps = NewPresetRequestProps & {
  provider: RuntimeProviderId;
};

/**
 * Runtime profiles of one provider. The provider's modes and runtime app come
 * from the backend registry, so the editor waits for it rather than guessing.
 */
export function RuntimeProfileSettingsSection({ provider, ...request }: RuntimeProfileSettingsSectionProps) {
  const { providers, isLoading, error, refresh } = useRuntimeProviders();
  const providerInfo = findRuntimeProvider(providers, provider);

  if (providerInfo) {
    return <RuntimeProfileSettingsBody providerInfo={providerInfo} {...request} />;
  }

  const waiting = providers === null && (isLoading || error === null);
  return (
    <section className="w-full space-y-3">
      <div className="text-xs uppercase tracking-wider text-[hsl(var(--launcher-text-muted))] flex items-center gap-2">
        <Server className="w-3.5 h-3.5" />
        <span>Runtime Profiles</span>
      </div>
      {waiting ? (
        <div className="text-xs text-[hsl(var(--launcher-text-muted))]">
          Loading runtime provider details...
        </div>
      ) : (
        <div className="flex items-center gap-2 text-xs text-[hsl(var(--accent-error))]">
          <span>
            {error
              ? `Runtime provider details unavailable: ${error}`
              : `${provider} is not a runtime provider of this backend.`}
          </span>
          <button
            type="button"
            onClick={() => void refresh()}
            className="p-1.5 rounded-md border border-[hsl(var(--launcher-border)/0.35)] text-[hsl(var(--launcher-text-muted))] hover:text-[hsl(var(--launcher-text-primary))]"
            aria-label="Retry loading runtime provider details"
          >
            <RefreshCw className="w-3.5 h-3.5" />
          </button>
        </div>
      )}
    </section>
  );
}

function RuntimeProfileSettingsBody({
  providerInfo,
  newPresetRequest = null,
  onPresetSaved,
  onCancelNewPreset,
}: NewPresetRequestProps & { providerInfo: RuntimeProviderInfo }) {
  const { provider } = providerInfo;
  const {
    profiles,
    statuses,
    isLoading,
    error,
    refreshRuntimeProfiles,
  } = useRuntimeProfiles();
  const installedVersions = useInstalledRuntimeVersions(
    providerInfo.version_managed ? providerInfo.app_id : null
  );
  const [selectedProfileId, setSelectedProfileId] = useState<string | null>(null);
  const [draft, setDraft] = useState<RuntimeProfileDraft>(() => newProfileDraft(providerInfo));
  const [isCreatingProfile, setIsCreatingProfile] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [isRuntimeActionRunning, setIsRuntimeActionRunning] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const nameInputRef = useRef<HTMLInputElement | null>(null);
  const handledRequestRef = useRef<number | null>(null);
  const focusNameRef = useRef(false);

  const providerProfiles = useMemo(
    () => profiles.filter((profile) => profile.provider === provider),
    [profiles, provider]
  );
  const providerStatuses = useMemo(
    () =>
      statuses.filter((status) =>
        providerProfiles.some((profile) => profile.profile_id === status.profile_id)
      ),
    [providerProfiles, statuses]
  );
  const selectedProfile = useMemo(
    () => providerProfiles.find((profile) => profile.profile_id === selectedProfileId) ?? null,
    [providerProfiles, selectedProfileId]
  );
  const selectedStatus = useMemo(
    () => providerStatuses.find((status) => status.profile_id === selectedProfileId) ?? null,
    [providerStatuses, selectedProfileId]
  );

  useEffect(() => {
    if (isCreatingProfile) {
      return;
    }
    if (!selectedProfileId && providerProfiles.length > 0) {
      setSelectedProfileId(providerProfiles[0]?.profile_id ?? null);
      return;
    }
    if (selectedProfileId && !providerProfiles.some((profile) => profile.profile_id === selectedProfileId)) {
      setSelectedProfileId(providerProfiles[0]?.profile_id ?? null);
      setDraft(newProfileDraft(providerInfo));
    }
  }, [isCreatingProfile, providerInfo, providerProfiles, selectedProfileId]);

  useEffect(() => {
    if (isCreatingProfile) {
      setDraft((current) =>
        current.provider === provider
          ? current
          : {
              ...newProfileDraft(providerInfo),
              name: current.name,
              profile_id: current.profile_id,
            }
      );
    }
  }, [isCreatingProfile, provider, providerInfo]);

  useEffect(() => {
    if (!isCreatingProfile && selectedProfile) {
      setDraft(profileToDraft(selectedProfile));
    }
  }, [isCreatingProfile, selectedProfile]);

  // A new-preset request opens a fresh draft and puts the cursor in its name.
  useEffect(() => {
    if (newPresetRequest === null || handledRequestRef.current === newPresetRequest) {
      return;
    }
    handledRequestRef.current = newPresetRequest;
    setIsCreatingProfile(true);
    setSelectedProfileId(null);
    setDraft(newProfileDraft(providerInfo));
    setSaveError(null);
    focusNameRef.current = true;
  }, [newPresetRequest, providerInfo]);
  // Once the new draft is rendered, so its whole name is selected.
  useEffect(() => {
    if (!focusNameRef.current) {
      return;
    }
    focusNameRef.current = false;
    nameInputRef.current?.focus({ preventScroll: true });
    nameInputRef.current?.select();
  }, [draft]);

  const updateDraft = <Key extends keyof RuntimeProfileDraft>(
    key: Key,
    value: RuntimeProfileDraft[Key]
  ) => {
    setDraft((current) => {
      const next = { ...current, [key]: value };
      next.provider = provider;
      if (!providerInfo.provider_modes.includes(next.provider_mode)) {
        next.provider_mode = providerInfo.provider_modes[0] ?? next.provider_mode;
      }
      if (key === 'device_mode') {
        if (value !== 'gpu' && value !== 'specific_device') {
          next.device_id = '';
        }
        if (provider !== 'llama_cpp' || value === 'auto' || value === 'cpu') {
          next.gpu_layers = '';
        } else if ((value === 'gpu' || value === 'specific_device') && !next.gpu_layers.trim()) {
          next.gpu_layers = '-1';
        }
      }
      if (key === 'management_mode' && value === 'managed') {
        next.endpoint_url = '';
        next.port = '';
      }
      if (key === 'management_mode' && value === 'external') {
        next.runtime_version = '';
      }
      return next;
    });
  };

  const handleNewProfile = () => {
    const nextDraft = newProfileDraft(providerInfo);
    setIsCreatingProfile(true);
    setSelectedProfileId(null);
    setDraft(nextDraft);
    setSaveError(null);
  };

  const handleSelectProfile = (profileId: string) => {
    setIsCreatingProfile(false);
    setSelectedProfileId(profileId);
    setSaveError(null);
  };

  const handleSave = async () => {
    const electronAPI = getElectronAPI();
    if (!electronAPI?.upsert_runtime_profile) {
      return;
    }

    setIsSaving(true);
    setSaveError(null);
    try {
      const profile = draftToProfile(draft, providerInfo);
      const response = await electronAPI.upsert_runtime_profile(profile);
      if (!response.success) {
        setSaveError(response.error ?? 'Failed to save runtime profile');
        return;
      }
      setIsCreatingProfile(false);
      setSelectedProfileId(profile.profile_id);
      await refreshRuntimeProfiles();
      if (newPresetRequest !== null) {
        onPresetSaved?.(profile.profile_id);
      }
    } catch (caught) {
      setSaveError(caught instanceof Error ? caught.message : 'Failed to save runtime profile');
    } finally {
      setIsSaving(false);
    }
  };

  const handleDelete = async () => {
    const electronAPI = getElectronAPI();
    if (!electronAPI?.delete_runtime_profile || !selectedProfileId) {
      return;
    }

    setIsSaving(true);
    setSaveError(null);
    try {
      const response = await electronAPI.delete_runtime_profile(selectedProfileId);
      if (!response.success) {
        setSaveError(response.error ?? 'Failed to delete runtime profile');
        return;
      }
      setIsCreatingProfile(false);
      setSelectedProfileId(null);
      setDraft(newProfileDraft(providerInfo));
      await refreshRuntimeProfiles();
    } catch (caught) {
      setSaveError(caught instanceof Error ? caught.message : 'Failed to delete runtime profile');
    } finally {
      setIsSaving(false);
    }
  };

  const handleLaunchRuntime = async () => {
    const electronAPI = getElectronAPI();
    if (!electronAPI?.launch_runtime_profile || !selectedProfileId) {
      return;
    }

    setIsRuntimeActionRunning(true);
    setSaveError(null);
    try {
      const response = await electronAPI.launch_runtime_profile(selectedProfileId);
      if (!response.success) {
        setSaveError(response.error ?? 'Failed to start runtime profile');
        return;
      }
      await refreshRuntimeProfiles();
    } catch (caught) {
      setSaveError(caught instanceof Error ? caught.message : 'Failed to start runtime profile');
    } finally {
      setIsRuntimeActionRunning(false);
    }
  };

  const handleStopRuntime = async () => {
    const electronAPI = getElectronAPI();
    if (!electronAPI?.stop_runtime_profile || !selectedProfileId) {
      return;
    }

    setIsRuntimeActionRunning(true);
    setSaveError(null);
    try {
      const response = await electronAPI.stop_runtime_profile(selectedProfileId);
      if (!response.success) {
        setSaveError('Failed to stop runtime profile');
        return;
      }
      await refreshRuntimeProfiles();
    } catch (caught) {
      setSaveError(caught instanceof Error ? caught.message : 'Failed to stop runtime profile');
    } finally {
      setIsRuntimeActionRunning(false);
    }
  };

  return (
    <section className="w-full space-y-3">
      <div className="flex items-center justify-between gap-3">
        <div className="text-xs uppercase tracking-wider text-[hsl(var(--launcher-text-muted))] flex items-center gap-2">
          <Server className="w-3.5 h-3.5" />
          <span>Runtime Profiles</span>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => {
              void refreshRuntimeProfiles();
              void installedVersions.refresh();
            }}
            className="p-1.5 rounded-md border border-[hsl(var(--launcher-border)/0.35)] text-[hsl(var(--launcher-text-muted))] hover:text-[hsl(var(--launcher-text-primary))]"
            aria-label="Refresh runtime profiles"
          >
            <RefreshCw className="w-3.5 h-3.5" />
          </button>
          <button
            type="button"
            onClick={handleNewProfile}
            className="p-1.5 rounded-md border border-[hsl(var(--launcher-border)/0.35)] text-[hsl(var(--launcher-text-muted))] hover:text-[hsl(var(--launcher-text-primary))]"
            aria-label="New runtime profile"
          >
            <Plus className="w-3.5 h-3.5" />
          </button>
        </div>
      </div>

      <div className="grid grid-cols-1 xl:grid-cols-[minmax(180px,240px)_1fr] gap-3">
        <RuntimeProfileList
          providerInfo={providerInfo}
          profiles={providerProfiles}
          statuses={providerStatuses}
          selectedProfileId={selectedProfileId}
          isLoading={isLoading}
          onSelectProfile={handleSelectProfile}
        />
        <RuntimeProfileEditor
          draft={draft}
          installedVersions={installedVersions}
          providerInfo={providerInfo}
          selectedProfileId={selectedProfileId}
          selectedStatus={selectedStatus}
          isSaving={isSaving || isRuntimeActionRunning}
          error={error}
          saveError={saveError}
          onDelete={() => void handleDelete()}
          onLaunch={() => void handleLaunchRuntime()}
          onSave={() => void handleSave()}
          onStop={() => void handleStopRuntime()}
          onUpdateDraft={updateDraft}
          nameInputRef={nameInputRef}
          onCancel={newPresetRequest !== null ? onCancelNewPreset : undefined}
        />
      </div>
    </section>
  );
}
