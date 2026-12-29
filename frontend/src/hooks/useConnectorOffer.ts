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
  asking: boolean;
  check: () => void;
}

/**
 * What a connector's download site offers, asked when the page of an
 * installed connector opens, when its program changes, when the network
 * says something about updates, and when the user asks. The backend says
 * whether it is the program that is installed.
 */
export function useConnectorOffer(connectorId: string, installed: string | null, updateNotice: string | null): ConnectorOfferState {
  // An answer is about the program it was asked for.
  const [answer, setAnswer] = useState<{ installed: string; offer: ConnectorOffer | null; error: string | null } | null>(null);
  const [asking, setAsking] = useState(false);
  const [asked, setAsked] = useState(0);

  useEffect(() => {
    if (!installed) return undefined;
    let current = true;
    const ask = async () => {
      setAsking(true);
      const outcome = await getElectronAPI()?.list_connector_versions(connectorId);
      if (!current || !outcome) return;
      setAnswer({
        installed,
        offer: 'offered' in outcome ? outcome.offered ?? null : null,
        error: outcome.success ? null : outcome.reason ?? 'The backend gave no reason.',
      });
    };
    ask()
      .catch((failure: unknown) => {
        logger.warn('list_connector_versions failed', { failure });
        if (current) setAnswer({ installed, offer: null, error: 'The request did not reach the backend.' });
      })
      .finally(() => {
        if (current) setAsking(false);
      });
    return () => {
      current = false;
    };
  }, [connectorId, installed, updateNotice, asked]);

  const check = useCallback(() => setAsked((count) => count + 1), []);
  const known = answer?.installed === installed ? answer : null;
  return { offer: known?.offer ?? null, error: known?.error ?? null, asking, check };
}
