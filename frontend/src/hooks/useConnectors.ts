import { useCallback, useEffect, useRef, useState } from 'react';
import type { ConnectorDescriptor, ConnectorStatus } from '@pumas/desktop-contract';
import { getElectronAPI } from '../api/adapter';
import type { ConnectorCommandResponse } from '../types/api-plugins';
import { getLogger } from '../utils/logger';

const logger = getLogger('useConnectors');

/** The bridge calls a connector view makes; every rule behind them is the backend's. */
export type ConnectorCommand = (
  api: NonNullable<ReturnType<typeof getElectronAPI>>,
) => Promise<ConnectorCommandResponse>;

export interface ConnectorsState {
  /** `null` until the first `get_connectors` answer. */
  descriptors: readonly ConnectorDescriptor[] | null;
  /** The latest status per connector, from the RPC snapshot or the update stream. */
  statuses: ReadonlyMap<string, ConnectorStatus>;
  loadError: string | null;
  /** The backend's reason for the last refused command, per connector. */
  refusals: ReadonlyMap<string, string>;
  busy: ReadonlySet<string>;
  run: (connectorId: string, command: ConnectorCommand) => Promise<boolean>;
  refresh: () => Promise<void>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * Connector descriptors and status (ADR 0017), kept live from
 * `/events/connector-updates`. A stream loss reloads the snapshot. This hook
 * holds backend answers only; it decides nothing.
 */
export function useConnectors(): ConnectorsState {
  const [descriptors, setDescriptors] = useState<readonly ConnectorDescriptor[] | null>(null);
  const [statuses, setStatuses] = useState<ReadonlyMap<string, ConnectorStatus>>(new Map());
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refusals, setRefusals] = useState<ReadonlyMap<string, string>>(new Map());
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());
  const mounted = useRef(true);
  // Connectors a streamed update reached while a snapshot was in flight.
  const streamedSinceSnapshot = useRef(new Set<string>());

  const putStatus = useCallback((status: ConnectorStatus) => {
    streamedSinceSnapshot.current.add(status.connector_id);
    setStatuses((current) => new Map(current).set(status.connector_id, status));
  }, []);

  const refresh = useCallback(async () => {
    const api = getElectronAPI();
    if (!api?.get_connectors) {
      setLoadError('Sharing needs the desktop app’s backend.');
      setDescriptors([]);
      return;
    }
    streamedSinceSnapshot.current = new Set();
    try {
      const outcome = await api.get_connectors();
      if (!mounted.current) return;
      setDescriptors(outcome.connectors);
      const streamed = streamedSinceSnapshot.current;
      // A streamed status newer than this snapshot is kept.
      setStatuses((current) => new Map(
        outcome.connectors.flatMap((descriptor) => {
          const kept = streamed.has(descriptor.id) ? current.get(descriptor.id) : undefined;
          const next = kept ?? descriptor.status;
          return next ? [[descriptor.id, next] as const] : [];
        }),
      ));
      setLoadError(null);
    } catch (error) {
      if (!mounted.current) return;
      logger.warn('get_connectors failed', { error });
      setLoadError(message(error, 'Connectors could not be loaded.'));
      setDescriptors((current) => current ?? []);
    }
  }, []);

  useEffect(() => {
    mounted.current = true;
    void refresh();
    const api = getElectronAPI();
    const unsubscribe = api?.onConnectorUpdate(
      (status) => putStatus(status),
      (reason) => {
        logger.warn('Connector update not delivered; reloading', { reason });
        void refresh();
      },
    );
    return () => {
      mounted.current = false;
      unsubscribe?.();
    };
  }, [putStatus, refresh]);

  const run = useCallback(async (connectorId: string, command: ConnectorCommand) => {
    const api = getElectronAPI();
    if (!api) {
      setRefusals((current) => new Map(current).set(connectorId, 'Sharing needs the desktop app’s backend.'));
      return false;
    }
    setBusy((current) => new Set(current).add(connectorId));
    let refusal: string | null = null;
    try {
      const outcome = await command(api);
      if (outcome.status) putStatus(outcome.status);
      if (!outcome.success) refusal = outcome.reason ?? 'The backend refused without giving a reason.';
    } catch (error) {
      refusal = message(error, 'The request did not reach the backend.');
    } finally {
      if (mounted.current) {
        setBusy((current) => {
          const next = new Set(current);
          next.delete(connectorId);
          return next;
        });
        setRefusals((current) => {
          const next = new Map(current);
          if (refusal) next.set(connectorId, refusal);
          else next.delete(connectorId);
          return next;
        });
      }
    }
    return refusal === null;
  }, [putStatus]);

  return { descriptors, statuses, loadError, refusals, busy, run, refresh };
}
