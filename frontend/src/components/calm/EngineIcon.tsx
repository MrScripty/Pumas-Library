import type { CSSProperties } from 'react';
import { monochromeMarkUrl } from './engines';

interface EngineIconProps {
  src: string;
  /** Called when a full-colour image fails to load, so the caller can show its fallback. */
  onError?: () => void;
}

/**
 * An engine's icon. Decorative: callers name the engine. A shipped
 * single-colour mark is painted in the current text colour through a mask so
 * it follows the theme; any other icon is an image in its own colours.
 */
export function EngineIcon({ src, onError }: EngineIconProps) {
  const markUrl = monochromeMarkUrl(src);
  if (markUrl) {
    const mask = `url("${markUrl}")`;
    const style = { maskImage: mask, WebkitMaskImage: mask } as CSSProperties;
    return <span className="engine-mark" data-icon={src} style={style} aria-hidden="true" />;
  }
  // A raster mark (PNG) is drawn whole, uncropped; see `.engine img.raster`.
  return <img src={src} alt="" className={/\.png$/i.test(src) ? 'raster' : undefined} onError={onError} />;
}
