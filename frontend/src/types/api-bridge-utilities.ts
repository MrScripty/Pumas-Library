import type { LibraryUpgradeConfirmation, LibraryUpgradeResult } from '../../../electron/src/library-upgrade-contract';
import type {
  LibraryVolumeOpenResult,
  ModelImportSelection,
  ReleaseSize,
  RemoteCatalogOutcome,
  RemoteProviderOutcome,
  RemoteProvidersOutcome,
  SetRemoteProviderParams,
  StaleInstanceReleaseConfirmation,
  StaleInstanceReleaseResult,
  ConnectorEnrollmentCodeOutcome,
} from '@pumas/desktop-contract';
import type {
  AccessGrantResponse,
  AccessPolicyResponse,
  AccessSettingsResponse,
  CheckAccessRequest,
  CheckAccessResponse,
  EndpointKeyResponse,
  NetworkEndpointResponse,
  SetAccessGrantRequest,
  SetAccessSettingsRequest,
  SetNetworkEndpointRequest,
  UseNetworkCertificateRequest,
  RequestSchedulerResponse,
  SetRequestSchedulerRequest,
} from './api-access';
import type {
  ClearUsageResponse,
  BudgetInput,
  BudgetsResponse,
  UsageReportQuery,
  UsageReportResponse,
  UsageSettings,
  UsageSettingsResponse,
} from './api-usage';
import type {
  ConnectorCommandResponse,
  ConnectorCloudModelsResponse,
  ConnectorVersionsResponse,
  GetConnectorStatusResponse,
  GetConnectorsResponse,
  GetPluginsResponse,
} from './api-plugins';
import type {
  CheckLauncherUpdatesResponse,
  LauncherVersionResponse,
} from './api-processes';
import type {
  CloseWindowResponse,
  LauncherRootSelectionResult,
  LauncherRootStartupState,
  OpenActiveInstallResponse,
  OpenPathResponse,
  OpenUrlResponse,
} from './api-window';

export type LauncherRootCommittedPresentation =
  | Exclude<LauncherRootStartupState['status'], 'initializing'>
  | 'bridge-unavailable';

export interface DesktopBridgeUtilityAPI {
  // ========================================
  // Size Calculation
  // ========================================
  calculate_release_size(tag: string): Promise<ReleaseSize>;

  // ========================================
  // Launcher Updates
  // ========================================
  get_launcher_version(): Promise<LauncherVersionResponse>;
  check_launcher_updates(forceRefresh?: boolean): Promise<CheckLauncherUpdatesResponse>;

  // ========================================
  // Utility
  // ========================================
  open_url(url: string): Promise<OpenUrlResponse>;
  open_path(path: string): Promise<OpenPathResponse>;
  get_launcher_root_state: () => Promise<LauncherRootStartupState>;
  get_launcher_root_bootstrap: () => LauncherRootStartupState;
  select_launcher_root: () => Promise<LauncherRootSelectionResult>;

  /** Restart to open a library volume by itself, or with `null` the selected library. */
  open_library_volume: (folder: string | null) => Promise<LibraryVolumeOpenResult>;
  upgrade_launcher_library: (confirmation: LibraryUpgradeConfirmation) => Promise<LibraryUpgradeResult>;
  /** Release the selected library's instance entry left by a Pumas process that is no longer running. */
  release_stale_launcher_instance: (
    confirmation: StaleInstanceReleaseConfirmation
  ) => Promise<StaleInstanceReleaseResult>;
  notify_launcher_root_presentation_committed: (
    presentation: LauncherRootCommittedPresentation
  ) => Promise<void>;
  onLauncherRootPresentationTimeout: (callback: () => void) => () => void;
  open_active_install(appId: string): Promise<OpenActiveInstallResponse>;
  close_window(): Promise<CloseWindowResponse>;

  // Model Import
  // ========================================
  /** Open native file picker for model import */
  open_model_import_dialog(): Promise<ModelImportSelection>;

  // ========================================
  // Plugin System
  // ========================================
  /** Get all registered plugins */
  get_plugins(): Promise<GetPluginsResponse>;
  /** Get the connector plugins' descriptors (ADR 0017) */
  get_connectors(): Promise<GetConnectorsResponse>;
  /** Each connector's status, or one connector's */
  get_connector_status(connectorId?: string): Promise<GetConnectorStatusResponse>;
  /** Install from one of the descriptor's `install_options` (`source`), or the default one; `version` picks a published release */
  install_connector(connectorId: string, version?: string, source?: string): Promise<ConnectorCommandResponse>;
  /** Go back to the install the current one replaced (`previous_install`) */
  restore_connector_install(connectorId: string): Promise<ConnectorCommandResponse>;
  /** What the default source offers now: its releases, or a download site's newest version (`offered`) */
  list_connector_versions(connectorId: string, forceRefresh?: boolean): Promise<ConnectorVersionsResponse>;
  /** The cloud models that can be shared through the connector, and what each provider needs first (ADR 0018) */
  list_connector_cloud_models(connectorId: string): Promise<ConnectorCloudModelsResponse>;
  /** What `start_connector_enrollment` would make of this text: the code, a whole command, or why neither */
  read_connector_enrollment_code(
    connectorId: string,
    inviteCode: string,
    server?: string,
  ): Promise<ConnectorEnrollmentCodeOutcome>;
  /** Enrol this box with the one-time code its network issues, or the whole command with it (and a server where allowed) */
  start_connector_enrollment(
    connectorId: string,
    inviteCode: string,
    server?: string,
  ): Promise<ConnectorCommandResponse>;
  cancel_connector_enrollment(connectorId: string): Promise<ConnectorCommandResponse>;
  /** Accept the privacy notice version the descriptor reports */
  accept_connector_notice(connectorId: string, version: string): Promise<ConnectorCommandResponse>;
  set_connector_sharing(
    connectorId: string,
    enabled: boolean,
    abort?: boolean,
  ): Promise<ConnectorCommandResponse>;
  set_connector_policy(policy: {
    connector_id: string;
    picked_models?: { model_id: string; alias?: string }[];
    picked_cloud_models?: { model_id: string; alias?: string }[];
    allowed_endpoints?: string[];
    allow_tools?: boolean;
    vouched_only?: boolean;
  }): Promise<ConnectorCommandResponse>;
  remove_connector_enrollment(connectorId: string): Promise<ConnectorCommandResponse>;
  /** Every cloud provider's settings and state (ADR 0018) */
  get_remote_providers(): Promise<RemoteProvidersOutcome>;
  /** The owner's changes to one provider, applied together or not at all */
  set_remote_provider(change: SetRemoteProviderParams): Promise<RemoteProviderOutcome>;
  /** An enabled provider's models with the prices that apply */
  get_remote_catalog(providerId: string): Promise<RemoteCatalogOutcome>;
  /** Read the provider's model list and prices now */
  refresh_remote_catalog(providerId: string): Promise<RemoteProviderOutcome>;

  // ========================================
  // Access policy (ADR 0018 section 6)
  // ========================================
  /** Who may use which model: principals, grants and endpoint keys (without their values) */
  get_access_policy(): Promise<AccessPolicyResponse>;
  /** Grant models to a principal, replacing its grant of the same models */
  set_access_grant(grant: SetAccessGrantRequest): Promise<AccessGrantResponse>;
  remove_access_grant(grantId: string): Promise<AccessGrantResponse>;
  /** Whether a principal may use a model, and why not */
  check_access(query: CheckAccessRequest): Promise<CheckAccessResponse>;
  set_access_settings(settings: SetAccessSettingsRequest): Promise<AccessSettingsResponse>;
  /** Make an endpoint key. Its value is only in this answer. */
  create_endpoint_key(label: string, user?: string): Promise<EndpointKeyResponse>;
  /** Give a key a new value, only in this answer. The old one stops working. */
  rotate_endpoint_key(keyId: string): Promise<EndpointKeyResponse>;
  revoke_endpoint_key(keyId: string): Promise<EndpointKeyResponse>;
  /** Network access to the model endpoint (ADR 0020). */
  get_network_endpoint(): Promise<NetworkEndpointResponse>;
  /** Without `settings`, the saved ones are used. */
  set_network_endpoint(change: SetNetworkEndpointRequest): Promise<NetworkEndpointResponse>;
  /** Replaces the certificate: clients must trust the new one. */
  create_network_certificate(): Promise<NetworkEndpointResponse>;
  use_network_certificate(certificate: UseNetworkCertificateRequest): Promise<NetworkEndpointResponse>;
  /** Loading models on demand: settings, queue and the models that ran (ADR 0021). */
  get_request_scheduler(): Promise<RequestSchedulerResponse>;
  /** Each field present replaces that setting. */
  set_request_scheduler(change: SetRequestSchedulerRequest): Promise<RequestSchedulerResponse>;
  /** Whether requests with an endpoint key may go first when they ask for it. */
  set_key_may_be_interactive(keyId: string, may: boolean): Promise<RequestSchedulerResponse>;
  /** Whether requests with an endpoint key may have models loaded. */
  set_key_may_load(keyId: string, mayLoad: boolean): Promise<RequestSchedulerResponse>;
  cancel_waiting_request(id: number): Promise<RequestSchedulerResponse>;
  /** Whether a model is never unloaded. */
  set_model_pinned(modelId: string, pinned: boolean): Promise<RequestSchedulerResponse>;
  end_model_lease(id: number): Promise<RequestSchedulerResponse>;
  /** Forget the settings a model was last started with on a profile. */
  forget_model_run(modelId: string, profileId: string): Promise<RequestSchedulerResponse>;

  // ========================================
  // Usage ledger (ADR 0018 section 7)
  // ========================================
  /** Requests and usage of a period, grouped and filtered */
  get_usage_report(query: UsageReportQuery): Promise<UsageReportResponse>;
  /** How long records are kept. Older ones are deleted at once. */
  set_usage_settings(settings: UsageSettings): Promise<UsageSettingsResponse>;
  /** Delete every record of a finished request */
  clear_usage_records(): Promise<ClearUsageResponse>;
  /** The budgets for cloud models, and what is left of each */
  get_budgets(): Promise<BudgetsResponse>;
  /** Make a budget, or change the one it names */
  set_budget(budget: BudgetInput): Promise<BudgetsResponse>;
  remove_budget(id: string): Promise<BudgetsResponse>;






}
