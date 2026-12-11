/**
 * Version Management Type Definitions
 *
 * Shared types for version management, installation, and status.
 * Extracted from hooks/useVersions.ts
 */

export interface VersionRelease {
  tagName: string;
  name: string;
  publishedAt: string;
  prerelease: boolean;
  body?: string;
  htmlUrl?: string;
  totalSize?: number | null;
  archiveSize?: number | null;
  dependenciesSize?: number | null;
  installing?: boolean;
  /** Why the backend cannot install this build on this host; null when it can. */
  unavailableReason?: string | null;
  /**
   * Whether the backend can install this build, for builds it checks before an
   * install (ONNX Runtime CUDA builds); null for every other build.
   */
  installAvailability?: 'checking' | 'available' | 'unavailable' | 'unknown' | null;
  /**
   * Whether the version manager offers this release, as the backend decides
   * over the listing: `offered`; `prerelease`, offered when the user asks for
   * pre-releases; or `superseded` by a newer patch. Absent only for an
   * installed version the listing does not carry.
   */
  offer?: import('@pumas/desktop-contract').ReleaseOffer;
  /**
   * Whether this is the newest stable release that installs here, as the
   * backend decides over the listing.
   */
  latestStable?: boolean;
  /**
   * Set on the latest stable release when it is newer than every installed
   * version, as the backend compares them.
   */
  newerThanInstalled?: boolean;
}

export type VersionStatus = import('@pumas/desktop-contract').VersionStatusOutcome['status'];

export type VersionInfo = import('@pumas/desktop-contract').VersionInfoOutcome['info'];

export interface InstallationProgress {
  tag: string;
  started_at: string;
  stage: 'resolving' | 'download' | 'extract' | 'venv' | 'dependencies' | 'setup';
  stage_progress: number;
  overall_progress: number;
  current_item: string | null;
  download_source_url?: string | null;
  download_active?: boolean;
  download_measurement_available?: boolean | null;
  download_speed: number | null;
  eta_seconds: number | null;
  total_size: number | null;
  downloaded_bytes: number;
  dependency_count: number | null;
  completed_dependencies: number;
  completed_items: Array<{
    name: string;
    type: string;
    size: number | null;
    completed_at: string;
  }>;
  error: string | null;
  completed_at?: string;
  success?: boolean;
  log_path?: string | null;
}

export type InstallNetworkStatus = 'idle' | 'downloading' | 'stalled' | 'failed';

export type CacheStatus = import('@pumas/desktop-contract').GithubCacheStatusOutcome;

/** Why the version list shown is the cached one: refreshing it failed. */
export interface ListingRefreshFailure {
  reason: string;
  /** When the cached list was fetched (RFC 3339), if known. */
  cachedAt: string | null;
}
