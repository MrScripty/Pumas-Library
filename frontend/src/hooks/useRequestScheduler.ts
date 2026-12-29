import type { RequestSchedulerResponse, RequestSchedulerState } from '../types/api-access';
import { useBackendState, type Api, type BackendState } from './useBackendState';

/** The queue is watched while its page is open. */
const REFRESH_MS = 1_000;
const read = (api: Api) => api.get_request_scheduler();

interface RequestScheduler extends Omit<BackendState<RequestSchedulerResponse>, 'answer'> {
  /** `null` until the first answer. */
  scheduler: RequestSchedulerState | null;
}

/** Loading models on demand and the queue for it (ADR 0021). */
export function useRequestScheduler(): RequestScheduler {
  const { answer, ...state } = useBackendState(read, REFRESH_MS);
  return { scheduler: answer?.scheduler ?? null, ...state };
}
