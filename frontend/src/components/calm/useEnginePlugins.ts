import { useEffect, useState } from 'react';
import { getElectronAPI } from '../../api/adapter';
import { getLogger } from '../../utils/logger';
import { decodePluginInfo, type EnginePluginInfo } from './engines';

const logger = getLogger('useEnginePlugins');
const EMPTY = new Map<string, EnginePluginInfo>();

/**
 * Engine names and descriptions from the plugin manifests the backend loads.
 * Read once per mount; manifests do not change while the app runs. A failed
 * read leaves names at their app ids rather than inventing labels.
 */
export function useEnginePlugins(): ReadonlyMap<string, EnginePluginInfo> {
  const [plugins, setPlugins] = useState<ReadonlyMap<string, EnginePluginInfo>>(EMPTY);

  useEffect(() => {
    const api = getElectronAPI();
    if (!api?.get_plugins) {
      return undefined;
    }
    let current = true;
    api
      .get_plugins()
      .then((response) => {
        if (current) {
          setPlugins(decodePluginInfo(response));
        }
      })
      .catch((error: unknown) => {
        logger.warn('Plugin manifests unavailable', {
          error: error instanceof Error ? error.message : String(error),
        });
      });
    return () => {
      current = false;
    };
  }, []);

  return plugins;
}
