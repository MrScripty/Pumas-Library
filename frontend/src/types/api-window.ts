import type { OperationStatusOutcome } from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';

// ============================================================================
// Utility Types
// ============================================================================

export type OpenPathResponse = OperationStatusOutcome;

export type OpenActiveInstallResponse = OperationStatusOutcome;

export interface OpenUrlResponse extends BaseResponse {
  // Empty body on success
}

export interface CloseWindowResponse extends BaseResponse {
  // Empty body on success
}

// Launcher-root results are declared once in electron/contracts and generated.
export type {
  LauncherRootSelectionAction,
  LauncherRootSelectionResult,
  LauncherRootStartupState,
} from '@pumas/desktop-contract';

// ============================================================================
