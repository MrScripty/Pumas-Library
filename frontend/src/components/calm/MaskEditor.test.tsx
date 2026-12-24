import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MaskEditor } from './MaskEditor';
import type { FileInput } from './tryOperation';

// jsdom has no canvas: these tests cover what the editor draws and reports.
// Pixels are checked in a real browser (the PR's evidence).
const context = {
  globalCompositeOperation: 'source-over', lineWidth: 0, lineCap: 'butt', strokeStyle: '', fillStyle: '',
  clearRect: vi.fn(), beginPath: vi.fn(), moveTo: vi.fn(), lineTo: vi.fn(), stroke: vi.fn(), drawImage: vi.fn(), fillRect: vi.fn(),
  getImageData: vi.fn(() => ({ data: new Uint8ClampedArray([255, 255, 255, 255, 0, 0, 0, 255]) })), putImageData: vi.fn(),
};
const fills: string[][] = [];
const blends: string[] = [];
const source: FileInput = { name: 'cat.png', type: 'image/png', size: 4, base64: 'iVBORw==' };

beforeEach(() => {
  vi.clearAllMocks();
  fills.length = 0;
  blends.length = 0;
  context.drawImage.mockReset();
  context.fillRect.mockImplementation(() => fills.push([context.globalCompositeOperation, context.fillStyle]));
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(context as unknown as CanvasRenderingContext2D);
  vi.spyOn(HTMLCanvasElement.prototype, 'toDataURL').mockReturnValue('data:image/png;base64,UEFJTlQ=');
  HTMLCanvasElement.prototype.setPointerCapture = vi.fn();
});
afterEach(() => vi.restoreAllMocks());

function show(mask: FileInput | null, onMask = vi.fn<(mask: FileInput | null) => void>()) {
  const view = render(<MaskEditor image={source} mask={mask} onMask={onMask} />);
  const image = view.container.querySelector('.mask-stage img') as HTMLImageElement;
  Object.defineProperties(image, { naturalWidth: { value: 240 }, naturalHeight: { value: 120 } });
  fireEvent.load(image);
  const canvas = screen.getByRole<HTMLCanvasElement>('application', { name: /Mask over the image/ });
  canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 120, height: 60 }) as DOMRect;
  return { ...view, canvas, onMask };
}

describe('MaskEditor', () => {
  it('paints in the pixels of the image and reports a PNG when the stroke ends', () => {
    const { canvas, onMask } = show(null);
    expect([canvas.width, canvas.height]).toEqual([240, 120]);
    expect(screen.getByRole('status')).toHaveTextContent('No mask yet');
    fireEvent.pointerDown(canvas, { button: 0, clientX: 10, clientY: 20 });
    fireEvent.pointerMove(canvas, { clientX: 30, clientY: 20 });
    expect(onMask).not.toHaveBeenCalled();
    fireEvent.pointerUp(canvas);
    // The marks become white, then black goes behind them: white is what changes.
    expect(fills).toEqual([['source-in', '#fff'], ['destination-over', '#000']]);
    // The image is shown at half its size.
    expect(context.moveTo).toHaveBeenLastCalledWith(20, 40);
    expect(context.lineTo).toHaveBeenLastCalledWith(60, 40);
    expect(onMask).toHaveBeenCalledWith({ name: 'painted mask', type: 'image/png', size: 6, base64: 'UEFJTlQ=' });
  });

  it('paints and erases from the keyboard with the chosen brush', () => {
    const { canvas, onMask } = show(null);
    fireEvent.change(screen.getByRole('slider', { name: /Brush size/ }), { target: { value: '40' } });
    fireEvent.keyDown(canvas, { key: 'ArrowRight' });
    expect(onMask).not.toHaveBeenCalled();
    fireEvent.keyDown(canvas, { key: ' ' });
    expect(context.moveTo).toHaveBeenCalledWith(140, 60);
    expect(context.lineWidth).toBe(40);
    expect(onMask).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('radio', { name: 'Erase' }));
    context.stroke.mockImplementationOnce(() => expect(context.globalCompositeOperation).toBe('destination-out'));
    fireEvent.keyDown(canvas, { key: 'ArrowDown', shiftKey: true });
    expect(context.lineTo).toHaveBeenLastCalledWith(140, 80);
    expect(onMask).toHaveBeenCalledTimes(2);
  });

  it('keeps the brush where it was while another control has focus', () => {
    const { canvas } = show(null);
    fireEvent.keyDown(canvas, { key: 'ArrowRight' });
    fireEvent.blur(canvas);
    fireEvent.keyDown(canvas, { key: ' ' });
    expect(context.moveTo).toHaveBeenLastCalledWith(125, 60);
  });

  it('draws with one contact at a time', () => {
    const { canvas, onMask } = show(null);
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 10, clientY: 20 });
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 100, clientY: 50 });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 110, clientY: 50 });
    fireEvent.pointerUp(canvas, { pointerId: 2 });
    expect(context.stroke).toHaveBeenCalledTimes(1);
    expect(onMask).not.toHaveBeenCalled();
    fireEvent.pointerUp(canvas, { pointerId: 1 });
    expect(onMask).toHaveBeenCalledTimes(1);
  });

  it('sends a loaded file as it is, and clears it', async () => {
    const onMask = vi.fn<(mask: FileInput | null) => void>();
    const { rerender, container } = show(null, onMask);
    // The eraser was used last; it must not erase the file as it is drawn.
    fireEvent.click(screen.getByRole('radio', { name: 'Erase' }));
    fireEvent.keyDown(screen.getByRole('application'), { key: ' ' });
    onMask.mockClear();
    context.drawImage.mockImplementation(() => blends.push(context.globalCompositeOperation));
    const file = new File([new Uint8Array([1, 2, 3])], 'door.png', { type: 'image/png' });
    fireEvent.change(screen.getByLabelText(/^Mask file/), { target: { files: [file] } });
    await waitFor(() => expect(onMask).toHaveBeenCalledWith({ name: 'door.png', type: 'image/png', size: 3, base64: 'AQID' }));
    rerender(<MaskEditor image={source} mask={onMask.mock.calls[0]?.[0] ?? null} onMask={onMask} />);
    expect(screen.getByRole('status')).toHaveTextContent('door.png is the mask');
    // A file of another size shows no marks; the backend refuses it with the sizes.
    const shown = container.querySelector('.mask-stage img.sr') as HTMLImageElement;
    act(() => void fireEvent.load(shown));
    expect(context.putImageData).not.toHaveBeenCalled();
    Object.defineProperties(shown, { naturalWidth: { value: 240 }, naturalHeight: { value: 120 } });
    fireEvent.load(shown);
    expect(blends).toEqual(['source-over']);
    // White is shown as marked and black as clear.
    const [shownPixels] = context.putImageData.mock.calls[0] as [{ data: Uint8ClampedArray }];
    expect([shownPixels.data[3], shownPixels.data[7]]).toEqual([255, 0]);
    fireEvent.click(screen.getByRole('button', { name: 'Clear mask' }));
    expect(onMask).toHaveBeenLastCalledWith(null);
  });

  it('keeps file loading when the image cannot be shown', () => {
    const { container } = render(<MaskEditor image={source} mask={null} onMask={vi.fn()} />);
    fireEvent.error(container.querySelector('.mask-stage img') as HTMLImageElement);
    expect(screen.queryByRole('application')).not.toBeInTheDocument();
    expect(screen.getByLabelText(/^Mask file/)).toBeInTheDocument();
  });
});
