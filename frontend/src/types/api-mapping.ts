import type { BaseResponse } from './api-common';
import type {
  LinkExclusionsResponse as DesktopLinkExclusionsResponse,
  MigrationDryRunReport,
  MigrationExecutionReport,
  MigrationReportArtifact,
} from '@pumas/desktop-contract';

// ============================================================================

/**
 * Sandbox type enumeration
 */
export type SandboxType = 'flatpak' | 'snap' | 'docker' | 'appimage' | 'none' | 'unknown';

/**
 * Sandbox environment info response
 */
export interface SandboxInfoResponse extends BaseResponse {
  is_sandboxed: boolean;
  sandbox_type: SandboxType;
  limitations: string[];
}

/**
 * Link exclusions response, declared by the backend and generated.
 */
export type LinkExclusionsResponse = DesktopLinkExclusionsResponse;

// Migration reports are declared once by the backend and generated; preload
// decodes every reply against that declaration.
export type {
  MigrationDryRunItem,
  MigrationDryRunReport,
  MigrationExecutionItem,
  MigrationExecutionReport,
  MigrationReportArtifact,
} from '@pumas/desktop-contract';

/**
 * Generate migration dry-run report response
 */
export interface GenerateModelMigrationDryRunReportResponse extends BaseResponse {
  report: MigrationDryRunReport;
}

/**
 * Execute migration response
 */
export interface ExecuteModelMigrationResponse extends BaseResponse {
  report: MigrationExecutionReport;
}

/**
 * List migration report artifacts response
 */
export interface ListModelMigrationReportsResponse extends BaseResponse {
  reports: MigrationReportArtifact[];
}

/**
 * Delete one migration report artifact pair response
 */
export interface DeleteModelMigrationReportResponse extends BaseResponse {
  removed: boolean;
}

/**
 * Prune migration report history response
 */
export interface PruneModelMigrationReportsResponse extends BaseResponse {
  removed: number;
  kept: number;
}
