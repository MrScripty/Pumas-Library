import type { Ref } from 'react';
import type { InstalledRuntimeVersionsState } from '../../../hooks/useInstalledRuntimeVersions';
import { runtimeProviderManagementModes } from '../../../hooks/useRuntimeProviders';
import type {
  RuntimeDeviceMode,
  RuntimeManagementMode,
  RuntimeProviderInfo,
  RuntimeProviderMode,
} from '../../../types/api-runtime-profiles';
import { PresetOptionsFields } from './RuntimeProfilePresetOptions';
import { presetParallelRequests } from './RuntimeProfileSettingsDraft';
import {
  deviceModeLabel,
  modeLabel,
  type RuntimeProfileDraft,
  type RuntimeProfileDraftUpdater,
} from './RuntimeProfileSettingsShared';

type RuntimeProfileSettingsFieldsProps = {
  draft: RuntimeProfileDraft;
  installedVersions: InstalledRuntimeVersionsState;
  isExistingProfile: boolean;
  isManagedProfile: boolean;
  onUpdateDraft: RuntimeProfileDraftUpdater;
  providerInfo: RuntimeProviderInfo;
  nameInputRef?: Ref<HTMLInputElement> | undefined;
};

// The backend's offered modes, plus the draft's own value when a saved
// profile predates the offer, so the select never misreports it.
function withCurrent<Mode extends string>(offered: readonly Mode[], current: Mode): Mode[] {
  return offered.includes(current) ? [...offered] : [...offered, current];
}

function getDeviceModes(
  draft: RuntimeProfileDraft,
  providerInfo: RuntimeProviderInfo
): RuntimeDeviceMode[] {
  return withCurrent(providerInfo.device_modes, draft.device_mode);
}

function getManagementModes(
  draft: RuntimeProfileDraft,
  providerInfo: RuntimeProviderInfo
): RuntimeManagementMode[] {
  return withCurrent(runtimeProviderManagementModes(providerInfo), draft.management_mode);
}

function getProviderModes(
  draft: RuntimeProfileDraft,
  providerInfo: RuntimeProviderInfo
): RuntimeProviderMode[] {
  return withCurrent(providerInfo.provider_modes, draft.provider_mode);
}

export function RuntimeProfileSettingsFields({
  draft,
  installedVersions,
  isExistingProfile,
  isManagedProfile,
  onUpdateDraft,
  providerInfo,
  nameInputRef,
}: RuntimeProfileSettingsFieldsProps) {
  const deviceModes = getDeviceModes(draft, providerInfo);
  const managementModes = getManagementModes(draft, providerInfo);
  const providerModes = getProviderModes(draft, providerInfo);
  const showsDeviceId =
    draft.device_mode === 'gpu' || draft.device_mode === 'specific_device';
  const showsGpuLayers =
    draft.provider === 'llama_cpp' &&
    (draft.device_mode === 'gpu' ||
      draft.device_mode === 'hybrid' ||
      draft.device_mode === 'specific_device');

  return (
    <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>Name</span>
        <input
          ref={nameInputRef}
          value={draft.name}
          onChange={(event) => onUpdateDraft('name', event.target.value)}
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
        />
      </label>
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>Profile ID</span>
        <input
          value={draft.profile_id}
          onChange={(event) => onUpdateDraft('profile_id', event.target.value)}
          disabled={isExistingProfile}
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))] disabled:opacity-70"
        />
        {isExistingProfile && (
          <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">
            Saved profile IDs cannot be renamed. Change the name field or create a new profile.
          </span>
        )}
      </label>
      <div className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>Runtime</span>
        <div className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary)/0.55)] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]">
          {providerInfo.display_name}
        </div>
      </div>
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>Mode</span>
        <select
          value={draft.provider_mode}
          onChange={(event) =>
            onUpdateDraft('provider_mode', event.target.value as RuntimeProviderMode)
          }
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
        >
          {providerModes.map((mode) => (
            <option key={mode} value={mode}>
              {modeLabel(providerInfo, mode)}
            </option>
          ))}
        </select>
      </label>
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>Management</span>
        <select
          value={draft.management_mode}
          onChange={(event) =>
            onUpdateDraft('management_mode', event.target.value as RuntimeManagementMode)
          }
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
        >
          {managementModes.map((mode) => (
            <option key={mode} value={mode}>
              {mode === 'managed' ? 'Managed' : 'External'}
            </option>
          ))}
        </select>
      </label>
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>Device</span>
        <select
          value={draft.device_mode}
          onChange={(event) =>
            onUpdateDraft('device_mode', event.target.value as RuntimeDeviceMode)
          }
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
        >
          {deviceModes.map((mode) => (
            <option key={mode} value={mode}>
              {deviceModeLabel(mode)}
            </option>
          ))}
        </select>
        {providerInfo.default_device_mode == null && (
          <span className="block">{providerInfo.default_device_mode_reason}</span>
        )}
      </label>
      {isManagedProfile && (
        <RuntimeVersionField
          draft={draft}
          installedVersions={installedVersions}
          onUpdateDraft={onUpdateDraft}
          providerName={providerInfo.display_name}
        />
      )}
      <EndpointFields draft={draft} isManagedProfile={isManagedProfile} onUpdateDraft={onUpdateDraft} />
      {showsDeviceId && <DeviceIdField draft={draft} onUpdateDraft={onUpdateDraft} />}
      {showsGpuLayers && <GpuLayersField draft={draft} onUpdateDraft={onUpdateDraft} />}
      {showsGpuLayers && <CpuMoeLayersField draft={draft} onUpdateDraft={onUpdateDraft} />}
      {showsGpuLayers && <FitSettingsFields draft={draft} onUpdateDraft={onUpdateDraft} />}
      <ParallelRequestsField draft={draft} onUpdateDraft={onUpdateDraft} providerInfo={providerInfo} />
      <PresetOptionsFields draft={draft} onUpdateDraft={onUpdateDraft} providerInfo={providerInfo} />
      <label className="flex items-center gap-2 text-xs text-[hsl(var(--launcher-text-muted))]">
        <input
          type="checkbox"
          checked={draft.enabled}
          onChange={(event) => onUpdateDraft('enabled', event.target.checked)}
        />
        <span>Enabled</span>
      </label>
    </div>
  );
}

type DraftFieldProps = {
  draft: RuntimeProfileDraft;
  onUpdateDraft: RuntimeProfileDraftUpdater;
};

function EndpointFields({
  draft,
  isManagedProfile,
  onUpdateDraft,
}: DraftFieldProps & { isManagedProfile: boolean }) {
  return (
    <>
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))] md:col-span-2">
        <span>{isManagedProfile ? 'Managed endpoint override' : 'External endpoint URL'}</span>
        <input
          value={draft.endpoint_url}
          onChange={(event) => onUpdateDraft('endpoint_url', event.target.value)}
          placeholder={isManagedProfile ? 'Auto from process port' : 'http://127.0.0.1:11434'}
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
        />
        <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">
          {isManagedProfile
            ? 'Leave blank unless this managed process must bind a specific host URL.'
            : 'Required for external profiles that Pumas does not launch.'}
        </span>
      </label>
      <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
        <span>{isManagedProfile ? 'Managed process port' : 'Endpoint port'}</span>
        <input
          type="number"
          min={1}
          max={65535}
          value={draft.port}
          onChange={(event) => onUpdateDraft('port', event.target.value)}
          placeholder={isManagedProfile ? 'Auto' : undefined}
          className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
        />
        {isManagedProfile && (
          <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">
            Leave blank for a unique auto-assigned port. Do not reuse 11434 unless replacing the
            default Ollama profile.
          </span>
        )}
      </label>
    </>
  );
}

function RuntimeVersionField({
  draft,
  installedVersions,
  onUpdateDraft,
  providerName,
}: DraftFieldProps & { installedVersions: InstalledRuntimeVersionsState; providerName: string }) {
  const { versions, isLoading, error } = installedVersions;
  const pinnedVersion = draft.runtime_version;
  // Keep a saved pin visible even when that version is no longer installed;
  // the backend refuses launching or saving it and says why.
  const pinIsMissing = pinnedVersion !== '' && !isLoading && !versions.includes(pinnedVersion);
  const options = pinIsMissing ? [...versions, pinnedVersion] : versions;

  let hint = 'New launches use this version. A running instance keeps the version it started with.';
  if (error) {
    hint = `Installed versions unavailable: ${error}`;
  } else if (pinIsMissing) {
    hint = `${pinnedVersion} is not installed. Install it or choose another version.`;
  } else if (!isLoading && versions.length === 0) {
    hint = `No ${providerName} versions are installed.`;
  }

  return (
    <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
      <span>Runtime version</span>
      <select
        value={pinnedVersion}
        onChange={(event) => onUpdateDraft('runtime_version', event.target.value)}
        className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
      >
        <option value="">Follow active version</option>
        {options.map((version) => (
          <option key={version} value={version}>
            {version === pinnedVersion && pinIsMissing ? `${version} (not installed)` : version}
          </option>
        ))}
      </select>
      <span
        className={`block ${
          error || pinIsMissing
            ? 'text-[hsl(var(--accent-warning))]'
            : 'text-[hsl(var(--launcher-text-muted)/0.75)]'
        }`}
      >
        {hint}
      </span>
    </label>
  );
}

function DeviceIdField({ draft, onUpdateDraft }: DraftFieldProps) {
  return (
    <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
      <span>Device ID</span>
      <input
        value={draft.device_id}
        onChange={(event) => onUpdateDraft('device_id', event.target.value)}
        className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
      />
    </label>
  );
}

function CpuMoeLayersField({ draft, onUpdateDraft }: DraftFieldProps) {
  return (
    <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
      <span>MoE Expert Layers in System Memory</span>
      <input
        type="number"
        min={0}
        value={draft.cpu_moe_layers}
        onChange={(event) => onUpdateDraft('cpu_moe_layers', event.target.value)}
        className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
      />
      <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">
        Empty: Pumas chooses at launch from free GPU memory.
      </span>
    </label>
  );
}

const FIT_FIELDS = [
  {
    key: 'fit_target_mib',
    label: 'GPU Memory Margin (MiB)',
    min: 0,
    help: "Kept free on the GPU (llama.cpp --fit-target). Empty: the llama.cpp build's default.",
  },
  {
    key: 'fit_min_context',
    label: 'Minimum Fitted Context',
    min: 1,
    help: "Context reserved when none is requested (llama.cpp --fit-ctx). Empty or 0: the llama.cpp build's default.",
  },
  {
    key: 'ubatch_size',
    label: 'Physical Batch',
    min: 1,
    help: "Batch llama.cpp reserves compute buffers for (--ubatch-size). Empty or 0: the llama.cpp build's default.",
  },
] as const;

function FitSettingsFields({ draft, onUpdateDraft }: DraftFieldProps) {
  return (
    <>
      <p className="col-span-full text-xs text-[hsl(var(--launcher-text-muted)/0.75)]">
        These apply only when Pumas places the experts of a mixture-of-experts model: one visible GPU,
        GPU Layers empty or -1, and no tensor split. A value already in the launch arguments wins.
      </p>
      {FIT_FIELDS.map((field) => (
        <label key={field.key} className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
          <span>{field.label}</span>
          <input
            type="number"
            min={field.min}
            value={draft[field.key]}
            onChange={(event) => onUpdateDraft(field.key, event.target.value)}
            className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
          />
          <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">{field.help}</span>
        </label>
      ))}
    </>
  );
}

/** Shown only where the backend offers the setting, with its own description. */
function ParallelRequestsField({
  draft,
  onUpdateDraft,
  providerInfo,
}: DraftFieldProps & { providerInfo: RuntimeProviderInfo }) {
  const offer = presetParallelRequests(draft, providerInfo);
  if (!offer) {
    return null;
  }
  return (
    <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
      <span>Requests at Once</span>
      <input
        type="number"
        min={1}
        max={offer.maximum ?? undefined}
        placeholder={offer.default_slots != null ? String(offer.default_slots) : 'Pumas chooses'}
        value={draft.parallel_requests}
        onChange={(event) => onUpdateDraft('parallel_requests', event.target.value)}
        className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
      />
      <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">{offer.description}</span>
    </label>
  );
}

function GpuLayersField({ draft, onUpdateDraft }: DraftFieldProps) {
  return (
    <label className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
      <span>GPU Layers</span>
      <input
        type="number"
        value={draft.gpu_layers}
        onChange={(event) => onUpdateDraft('gpu_layers', event.target.value)}
        className="w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]"
      />
      <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">
        Use -1 for all layers.
      </span>
    </label>
  );
}
