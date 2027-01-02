import { Cloud } from 'lucide-react';

/** Marks a model that does not run on this machine, wherever models are listed. */
export function RemoteBadge({ provider }: { provider: string }) {
  return (
    <span className="remote-badge" data-testid="remote-badge">
      <Cloud className="i xs" aria-hidden="true" />
      <span className="sr">Runs at </span>
      {provider}
    </span>
  );
}
