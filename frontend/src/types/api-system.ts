import type { DiskSpaceResponse as DesktopDiskSpaceResponse } from '@pumas/desktop-contract';
import type {
  StatusResponse as DesktopStatusResponse,
  StatusTelemetrySnapshot as DesktopStatusTelemetrySnapshot,
  SystemResources as DesktopSystemResources,
  StatusTelemetryUpdateNotification as DesktopStatusTelemetryUpdateNotification,
} from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';

// ============================================================================
// System & Status Types
// ============================================================================

// Declared by the backend (`get_disk_space`) and generated.
export type DiskSpaceResponse = DesktopDiskSpaceResponse;

// The backend's status and resource types, generated from its declaration.
export type StatusResponse = DesktopStatusResponse;
export type SystemResources = DesktopSystemResources;

export interface SystemResourcesResponse extends BaseResponse {
  resources: SystemResources;
}

// Declared once by the backend (`/events/status-telemetry-updates`) and generated.
export type StatusTelemetrySnapshot = DesktopStatusTelemetrySnapshot;
export type StatusTelemetryUpdateNotification = DesktopStatusTelemetryUpdateNotification;
