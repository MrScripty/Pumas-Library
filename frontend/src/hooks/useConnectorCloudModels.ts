import { useCallback, useEffect, useRef, useState } from 'react';
import type { ConnectorCloudModelsOutcome } from '@pumas/desktop-contract';
import { getElectronAPI } from '../api/adapter';
import { getLogger } from '../utils/logger';

const logger = getLogger('useConnectorCloudModels');
const NO_BACKEND = 'Cloud models need the desktop app’s backend.';
const NO_REASON = 'The backend refused without giving a reason.';

export interface ConnectorCloudModels {
  /** `null` until the first answer. */
  cloud: ConnectorCloudModelsOutcome | null;
  error: string | null;
  reload: () => void;
  /** Accepts the notice of one provider. Resolves to the reason for refusing, or `null`. */
  accept: (providerId: string, version: string) => Promise<string | null>;
}

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/**
 * The cloud models that can be shared through a connector (ADR 0018 section
 * 6), and what their providers need first. The backend decides both. It is
 * asked again when `version` or a provider changes.
 */
export function useConnectorCloudModels(connectorId: string, version: string): ConnectorCloudModels {
  const [cloud, setCloud] = useState<ConnectorCloudModelsOutcome | null>(null);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef(0);

  const read = useCallback(async () => {
    const call = ++latest.current;
    const api = getElectronAPI();
    let refused: string | null = NO_BACKEND;
    if (api?.list_connector_cloud_models) {
      try {
        const answer = await api.list_connector_cloud_models(connectorId);
        if (call !== latest.current) return;
        refused = answer.success ? null : answer.reason ?? NO_REASON;
        if (answer.success) setCloud(answer);
      } catch (cause) {
        if (call !== latest.current) return;
        logger.warn('list_connector_cloud_models failed', { error: cause });
        refused = message(cause, 'The cloud models could not be loaded.');
      }
    }
    setError(refused);
  }, [connectorId]);
  const reload = useCallback(() => void read(), [read]);

  useEffect(() => {
    void read();
    return () => {
      latest.current += 1;
    };
  }, [read, version]);

  useEffect(() => getElectronAPI()?.onRemoteProviderUpdate(reload, reload), [reload]);

  const accept = useCallback(async (providerId: string, accepted: string) => {
    const api = getElectronAPI();
    if (!api) return NO_BACKEND;
    try {
      const answer = await api.set_remote_provider({
        provider_id: providerId,
        accept_sharing_notice: { connector_id: connectorId, version: accepted },
      });
      return answer.success ? null : answer.reason ?? NO_REASON;
    } catch (cause) {
      return message(cause, 'The request did not reach the backend.');
    } finally {
      void read();
    }
  }, [connectorId, read]);

  return { cloud, error, reload, accept };
}
