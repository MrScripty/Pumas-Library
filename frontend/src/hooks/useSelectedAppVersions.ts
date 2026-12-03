import { useEffect, useMemo, useRef } from 'react';
import {
  getAppVersionState,
  isVersionSupportedAppId,
  LOADING_VERSION_STATE,
  type AppVersionState,
} from '../utils/appVersionState';
import {
  UNREAD_VERSIONS,
  useInstalledVersionsByAppId,
  type InstalledVersionsByAppId,
} from './useInstalledVersionsByAppId';
import {
  refreshRuntimeProviders,
  useRuntimeProviders,
  versionManagedAppIds,
} from './useRuntimeProviders';
import { useVersions, type UseVersionsResult } from './useVersions';

export interface UseSelectedAppVersionsResult {
  appVersions: AppVersionState;
  installationProgress: UseVersionsResult['installationProgress'];
  /** Installed versions of every app the backend version-manages. */
  installedVersionsByAppId: InstalledVersionsByAppId;
}

/**
 * Full version state for the selected app when the backend version-manages
 * it, plus installed-version lists for every version-managed app.
 */
export function useSelectedAppVersions(selectedAppId: string | null): UseSelectedAppVersionsResult {
  const { providers, error: providersError } = useRuntimeProviders();
  const managedAppIds = useMemo(() => versionManagedAppIds(providers), [providers]);
  const isSupported = isVersionSupportedAppId(selectedAppId, managedAppIds);

  const selectedVersions = useVersions({
    appId: isSupported && selectedAppId ? selectedAppId : undefined,
    enabled: isSupported,
    trackAvailableVersions: isSupported,
  });
  const installedVersionsByAppId = useInstalledVersionsByAppId(
    managedAppIds,
    selectedAppId,
    isSupported ? selectedVersions.installedVersions : null
  );

  // A provider's offer can follow what is installed (Torch's device modes
  // follow its installed builds), so an install or removal re-asks for it.
  const previousInstalled = useRef<InstalledVersionsByAppId>({});
  useEffect(() => {
    const before = previousInstalled.current;
    previousInstalled.current = installedVersionsByAppId;
    const changed = Object.entries(installedVersionsByAppId).some(([appId, versions]) => {
      const earlier = before[appId];
      return (
        earlier !== undefined &&
        earlier !== UNREAD_VERSIONS &&
        versions !== UNREAD_VERSIONS &&
        earlier.join('\n') !== versions.join('\n')
      );
    });
    if (changed) {
      void refreshRuntimeProviders();
    }
  }, [installedVersionsByAppId]);

  // Until the backend has said which apps it version-manages, read as loading
  // rather than unsupported; a failed lookup falls back to unsupported.
  const appVersions =
    providers === null && providersError === null && selectedAppId !== null
      ? LOADING_VERSION_STATE
      : getAppVersionState(selectedAppId, isSupported, selectedVersions);

  return {
    appVersions,
    installationProgress: appVersions.installationProgress,
    installedVersionsByAppId,
  };
}
