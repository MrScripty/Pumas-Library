import { useState } from 'react';
import { ImageOff } from 'lucide-react';
import type { ModelCardAsset } from '../../types/api';
import { cardAssetUrl } from './documentAssets';

interface DocumentMediaProps {
  /** What the backend knows about the file; undefined when it lists none. */
  asset: ModelCardAsset | undefined;
  modelId: string | undefined;
  /** What the document calls the file. */
  label: string;
  title?: string | undefined;
  width?: string | number | undefined;
  height?: string | number | undefined;
  /** Shown before a video plays. */
  poster?: ModelCardAsset | undefined;
  /** Why nothing is shown when the backend lists no file. */
  unlisted: string;
}

/** What stands in for a file that is not shown, with the reason. */
function MissingMedia({ label, reason, address }: { label: string; reason: string; address?: string | undefined }) {
  return (
    <span className="markdown-missing" title={address}>
      <ImageOff aria-hidden="true" className="markdown-missing-icon" />
      <span>
        {label && <strong>{label}: </strong>}
        {reason}
      </span>
    </span>
  );
}

/**
 * An embedded image, video or audio file, shown only when its bytes are
 * stored with the model. The kind of player follows the stored file's type,
 * which the backend read from its bytes.
 */
export function DocumentMedia({
  asset, modelId, label, title, width, height, poster, unlisted,
}: DocumentMediaProps) {
  const [failed, setFailed] = useState(false);
  const address = asset?.url ?? asset?.reference;
  if (!asset || !modelId || asset.kind !== 'stored' || asset.missing || !asset.media_type) {
    return <MissingMedia label={label} reason={asset?.missing?.message ?? unlisted} address={address} />;
  }
  if (failed) {
    return <MissingMedia label={label} reason="The stored file could not be displayed" address={address} />;
  }
  const source = cardAssetUrl(modelId, asset.id);
  // With a width, the height follows the picture's own shape.
  const size = { width, height, ...(width === undefined ? {} : { style: { height: 'auto' } }) };
  const onError = () => setFailed(true);
  if (asset.media_type.startsWith('video/')) {
    return (
      // The card supplies no caption track.
      // eslint-disable-next-line jsx-a11y/media-has-caption
      <video
        controls
        preload="metadata"
        src={source}
        poster={poster?.kind === 'stored' && !poster.missing ? cardAssetUrl(modelId, poster.id) : undefined}
        aria-label={label || 'Video from the model card'}
        title={title}
        onError={onError}
        {...size}
      />
    );
  }
  if (asset.media_type.startsWith('audio/')) {
    return (
      // eslint-disable-next-line jsx-a11y/media-has-caption
      <audio
        controls
        preload="metadata"
        src={source}
        aria-label={label || 'Audio from the model card'}
        title={title}
        onError={onError}
      />
    );
  }
  return <img src={source} alt={label} title={title} loading="lazy" onError={onError} {...size} />;
}
