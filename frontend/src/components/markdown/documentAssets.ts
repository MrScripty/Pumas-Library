/**
 * Looks up what the backend says about each file a document refers to. The
 * backend resolves references and knows what is stored; the renderer only
 * matches them to the elements it draws.
 */
import type { ModelCardAsset } from '../../types/api';

export const CARD_ASSET_SCHEME = 'pumas-card-asset';

/** The address of a stored card file, served read-only by the main process. */
export function cardAssetUrl(modelId: string, assetId: string): string {
  return `${CARD_ASSET_SCHEME}://asset/${encodeURIComponent(modelId)}/${assetId}`;
}

/**
 * One spelling for a reference: the Markdown parser percent-encodes addresses
 * that raw HTML and the backend leave as written.
 */
function spelling(reference: string): string {
  const trimmed = reference.trim();
  try {
    return decodeURI(trimmed);
  } catch {
    return trimmed;
  }
}

export interface DocumentAssets {
  /** What is known about an embedded image, video or audio file. */
  media: (reference: string) => ModelCardAsset | undefined;
  /** What is known about a file linked by a relative address. */
  link: (reference: string) => ModelCardAsset | undefined;
}

export function documentAssets(assets: readonly ModelCardAsset[]): DocumentAssets {
  const media = new Map<string, ModelCardAsset>();
  const links = new Map<string, ModelCardAsset>();
  for (const asset of assets) {
    (asset.used_as === 'link' ? links : media).set(spelling(asset.reference), asset);
  }
  return {
    media: (reference) => media.get(spelling(reference)),
    link: (reference) => links.get(spelling(reference)),
  };
}
