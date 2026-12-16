import { useEffect, useRef, useState } from 'react';
import { getElectronAPI } from '../../api/adapter';
import type { ModelRunOptions, ModelRunOptionsDraft } from '../../types/api-runtime-profiles';

export type RunOptionsState =
  | { status: 'loading'; options: ModelRunOptions | null }
  | { status: 'ready'; options: ModelRunOptions }
  | { status: 'unavailable'; options: ModelRunOptions | null; message: string };

/** How long a draft edit (typing a context) settles before it is re-read. */
const DRAFT_SETTLE_MS = 250;

/**
 * The backend's answer to "which engines can run this model, where, and does
 * it fit" (`get_model_run_options`). Re-read whenever `revision` changes, so
 * the fit follows models loading and unloading, and when the `draft` run
 * changes, so the backend counts its context and parallel requests; a draft
 * edit settles briefly first. Only the newest read may publish; a superseded
 * or unmounted read is dropped after it settles.
 */
export function useModelRunOptions(
  modelId: string,
  revision: string,
  draft?: ModelRunOptionsDraft
): RunOptionsState {
  const [state, setState] = useState<RunOptionsState>({ status: 'loading', options: null });
  const generation = useRef(0);
  const lastModel = useRef(modelId);
  const draftKey = draft ? JSON.stringify(draft) : '';
  const lastDraftKey = useRef(draftKey);

  useEffect(() => {
    const api = getElectronAPI();
    const current = ++generation.current;
    const sameModel = lastModel.current === modelId;
    lastModel.current = modelId;
    const draftEdited = sameModel && lastDraftKey.current !== draftKey;
    lastDraftKey.current = draftKey;
    setState((previous) => ({
      status: 'loading',
      options: sameModel ? previous.options : null,
    }));
    if (!api?.get_model_run_options) {
      setState({ status: 'unavailable', options: null, message: 'Run options are unavailable in this build.' });
      return undefined;
    }
    const request = draftKey ? (JSON.parse(draftKey) as ModelRunOptionsDraft) : undefined;
    const read = () => {
      (request ? api.get_model_run_options(modelId, request) : api.get_model_run_options(modelId))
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
    };
    const timer = draftEdited ? setTimeout(read, DRAFT_SETTLE_MS) : undefined;
    if (!draftEdited) {
      read();
    }
    return () => {
      if (timer !== undefined) clearTimeout(timer);
      // Invalidate this read; its late result must not publish.
      if (current === generation.current) {
        generation.current += 1;
      }
    };
  }, [modelId, revision, draftKey]);

  return state;
}
