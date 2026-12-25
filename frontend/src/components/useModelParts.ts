import { useCallback, useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { ModelParts } from '../types/api-runtime-profiles';

export type ModelPartsState =
  | { status: 'loading'; parts: ModelParts | null }
  | { status: 'ready'; parts: ModelParts }
  | { status: 'unavailable'; parts: ModelParts | null; message: string };

interface ModelPartsOptions {
  /** The preset the model is to run with, whose runtime version decides. */
  profileId?: string | null | undefined;
  /** Whether to look for the files that could fill each part. */
  candidates?: boolean;
  /** Ask again when this changes. */
  revision?: string;
}

/**
 * The backend's answer to "which files does this model's engine need, and
 * which are connected" (`get_model_parts`). Only the newest question's answer
 * is applied; the last answer stays shown while another is read. `read`
 * resolves to whether its answer is the one shown.
 */
export function useModelParts(
  modelId: string,
  { profileId, candidates = true, revision = '' }: ModelPartsOptions = {}
) {
  const [state, setState] = useState<ModelPartsState>({ status: 'loading', parts: null });
  const asked = useRef(0);

  const read = useCallback(
    async (recipe?: string): Promise<boolean> => {
      const question = ++asked.current;
      const current = () => question === asked.current;
      const api = getElectronAPI();
      if (!api?.get_model_parts) {
        setState((last) => ({ status: 'unavailable', parts: last.parts, message: 'this app cannot ask the backend' }));
        return false;
      }
      setState((last) => ({ status: 'loading', parts: last.parts }));
      try {
        const reply = await api.get_model_parts(modelId, {
          candidates,
          ...(recipe ? { recipe } : {}),
          ...(profileId ? { profile_id: profileId } : {}),
        });
        if (!current()) return false;
        setState({ status: 'ready', parts: reply.parts });
        return true;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (current()) setState((last) => ({ status: 'unavailable', parts: last.parts, message }));
        return false;
      }
    },
    [modelId, profileId, candidates]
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
