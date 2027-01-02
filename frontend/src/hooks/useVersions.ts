/**
 * useVersions Hook (Refactored)
 *
 * Lightweight orchestrator for version management.
 * Reduced from 728 lines by extracting:
 * - Type definitions → types/versions.ts
 * - Network status monitoring → utils/networkStatusMonitor.ts
 * - Version fetching logic → hooks/useVersionFetching.ts
 * - Installation management → hooks/useInstallationManager.ts
 */

import { useEffect } from 'react';
import { isAPIAvailable } from '../api/adapter';
import { useVersionFetching } from './useVersionFetching';
import { useInstallationManager } from './useInstallationManager';
import { findRuntimeInstall, useRuntimeInstalls } from './useRuntimeInstalls';
import type {
  VersionRelease,
  VersionStatus,
  VersionInfo,
  InstallationProgress,
  InstallNetworkStatus,
  CacheStatus,
  ListingRefreshFailure,
} from '../types/versions';

export interface UseVersionsResult {
  // State
  installedVersions: string[];
  activeVersion: string | null;
  availableVersions: VersionRelease[];
  versionStatus: VersionStatus | null;
  isLoading: boolean;
  error: string | null;
  /** True when GitHub API rate limit was hit */
  isRateLimited: boolean;
  /** Seconds until rate limit resets (if known) */
  rateLimitRetryAfter: number | null;
  /** Why the listed versions are the cached ones, when refreshing them failed */
  listingRefreshFailure: ListingRefreshFailure | null;
  /** Why no versions could be listed */
  listingError: string | null;
  installingTag: string | null;
  installationProgress: InstallationProgress | null;
  defaultVersion: string | null;
  installNetworkStatus: InstallNetworkStatus;
  cacheStatus: CacheStatus;

  // Actions
  switchVersion: (tag: string) => Promise<boolean>;
  installVersion: (tag: string, previewId?: string) => Promise<boolean>;
  cancelInstallation: () => Promise<boolean>;
  removeVersion: (tag: string) => Promise<boolean>;
  getVersionInfo: (tag: string) => Promise<VersionInfo | null>;
  refreshAll: (forceRefresh?: boolean) => Promise<void>;
  refreshAvailableVersions: (forceRefresh?: boolean) => Promise<void>;
  openPath: (path: string) => Promise<boolean>;
  openActiveInstall: () => Promise<boolean>;
  setDefaultVersion: (tag: string | null) => Promise<void>;
}

export interface UseVersionsOptions {
  appId?: string;
  enabled?: boolean;
  trackAvailableVersions?: boolean;
}

export function useVersions({
  appId,
  enabled = true,
  trackAvailableVersions = true,
}: UseVersionsOptions = {}): UseVersionsResult {
  const resolvedAppId = appId ?? '';
  const isEnabled = enabled && resolvedAppId !== '';
  // Version fetching hook
  const {
    installedVersions,
    activeVersion,
    availableVersions,
    versionStatus,
    defaultVersion,
    cacheStatus,
    isLoading,
    error,
    isRateLimited,
    rateLimitRetryAfter,
    listingRefreshFailure,
    listingError,
    fetchInstalledVersions,
    fetchActiveVersion,
    fetchVersionStatus,
    refreshAll,
    fetchAvailableVersions,
    setDefaultVersion,
  } = useVersionFetching({
    appId: resolvedAppId,
    enabled: isEnabled,
    trackAvailableVersions,
  });

  // The backend's install of this app, if one runs, wherever it was started.
  const { installs: runtimeInstalls } = useRuntimeInstalls();
  const activeInstall = findRuntimeInstall(runtimeInstalls, isEnabled ? resolvedAppId : null);

  // Installation management hook
  const {
    installingTag: installManagerTag,
    installationProgress,
    installNetworkStatus,
    switchVersion,
    installVersion,
    cancelInstallation,
    removeVersion,
    getVersionInfo,
    openPath,
    openActiveInstall,
  } = useInstallationManager({
    appId: resolvedAppId,
    enabled: isEnabled,
    availableVersions,
    activeInstall,
    onRefreshVersions: async () => {
      await Promise.all([
        fetchInstalledVersions(),
        fetchActiveVersion(),
        fetchVersionStatus(),
        // The backend compares the listing with the installed versions
        // (`newerThanInstalled`), so the listing is read again, from its
        // cache, after they change.
        ...(trackAvailableVersions
          ? [
              fetchAvailableVersions(false).catch(() => {
                // fetchAvailableVersions records its own failures.
              }),
            ]
          : []),
      ]);
    },
  });

  // Initial load
  useEffect(() => {
    let waitTimeout: NodeJS.Timeout | null = null;

    const waitForApi = () => {
      if (!isEnabled) {
        return;
      }
      if (isAPIAvailable()) {
        void refreshAll();
        return;
      }
      waitTimeout = setTimeout(waitForApi, 100);
    };

    waitForApi();

    return () => {
      if (waitTimeout) clearTimeout(waitTimeout);
    };
  }, [isEnabled, refreshAll, resolvedAppId, trackAvailableVersions]);

  return {
    // State
    installedVersions,
    activeVersion,
    availableVersions,
    versionStatus,
    isLoading,
    error,
    isRateLimited,
    rateLimitRetryAfter,
    listingRefreshFailure,
    listingError,
    installingTag: installManagerTag,
    installationProgress,
    defaultVersion,
    installNetworkStatus,
    cacheStatus,

    // Actions
    switchVersion,
    installVersion,
    cancelInstallation,
    removeVersion,
    getVersionInfo,
    refreshAll,
    refreshAvailableVersions: fetchAvailableVersions,
    openPath,
    openActiveInstall,
    setDefaultVersion,
  };
}

// Re-export types for convenience
export type {
  VersionRelease,
  VersionStatus,
  VersionInfo,
  InstallationProgress,
  InstallNetworkStatus,
  CacheStatus,
} from '../types/versions';
