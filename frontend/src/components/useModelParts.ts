import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { ModelParts } from '../types/api-runtime-profiles';

export type ModelPartsState =
  | { status: 'loading'; parts: ModelParts | null }
  | { status: 'ready'; parts: ModelParts }
  | { status: 'unavailable'; parts: ModelParts | null; message: string };

/**
 * The backend's answer to "which files does this model's engine need, and
 * which are connected" (`get_model_parts`). Only the newest question's answer
 * is applied; the last answer stays shown while another is read.
 */
export function useModelParts(modelId: string, revision = '') {
  const [state, setState] = useState<ModelPartsState>({ status: 'loading', parts: null });
  const asked = useRef(0);

  const read = useCallback(
    async (recipe?: string) => {
      const question = ++asked.current;
      const current = () => question === asked.current;
      const api = getElectronAPI();
      if (!api?.get_model_parts) {
        setState((last) => ({ status: 'unavailable', parts: last.parts, message: 'this app cannot ask the backend' }));
        return;
      }
      setState((last) => ({ status: 'loading', parts: last.parts }));
      try {
        const reply = await api.get_model_parts(modelId, null, recipe);
        if (current()) setState({ status: 'ready', parts: reply.parts });
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (current()) setState((last) => ({ status: 'unavailable', parts: last.parts, message }));
      }
    },
    [modelId]
  );

  useEffect(() => {
    setState({ status: 'loading', parts: null });
  }, [modelId]);
  useEffect(() => {
    void read();
    return () => {
      asked.current += 1;
    };
  }, [read, revision]);

  return { ...state, read };
}
