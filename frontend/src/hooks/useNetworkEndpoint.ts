import type { NetworkEndpointResponse, NetworkEndpointStatus } from '../types/api-access';
import { useBackendState, type Api, type BackendState } from './useBackendState';

/** As often as the backend looks at the computer's networks itself. */
const REFRESH_MS = 10_000;
const read = (api: Api) => api.get_network_endpoint();

interface NetworkEndpointState extends Omit<BackendState<NetworkEndpointResponse>, 'answer'> {
  /** `null` until the first answer. */
  status: NetworkEndpointStatus | null;
}

/** Network access to the models (ADR 0020). */
export function useNetworkEndpoint(): NetworkEndpointState {
  const { answer, ...state } = useBackendState(read, REFRESH_MS);
  return { status: answer?.status ?? null, ...state };
}
