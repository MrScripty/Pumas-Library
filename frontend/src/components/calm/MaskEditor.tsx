import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from 'react';
import { Brush, Eraser, X } from 'lucide-react';
import { FileField } from './FileField';
import { base64ToBytes, bytesToBase64, withoutExif, type FileInput } from './tryOperation';

interface Point {
  x: number;
  y: number;
}

type Tool = 'paint' | 'erase';

const TOOLS: { id: Tool; label: string; Icon: typeof Brush }[] = [
  { id: 'paint', label: 'Paint', Icon: Brush },
  { id: 'erase', label: 'Erase', Icon: Eraser },
];

const ARROWS: Record<string, Point> = {
  ArrowLeft: { x: -1, y: 0 },
  ArrowRight: { x: 1, y: 0 },
  ArrowUp: { x: 0, y: -1 },
  ArrowDown: { x: 0, y: 1 },
};

/** The marked area is drawn in this colour over the image; the mask itself is black and white. */
const TINT = '#ff2d78';

/**
 * The file as the runtime reads it. A browser turns a photo by its Exif
 * orientation, and the runtime does not, so a mask painted over the turned
 * photo would not fit: the shown copy leaves the Exif data out.
 */
function storedPixelsUrl(file: FileInput): string {
  return `data:${file.type};base64,${bytesToBase64(withoutExif(base64ToBytes(file.base64)))}`;
}

/** The marked area as a mask: opaque, the size of the image, white where it is marked. */
function toMask(marks: HTMLCanvasElement): FileInput | null {
  const canvas = document.createElement('canvas');
  canvas.width = marks.width;
  canvas.height = marks.height;
  const context = canvas.getContext('2d');
  if (!context) return null;
  context.drawImage(marks, 0, 0);
  context.globalCompositeOperation = 'source-in';
  context.fillStyle = '#fff';
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.globalCompositeOperation = 'destination-over';
  context.fillStyle = '#000';
  context.fillRect(0, 0, canvas.width, canvas.height);
  const base64 = canvas.toDataURL('image/png').split(',')[1] ?? '';
  return { name: 'painted mask', type: 'image/png', size: Math.floor((base64.length * 3) / 4), base64 };
}

/** Show a loaded mask as marks, when it has the image's size; the backend refuses any other. */
function drawLoaded(marks: HTMLCanvasElement, mask: HTMLImageElement): boolean {
  const context = marks.getContext('2d');
  if (!context) return false;
  context.clearRect(0, 0, marks.width, marks.height);
  if (mask.naturalWidth !== marks.width || mask.naturalHeight !== marks.height) return false;
  // The eraser leaves its own blending behind.
  context.globalCompositeOperation = 'source-over';
  context.drawImage(mask, 0, 0);
  const pixels = context.getImageData(0, 0, marks.width, marks.height);
  const { data } = pixels;
  const tint = [1, 3, 5].map((start) => parseInt(TINT.slice(start, start + 2), 16));
  for (let index = 0; index < data.length; index += 4) {
    const light = ((data[index] ?? 0) * 77 + (data[index + 1] ?? 0) * 150 + (data[index + 2] ?? 0) * 29) >> 8;
    data.set(tint, index);
    data[index + 3] = light >= 128 ? 255 : 0;
  }
  context.putImageData(pixels, 0, 0);
  return true;
}

/**
 * Paint, or load, the mask of an image to edit. The painted mask is a PNG in
 * the image's own pixels; a loaded file is sent as it is until it is painted
 * on. Whether a mask fits its image is the backend's rule, and its refusal
 * says why.
 */
export function MaskEditor({
  image,
  mask,
  onMask,
}: {
  image: FileInput;
  mask: FileInput | null;
  onMask: (mask: FileInput | null) => void;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const last = useRef<Point | null>(null);
  /** The pointer drawing the current stroke; others wait for it. */
  const drawing = useRef<number | null>(null);
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);
  const [failed, setFailed] = useState(false);
  const [tool, setTool] = useState<Tool>('paint');
  const [brush, setBrush] = useState(0);
  /** Where the brush is, kept while its ring is hidden so keyboard users find their place again. */
  const [cursor, setCursor] = useState<Point | null>(null);
  const [ring, setRing] = useState(false);
  const [loaded, setLoaded] = useState<FileInput | null>(null);
  const [forgotten, setForgotten] = useState(0);
  const group = useId();
  const imageUrl = useMemo(() => storedPixelsUrl(image), [image]);
  const loadedUrl = useMemo(() => loaded && storedPixelsUrl(loaded), [loaded]);

  const forgetFile = () => {
    setLoaded(null);
    // A new key empties the file input, so the same file can be chosen again.
    setForgotten((count) => count + 1);
  };
  const wipe = () => {
    const marks = canvas.current;
    marks?.getContext('2d')?.clearRect(0, 0, marks.width, marks.height);
    last.current = null;
    drawing.current = null;
  };

  useEffect(() => {
    // Marks belong to one image; the panel drops the mask with it.
    wipe();
    forgetFile();
    setFailed(false);
  }, [image]);

  const shorter = size ? Math.min(size.width, size.height) : 0;
  const largest = Math.max(1, Math.round(shorter / 2));

  const stroke = (from: Point, to: Point) => {
    const context = canvas.current?.getContext('2d');
    if (!context) return;
    context.globalCompositeOperation = tool === 'erase' ? 'destination-out' : 'source-over';
    context.strokeStyle = TINT;
    context.fillStyle = TINT;
    context.lineWidth = brush;
    context.lineCap = 'round';
    context.beginPath();
    context.moveTo(from.x, from.y);
    context.lineTo(to.x, to.y);
    context.stroke();
  };
  const commit = () => {
    if (!canvas.current) return;
    if (loaded) forgetFile();
    onMask(toMask(canvas.current));
  };

  const at = (event: PointerEvent<HTMLCanvasElement>): Point => {
    const box = event.currentTarget.getBoundingClientRect();
    return {
      x: ((event.clientX - box.left) / box.width) * event.currentTarget.width,
      y: ((event.clientY - box.top) / box.height) * event.currentTarget.height,
    };
  };
  const press = (event: PointerEvent<HTMLCanvasElement>) => {
    if (event.button !== 0 || drawing.current !== null) return;
    drawing.current = event.pointerId;
    event.currentTarget.setPointerCapture(event.pointerId);
    last.current = at(event);
    setCursor(last.current);
    setRing(true);
    stroke(last.current, last.current);
  };
  const move = (event: PointerEvent<HTMLCanvasElement>) => {
    if (drawing.current !== null && drawing.current !== event.pointerId) return;
    const point = at(event);
    setCursor(point);
    setRing(true);
    if (!last.current) return;
    stroke(last.current, point);
    last.current = point;
  };
  const release = (event: PointerEvent<HTMLCanvasElement>) => {
    if (drawing.current !== event.pointerId) return;
    drawing.current = null;
    if (!last.current) return;
    last.current = null;
    commit();
  };

  const key = (event: KeyboardEvent<HTMLCanvasElement>) => {
    if (!size) return;
    const from = cursor ?? { x: size.width / 2, y: size.height / 2 };
    if (ARROWS[event.key] || event.key === ' ' || event.key === 'Enter') setRing(true);
    if (event.key === ' ' || event.key === 'Enter') {
      event.preventDefault();
      setCursor(from);
      stroke(from, from);
      commit();
      return;
    }
    const direction = ARROWS[event.key];
    if (!direction) return;
    event.preventDefault();
    const step = Math.max(1, brush / 2);
    const to = {
      x: Math.min(size.width, Math.max(0, from.x + direction.x * step)),
      y: Math.min(size.height, Math.max(0, from.y + direction.y * step)),
    };
    setCursor(to);
    if (event.shiftKey) {
      stroke(from, to);
      commit();
    }
  };

  const load = (file: FileInput | null) => {
    // Closing the file dialog without a choice keeps what is painted.
    if (!file && !loaded) return;
    wipe();
    setLoaded(file);
    onMask(file);
  };
  const clear = () => {
    wipe();
    forgetFile();
    onMask(null);
  };

  const status = !mask
    ? 'No mask yet: the whole image may change.'
    : loaded
      ? `${loaded.name} is the mask. Painting on it replaces it with a new one.`
      : 'Only the painted area is edited.';

  return (
    <fieldset className="mask">
      <legend>Mask</legend>
      <p className="note">
        Optional. Paint over what should change; the rest stays close to the original.
        {size && ` The image is ${size.width}×${size.height}; an output of another shape crops its edges.`}
      </p>
      <div className="mask-tools">
        <div className="seg-ctl" role="radiogroup" aria-label="Mask tool">
          {TOOLS.map(({ id, label, Icon }) => (
            <label key={id} className="seg-option" data-checked={tool === id}>
              <input type="radio" className="sr" name={group} checked={tool === id} onChange={() => setTool(id)} />
              <Icon className="i sm" aria-hidden="true" />
              <span>{label}</span>
            </label>
          ))}
        </div>
        <button type="button" className="btn" disabled={!mask} onClick={clear}>
          <X className="i sm" aria-hidden="true" />
          Clear mask
        </button>
      </div>
      <label className="mask-size">
        <span>
          Brush size <span className="note">{brush} px</span>
        </span>
        <input type="range" min={1} max={largest} value={brush} disabled={!size} onChange={(event) => setBrush(Number(event.target.value))} />
      </label>
      {failed ? (
        <p className="note">This image cannot be shown here, so a mask can only be loaded from a file.</p>
      ) : (
        <div className="mask-stage">
          <img
            src={imageUrl}
            alt=""
            onLoad={(event) => {
              const { naturalWidth: width, naturalHeight: height } = event.currentTarget;
              setSize({ width, height });
              setCursor(null);
              setBrush(Math.max(1, Math.round(Math.min(width, height) / 12)));
            }}
            onError={() => {
              setFailed(true);
              setSize(null);
            }}
          />
          <canvas
            ref={canvas}
            width={size?.width ?? 1}
            height={size?.height ?? 1}
            tabIndex={0}
            // A drawing surface with its own keys; this role makes screen readers pass them on.
            // eslint-disable-next-line jsx-a11y/no-interactive-element-to-noninteractive-role
            role="application"
            aria-label="Mask over the image"
            aria-describedby={`${group}-keys`}
            onPointerDown={press}
            onPointerMove={move}
            onPointerUp={release}
            onPointerCancel={release}
            onPointerLeave={() => {
              if (!last.current) setRing(false);
            }}
            onKeyDown={key}
            onFocus={(event) => {
              if (!size || !event.currentTarget.matches(':focus-visible')) return;
              setCursor((point) => point ?? { x: size.width / 2, y: size.height / 2 });
              setRing(true);
            }}
            onBlur={() => setRing(false)}
          />
          {loadedUrl && size && (
            <img
              className="sr"
              src={loadedUrl}
              alt=""
              onLoad={(event) => {
                if (canvas.current) drawLoaded(canvas.current, event.currentTarget);
              }}
            />
          )}
          {ring && cursor && size && (
            <span
              className="mask-cursor"
              aria-hidden="true"
              style={{
                left: `${(cursor.x / size.width) * 100}%`,
                top: `${(cursor.y / size.height) * 100}%`,
                width: `${(brush / size.width) * 100}%`,
              }}
            />
          )}
        </div>
      )}
      <p className="note mask-keys" id={`${group}-keys`}>
        Arrow keys move the brush, Space paints or erases, and Shift with an arrow key draws a line.
      </p>
      <p className="note" role="status">
        {status}
      </p>
      <FileField key={forgotten} label="Mask file" hint="Or load a PNG or JPEG: white changes, black is kept" accept="image/png,image/jpeg" file={loaded} onFile={load} />
    </fieldset>
  );
}
