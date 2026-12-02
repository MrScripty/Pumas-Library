import { useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../../api/adapter';
import type { ModelRunOptions } from '../../types/api-runtime-profiles';

export type RunOptionsState =
  | { status: 'loading'; options: ModelRunOptions | null }
  | { status: 'ready'; options: ModelRunOptions }
  | { status: 'unavailable'; options: ModelRunOptions | null; message: string };

/**
 * The backend's answer to "which engines can run this model, where, and does
 * it fit" (`get_model_run_options`). Re-read whenever `revision` changes, so
 * the fit follows models loading and unloading. Only the newest read may
 * publish; a superseded or unmounted read is dropped after it settles.
 */
export function useModelRunOptions(modelId: string, revision: string): RunOptionsState {
  const [state, setState] = useState<RunOptionsState>({ status: 'loading', options: null });
  const generation = useRef(0);
  const lastModel = useRef(modelId);

  useEffect(() => {
    const api = getElectronAPI();
    const current = ++generation.current;
    const sameModel = lastModel.current === modelId;
    lastModel.current = modelId;
    setState((previous) => ({
      status: 'loading',
      options: sameModel ? previous.options : null,
    }));
    if (!api?.get_model_run_options) {
      setState({ status: 'unavailable', options: null, message: 'Run options are unavailable in this build.' });
      return undefined;
    }
    api
      .get_model_run_options(modelId)
      .then((response) => {
        if (current === generation.current) {
          setState({ status: 'ready', options: response.options });
        }
      })
      .catch((error: unknown) => {
        if (current === generation.current) {
          setState((previous) => ({
            status: 'unavailable',
            options: previous.options,
            message: error instanceof Error ? error.message : String(error),
          }));
        }
      });
    return () => {
      // Invalidate this read; its late result must not publish.
      if (current === generation.current) {
        generation.current += 1;
      }
    };
  }, [modelId, revision]);

  return state;
}
