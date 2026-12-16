import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { ServingStatusSnapshot } from '../types/api-serving';
import type { ModelServeErrorCode } from '../types/api-serving';
import type { RouterProfileSyncStatus } from '../types/api-serving';
import type { RuntimeProviderId } from '../types/api-runtime-profiles';
import { decodeRouterProfileSyncStatus } from '@pumas/desktop-contract';
import { getLogger } from '../utils/logger';

const logger = getLogger('useServingStatus');
const SERVING_STATUS_SUBSCRIPTION_UNAVAILABLE =
  'Serving status push subscription unavailable';
const SERVING_STATUS_OBSERVATION_INVALID = 'Serving status response was malformed';

export type ServingControlStatus = Pick<
  ServingStatusSnapshot['served_models'][number],
  'model_id' | 'model_alias' | 'provider' | 'profile_id' | 'load_state'
> & {
  context_size?: number | null;
  last_error?: { code: ModelServeErrorCode } | null;
};

export type ServingControlObservation =
  | { kind: 'known'; rows: ServingControlStatus[] }
  | { kind: 'unavailable'; message: string };

// Keyed by the generated provider union, so a provider the backend adds fails
// type checking here instead of making every snapshot that serves it unreadable.
const PROVIDER_IDS: Record<RuntimeProviderId, true> = {
  ollama: true,
  llama_cpp: true,
  onnx_runtime: true,
  torch: true,
  trellis_cpp: true,
  sd_cpp: true,
  strata: true,
  basalt: true,
};
const PROVIDERS = new Set<string>(Object.keys(PROVIDER_IDS));
const LOAD_STATES = new Set(['requested', 'loading', 'loaded', 'unloading', 'unloaded', 'failed']);
const ERROR_CODES = new Set<ModelServeErrorCode>([
  'invalid_request',
  'model_not_found',
  'model_not_executable',
  'profile_not_found',
  'profile_stopped',
  'unsupported_provider',
  'unsupported_placement',
  'device_unavailable',
  'insufficient_memory',
  'provider_load_failed',
  'missing_runtime',
  'invalid_format',
  'endpoint_unavailable',
  'duplicate_model_alias',
  'ambiguous_model_routing',
  'unknown',
]);

function readControlObservation(value: unknown): ServingControlStatus[] | null {
  if (!value || typeof value !== 'object') return null;
  const snapshot = value as Record<string, unknown>;
  if (
    snapshot['schema_version'] !== 1 ||
    typeof snapshot['cursor'] !== 'string' ||
    !Array.isArray(snapshot['served_models'])
  ) {
    return null;
  }
  const rows: ServingControlStatus[] = [];
  for (const valueRow of snapshot['served_models']) {
    if (!valueRow || typeof valueRow !== 'object') return null;
    const row = valueRow as Record<string, unknown>;
    if (
      typeof row['model_id'] !== 'string' || !row['model_id'] ||
      typeof row['profile_id'] !== 'string' || !row['profile_id'] ||
      typeof row['provider'] !== 'string' || !PROVIDERS.has(row['provider']) ||
      typeof row['load_state'] !== 'string' || !LOAD_STATES.has(row['load_state']) ||
      !(
        row['model_alias'] === undefined ||
        row['model_alias'] === null ||
        typeof row['model_alias'] === 'string'
      )
    ) return null;
    let lastError: ServingControlStatus['last_error'];
    let contextSize: ServingControlStatus['context_size'];
    if (Object.hasOwn(row, 'context_size')) {
      if (row['context_size'] === null) {
        contextSize = null;
      } else {
        if (
          typeof row['context_size'] !== 'number' ||
          !Number.isInteger(row['context_size']) ||
          row['context_size'] <= 0 ||
          row['context_size'] > 0xffff_ffff
        ) return null;
        contextSize = row['context_size'];
      }
    }
    if (Object.hasOwn(row, 'last_error')) {
      if (row['last_error'] === null) {
        lastError = null;
      } else {
        if (!row['last_error'] || typeof row['last_error'] !== 'object') return null;
        const code = (row['last_error'] as Record<string, unknown>)['code'];
        if (typeof code !== 'string' || !ERROR_CODES.has(code as ModelServeErrorCode)) return null;
        lastError = { code: code as ModelServeErrorCode };
      }
    }
    rows.push({
      model_id: row['model_id'],
      ...(row['model_alias'] !== undefined ? { model_alias: row['model_alias'] } : {}),
      provider: row['provider'],
      profile_id: row['profile_id'],
      load_state: row['load_state'],
      ...(Object.hasOwn(row, 'context_size') ? { context_size: contextSize } : {}),
      ...(Object.hasOwn(row, 'last_error') ? { last_error: lastError } : {}),
    } as ServingControlStatus);
  }
  return rows;
}

function readRouterProfiles(value: unknown): RouterProfileSyncStatus[] | null {
  if (value === undefined) return [];
  if (!Array.isArray(value)) return null;
  const profiles: RouterProfileSyncStatus[] = [];
  const profileIds = new Set<string>();
  for (const entry of value) {
    const decoded = decodeRouterProfileSyncStatus(entry);
    if (decoded.status !== 'valid' || profileIds.has(decoded.value.profile_id)) return null;
    profileIds.add(decoded.value.profile_id);
    profiles.push(decoded.value);
  }
  return profiles;
}

export function useServingStatus() {
  const [snapshot, setSnapshot] = useState<ServingStatusSnapshot | null>(null);
  const [readError, setReadError] = useState<string | null>(null);
  const [subscriptionError, setSubscriptionError] = useState<string | null>(null);
  const [controlRows, setControlRows] = useState<ServingControlStatus[] | null>(null);
  const [routerProfiles, setRouterProfiles] = useState<RouterProfileSyncStatus[]>([]);
  const refreshSequenceRef = useRef(0);
  const cursorRef = useRef<string | null>(null);
  const subscriptionFailedRef = useRef(false);

  const refreshServingStatus = useCallback(async () => {
    const electronAPI = getElectronAPI();
    if (!electronAPI?.get_serving_status) {
      return;
    }

    const currentSequence = ++refreshSequenceRef.current;
    try {
      const response = await electronAPI.get_serving_status();
      if (currentSequence !== refreshSequenceRef.current) {
        return;
      }
      const responseWire = response as unknown as Record<string, unknown>;
      if (responseWire['success'] === true) {
        const admittedRows = readControlObservation(response.snapshot);
        const snapshotWire = responseWire['snapshot'];
        const admittedRouterProfiles = readRouterProfiles(
          snapshotWire && typeof snapshotWire === 'object'
            ? (snapshotWire as Record<string, unknown>)['router_profiles']
            : undefined
        );
        if (!admittedRows || !admittedRouterProfiles) {
          setReadError(SERVING_STATUS_OBSERVATION_INVALID);
          setControlRows(null);
          return;
        }
        cursorRef.current = response.snapshot.cursor;
        setSnapshot(response.snapshot);
        setControlRows(admittedRows);
        setRouterProfiles(admittedRouterProfiles);
        setReadError(null);
      } else {
        setReadError(response.error ?? 'Failed to load serving status');
        setControlRows(null);
      }
    } catch (caught) {
      if (currentSequence !== refreshSequenceRef.current) {
        return;
      }
      const message = caught instanceof Error ? caught.message : 'Failed to load serving status';
      logger.error('Failed to refresh serving status', { error: message });
      setReadError(message);
      setControlRows(null);
    }
  }, []);

  useEffect(() => {
    void refreshServingStatus();
    return () => {
      refreshSequenceRef.current += 1;
    };
  }, [refreshServingStatus]);

  useEffect(() => {
    const electronAPI = getElectronAPI();
    if (!electronAPI?.onServingStatusUpdate) {
      setSubscriptionError(SERVING_STATUS_SUBSCRIPTION_UNAVAILABLE);
      return undefined;
    }

    let isSubscribed = true;
    const unsubscribe = electronAPI.onServingStatusUpdate(
      (feed) => {
        if (!isSubscribed) {
          return;
        }
        if (subscriptionFailedRef.current) {
          subscriptionFailedRef.current = false;
          setSubscriptionError(null);
          setControlRows(null);
          void refreshServingStatus();
          return;
        }
        setSubscriptionError(null);
        cursorRef.current = feed.cursor;
        if (feed.snapshot_required || feed.stale_cursor || feed.events.length > 0) {
          void refreshServingStatus();
        }
      },
      (message) => {
        if (!isSubscribed) {
          return;
        }
        logger.error('Serving status push subscription failed', { error: message });
        subscriptionFailedRef.current = true;
        refreshSequenceRef.current += 1;
        setControlRows(null);
        setSubscriptionError(message);
      }
    );

    return () => {
      isSubscribed = false;
      unsubscribe();
    };
  }, [refreshServingStatus]);

  const error = readError ?? subscriptionError;
  const controlObservation: ServingControlObservation =
    error || !controlRows
      ? { kind: 'unavailable', message: error ?? 'Serving status is loading' }
      : { kind: 'known', rows: controlRows };

  return {
    snapshot,
    servedModels: snapshot?.served_models ?? [],
    endpoint: snapshot?.endpoint ?? null,
    cursor: snapshot?.cursor ?? null,
    error,
    controlObservation,
    routerProfiles,
    refreshServingStatus,
  };
}
