import { useCallback, useEffect, useState } from 'react';
import type { ConnectorOffer } from '@pumas/desktop-contract';
import { getElectronAPI } from '../api/adapter';
import { getLogger } from '../utils/logger';

const logger = getLogger('useConnectorOffer');

export interface ConnectorOfferState {
  /** What the connector's download site offers now; `null` until it answered, or when it has none. */
  offer: ConnectorOffer | null;
  /** Why the site could not be asked. */
  error: string | null;
  check: () => void;
}

/**
 * What a connector's download site offers, asked when the page of an
 * installed connector opens, when its program changes, and when the user
 * asks. The backend says whether it is the program that is installed.
 */
export function useConnectorOffer(connectorId: string, installed: string | null): ConnectorOfferState {
  const [offer, setOffer] = useState<ConnectorOffer | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [asked, setAsked] = useState(0);

  useEffect(() => {
    if (!installed) return undefined;
    let current = true;
    const ask = async () => {
      const outcome = await getElectronAPI()?.list_connector_versions(connectorId);
      if (!current || !outcome) return;
      setOffer('offered' in outcome ? outcome.offered ?? null : null);
      setError(outcome.success ? null : outcome.reason ?? 'The backend gave no reason.');
    };
    ask().catch((failure: unknown) => {
      logger.warn('list_connector_versions failed', { failure });
      if (current) setError('The request did not reach the backend.');
    });
    return () => {
      current = false;
    };
  }, [connectorId, installed, asked]);

  const check = useCallback(() => setAsked((count) => count + 1), []);
  return { offer, error, check };
}
