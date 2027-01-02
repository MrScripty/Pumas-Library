import type {
  ConnectorCloudModelsOutcome,
  ConnectorCommandOutcome,
  ConnectorsOutcome,
  ConnectorStatus,
  ConnectorStatusOutcome,
  ConnectorVersionsOutcome,
  PluginConfig,
  PluginsOutcome,
} from '@pumas/desktop-contract';
import type { BaseResponse } from './api-common';

// ============================================================================
// Plugin Types
// ============================================================================

/**
 * Plugin configuration from backend
 */
/**
 * Plugin configuration from backend
 */
export type PluginConfigResponse = PluginConfig;

// Declared by the backend (`get_plugins`) and generated.
export type GetPluginsResponse = PluginsOutcome;

// Declared by the backend (`get_connectors`, ADR 0017) and generated.
export type GetConnectorsResponse = ConnectorsOutcome;

// Connector supervisor (ADR 0017), declared by the backend and generated.
export type GetConnectorStatusResponse = ConnectorStatusOutcome;
export type ConnectorCommandResponse = ConnectorCommandOutcome;
export type ConnectorVersionsResponse = ConnectorVersionsOutcome;
export type ConnectorCloudModelsResponse = ConnectorCloudModelsOutcome;
/** One `/events/connector-updates` event's data. */
export type ConnectorUpdateEvent = ConnectorStatus;

export interface GetPluginResponse extends BaseResponse {
  plugin?: PluginConfigResponse;
}

export interface PluginEndpointResponse extends BaseResponse {
  data?: unknown;
}

export interface PluginHealthResponse extends BaseResponse {
  healthy: boolean;
}

export interface AppStatusResponse extends BaseResponse {
  running: boolean;
  pid?: number;
  port?: number;
  uptime_secs?: number;
}
