import type { BaseResponse } from './api-common';
import type { AvailableVersionsOutcome, CancelInstallationOutcome, CheckVersionDependenciesOutcome, DismissRuntimeInstallFailureOutcome, GetReleaseDependenciesOutcome, GithubCacheStatusOutcome, InstallationProgressOutcome, InstalledVersionsOutcome, InstallVersionDependenciesOutcome, InstallVersionOutcome, RemoveVersionOutcome, RepairVersionOutcome, RuntimeInstallsOutcome, SelectedVersionOutcome, SetDefaultVersionOutcome, SwitchVersionOutcome, ValidateInstallationsOutcome, VersionInfoOutcome, VersionRepairOutcome, VersionStatusOutcome } from '@pumas/desktop-contract';
export type { VersionReleaseAsset, VersionReleaseInfo } from '@pumas/desktop-contract';

// ============================================================================
// Version Management Types
// ============================================================================

export type GetAvailableVersionsResponse = AvailableVersionsOutcome;

export type GetInstalledVersionsResponse = InstalledVersionsOutcome;

export type GetActiveVersionResponse = SelectedVersionOutcome;

export type VersionActionResponse = InstallVersionOutcome;

export type RemoveVersionResponse = RemoveVersionOutcome;

export type VersionRepairResponse = VersionRepairOutcome;

export type RepairVersionResponse = RepairVersionOutcome;

export type RuntimeInstallsResponse = RuntimeInstallsOutcome;

export type DismissRuntimeInstallFailureResponse = DismissRuntimeInstallFailureOutcome;

export type SwitchVersionResponse = SwitchVersionOutcome;

export type ValidateInstallationsResponse = ValidateInstallationsOutcome;

export type GetVersionInfoResponse = VersionInfoOutcome;

export type GetDefaultVersionResponse = SelectedVersionOutcome;

export type SetDefaultVersionResponse = SetDefaultVersionOutcome;

export type VersionStatusResponse = VersionStatusOutcome;

export type CheckVersionDependenciesResponse = CheckVersionDependenciesOutcome;

export type GetReleaseDependenciesResponse = GetReleaseDependenciesOutcome;

export type InstallVersionDependenciesResponse = InstallVersionDependenciesOutcome;

// ============================================================================
// Installation & Progress Types
// ============================================================================

export type InstallationProgressResponse = InstallationProgressOutcome;

export type CancelInstallationResponse = CancelInstallationOutcome;

// ============================================================================
// Cache & Background Fetch Types
// ============================================================================

export type CacheStatusResponse = GithubCacheStatusOutcome;

export interface BackgroundFetchCompletedResponse extends BaseResponse {
  completed: boolean;
}

export interface ResetBackgroundFetchFlagResponse extends BaseResponse {
  // Empty body on success
}
