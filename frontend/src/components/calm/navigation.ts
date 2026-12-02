import type { RuntimeProviderId } from '../../types/api-runtime-profiles';

/** The one main view the calm shell shows. Presentation state only. */
export type CalmView =
  | { kind: 'library' }
  | { kind: 'discover' }
  | { kind: 'engine'; provider: RuntimeProviderId };

/** Library filter chips: everything, running, downloading, or one model kind. */
export type LibraryFilter = 'all' | 'running' | 'downloads' | { kind: string };
