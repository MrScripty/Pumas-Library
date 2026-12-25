/**
 * Says once, on an install that used local Ollama, that Pumas no longer runs
 * it. The backend keeps whether it was dismissed; the details stay under
 * Library maintenance.
 */

import { useEffect, useState } from 'react';
import { Info } from 'lucide-react';
import type { LocalOllamaRemoval } from '@pumas/desktop-contract';
import { api, isAPIAvailable } from '../api/adapter';
import { getLogger } from '../utils/logger';

const logger = getLogger('LocalOllamaNotice');

export function LocalOllamaNotice({ onShowDetails }: { onShowDetails: () => void }) {
  const [removal, setRemoval] = useState<LocalOllamaRemoval | null>(null);

  useEffect(() => {
    if (!isAPIAvailable()) return undefined;
    let current = true;
    api.get_local_ollama_removal().then(
      (reply) => {
        if (current) setRemoval(reply.removal);
      },
      (error: unknown) => logger.error('Could not read the local Ollama removal', { error })
    );
    return () => {
      current = false;
    };
  }, []);

  if (!removal?.was_used || removal.acknowledged) return null;

  const dismiss = () => {
    setRemoval(null);
    // Not saved means it is said again at the next start.
    api.acknowledge_local_ollama_removal().catch((error: unknown) =>
      logger.error('Could not save that the notice was read', { error })
    );
  };

  return (
    <div
      role="status"
      aria-label="Local Ollama was removed"
      className="relative z-10 flex items-start gap-3 border-b border-[hsl(var(--launcher-border)/0.5)] px-4 py-2 text-xs"
    >
      <Info className="mt-0.5 h-4 w-4 flex-shrink-0" aria-hidden="true" />
      <span className="min-w-0 flex-1 break-words">{removal.reason}</span>
      <button
        type="button"
        className="btn quiet"
        onClick={() => {
          onShowDetails();
          dismiss();
        }}
      >
        Show details
      </button>
      <button type="button" className="btn quiet" onClick={dismiss}>
        Got it
      </button>
    </div>
  );
}
