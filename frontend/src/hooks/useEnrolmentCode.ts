import { useEffect, useState } from 'react';
import type { ConnectorEnrollmentCodeOutcome } from '@pumas/desktop-contract';
import { getElectronAPI } from '../api/adapter';
import { getLogger } from '../utils/logger';

const logger = getLogger('useEnrolmentCode');

/**
 * What the backend reads in the text entered as an enrolment code: why it is
 * not one, or which server its command names. `null` until it answered for
 * this very text. Nothing is sent to the network, and no code is logged.
 */
export function useEnrolmentCode(connectorId: string, text: string, server: string): ConnectorEnrollmentCodeOutcome | null {
  const [read, setRead] = useState<{ of: string; outcome: ConnectorEnrollmentCodeOutcome } | null>(null);
  const of = JSON.stringify([connectorId, text, server]);

  useEffect(() => {
    if (!text) return undefined;
    let current = true;
    const ask = async () => {
      const outcome = await getElectronAPI()?.read_connector_enrollment_code(connectorId, text, server || undefined);
      if (current && outcome) setRead({ of, outcome });
    };
    // The backend reads it again when it starts to enrol.
    ask().catch(() => logger.warn('read_connector_enrollment_code failed'));
    return () => {
      current = false;
    };
  }, [connectorId, text, server, of]);

  return text && read?.of === of ? read.outcome : null;
}
