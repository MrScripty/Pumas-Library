import { useState, type CSSProperties } from 'react';
import { EngineIcon } from './EngineIcon';

/** What the ring says about an engine. */
export type EngineState = 'missing' | 'stopped' | 'starting' | 'running' | 'error';
/** The small dot: something is loaded, a request is in flight, or it failed. */
export type EnginePip = 'none' | 'loaded' | 'busy' | 'error';

/** The engine's hue, keyed by runtime provider id with a neutral fallback. */
export function engineHue(provider: string): string {
  return `hsl(var(--hue-${provider}, var(--calm-hue-default)))`;
}

export function hueStyle(provider: string | null | undefined): CSSProperties {
  return { '--hue': provider ? engineHue(provider) : 'var(--text)' } as CSSProperties;
}

interface EngineGlyphProps {
  provider: string;
  iconSrc: string | null;
  label: string;
  state: EngineState;
  pip?: EnginePip;
  /** Share of system memory this engine holds, 0..1. */
  ramShare?: number;
  /** Share of GPU memory this engine holds, 0..1. */
  vramShare?: number;
}

const R = 18.5;
const C = 20;

/** Left half grows with the system-memory share, right half with GPU memory. */
function arcPath(fraction: number, side: 'left' | 'right'): string | null {
  if (!(fraction > 0.004)) {
    return null;
  }
  const angle = Math.min(fraction, 1) * Math.PI;
  const endX = side === 'left' ? C - R * Math.sin(angle) : C + R * Math.sin(angle);
  const endY = C + R * Math.cos(angle);
  const sweep = side === 'left' ? 1 : 0;
  return `M${C} ${C + R} A${R} ${R} 0 0 ${sweep} ${endX.toFixed(2)} ${endY.toFixed(2)}`;
}

/** The plugin icon inside a ring that carries the engine's state. Decorative: callers name it. */
export function EngineGlyph({
  provider,
  iconSrc,
  label,
  state,
  pip = 'none',
  ramShare = 0,
  vramShare = 0,
}: EngineGlyphProps) {
  // Keyed by image, so a theme switch to another image tries it afresh.
  const [failedSrc, setFailedSrc] = useState<string | null>(null);
  const left = arcPath(ramShare, 'left');
  const right = arcPath(vramShare, 'right');
  const showImage = Boolean(iconSrc) && failedSrc !== iconSrc;

  return (
    <span
      className={`engine${showImage ? '' : ' noimg'}`}
      data-state={state}
      style={hueStyle(provider)}
      aria-hidden="true"
    >
      {showImage && iconSrc && <EngineIcon src={iconSrc} onError={() => setFailedSrc(iconSrc)} />}
      <span className="mono-glyph">{label.slice(0, 1).toUpperCase()}</span>
      <svg className="engine-ring" viewBox="0 0 40 40">
        <circle className="engine-ring-base" cx={C} cy={C} r={R} />
        {left && <path className="engine-ring-arc" d={left} />}
        {right && <path className="engine-ring-arc" d={right} />}
      </svg>
      {pip !== 'none' && (
        <span className={`pip${pip === 'busy' ? ' busy' : pip === 'error' ? ' err' : ''}`} />
      )}
    </span>
  );
}
