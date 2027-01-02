/**
 * Images, video and audio of stored model cards for the renderer:
 * `pumas-card-asset://asset/<model id>/<asset id>`, with the model id
 * percent-encoded as one segment. The backend looks the asset up in the
 * model's stored card and refuses anything else.
 */
import { createBackendStreamHandler } from './backend-stream';

export const CARD_ASSET_SCHEME = 'pumas-card-asset';

/** An asset id is 32 lowercase hexadecimal characters (the backend's rule). */
const ASSET_ID = /^[0-9a-f]{32}$/;

/** The backend path a card asset address names, or null for any other URL. */
export function cardAssetPath(raw: string): string | null {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.protocol !== `${CARD_ASSET_SCHEME}:` || url.hostname !== 'asset' || url.username || url.password
    || url.port || url.search || url.hash) {
    return null;
  }
  const [root, model, asset, ...rest] = url.pathname.split('/');
  if (root !== '' || !model || !asset || rest.length > 0 || !ASSET_ID.test(asset)) return null;
  let modelId: string;
  try {
    modelId = decodeURIComponent(model);
  } catch {
    return null;
  }
  return `/model-card-assets?${new URLSearchParams({ model_id: modelId, asset_id: asset }).toString()}`;
}

/** The `pumas-card-asset:` protocol handler, given the backend's current port. */
export function createCardAssetHandler(getPort: () => number | null) {
  return createBackendStreamHandler({
    pathOf: cardAssetPath,
    readOnly: 'model card files are read-only',
    notAnAddress: 'not a model card file address',
    unreadable: 'the model card file could not be read',
  }, getPort);
}
