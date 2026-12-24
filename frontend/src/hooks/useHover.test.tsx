import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useHover } from './useHover';

function Probe({ isDisabled = false, onHoverStart }: { isDisabled?: boolean; onHoverStart?: () => void }) {
  const { hoverProps, isHovered } = useHover(onHoverStart ? { isDisabled, onHoverStart } : { isDisabled });
  return (
    <>
      <button type="button" {...hoverProps}>{isHovered ? 'hovered' : 'idle'}</button>
      <p>elsewhere</p>
    </>
  );
}

const button = () => screen.getByRole('button');

describe('useHover', () => {
  it.each(['mouse', 'pen'])('follows a %s in and out', (pointerType) => {
    const onHoverStart = vi.fn();
    render(<Probe onHoverStart={onHoverStart} />);

    fireEvent.pointerEnter(button(), { pointerType });
    expect(button()).toHaveTextContent('hovered');
    expect(onHoverStart).toHaveBeenCalledOnce();

    fireEvent.pointerLeave(button(), { pointerType });
    expect(button()).toHaveTextContent('idle');
  });

  it('ignores touch, so a tap leaves no hover behind', () => {
    const onHoverStart = vi.fn();
    render(<Probe onHoverStart={onHoverStart} />);

    fireEvent.pointerEnter(button(), { pointerType: 'touch' });
    expect(button()).toHaveTextContent('idle');
    expect(onHoverStart).not.toHaveBeenCalled();
  });

  it('keeps a mouse hover while a touch happens elsewhere', () => {
    render(<Probe />);
    fireEvent.pointerEnter(button(), { pointerType: 'mouse' });
    fireEvent.pointerOver(screen.getByText('elsewhere'), { pointerType: 'touch' });
    expect(button()).toHaveTextContent('hovered');
  });

  it('ends when the pointer shows up elsewhere without having left', () => {
    render(<Probe />);
    fireEvent.pointerEnter(button(), { pointerType: 'mouse' });
    // A removed or shrunken element gets no pointerleave.
    fireEvent.pointerOver(screen.getByText('elsewhere'), { pointerType: 'mouse' });
    expect(button()).toHaveTextContent('idle');
  });

  it('ignores a disabled element and ends the hover when it becomes disabled', () => {
    const { rerender } = render(<Probe isDisabled />);
    fireEvent.pointerEnter(button(), { pointerType: 'mouse' });
    expect(button()).toHaveTextContent('idle');

    rerender(<Probe />);
    fireEvent.pointerEnter(button(), { pointerType: 'mouse' });
    expect(button()).toHaveTextContent('hovered');

    rerender(<Probe isDisabled />);
    expect(button()).toHaveTextContent('idle');
    rerender(<Probe />);
    expect(button()).toHaveTextContent('idle');
  });
});
