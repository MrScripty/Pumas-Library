import type { RuntimeProviderId } from '../../types/api-runtime-profiles';

/** The one main view the calm shell shows. Presentation state only. */
export type CalmView =
  | { kind: 'library' }
  | { kind: 'maintenance' }
  | { kind: 'discover' }
  | { kind: 'sharing' }
  | { kind: 'cloud' }
  | { kind: 'access' }
  | { kind: 'requests' }
  | { kind: 'usage' }
  | { kind: 'engine'; provider: RuntimeProviderId };

/** The rail place a view belongs to: library maintenance is a page of the library. */
export function placeOf(view: CalmView): CalmView['kind'] {
  return view.kind === 'maintenance' ? 'library' : view.kind;
}

/** Library filter: everything, running, downloading, or one model kind. */
export type LibraryFilter = 'all' | 'running' | 'downloads' | { kind: string };

/** What an engine needs before it can run a model: a version, or a preset. */
export type EngineSetupNeed = 'install' | 'preset';
