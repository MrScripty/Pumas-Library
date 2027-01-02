import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HoldToDeleteButton } from './HoldToDeleteButton';

const button = () => screen.getByRole('button');
const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

describe('HoldToDeleteButton', () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it('deletes after a full two-second hold', async () => {
    const onDelete = vi.fn();
    render(<HoldToDeleteButton onDelete={onDelete} />);

    fireEvent.pointerDown(button(), { pointerType: 'mouse' });
    await wait(1900);
    expect(onDelete).not.toHaveBeenCalled();
    await wait(200);
    expect(onDelete).toHaveBeenCalledOnce();
  });

  it.each([
    ['the pointer is released', () => fireEvent.pointerUp(button(), { pointerType: 'mouse' })],
    ['the pointer leaves the button', () => fireEvent.pointerLeave(button(), { pointerType: 'mouse' })],
    ['a touch leaves the button', () => fireEvent.pointerLeave(button(), { pointerType: 'touch' })],
    ['focus leaves the button', () => fireEvent.blur(button())],
  ])('cancels when %s', async (_reason, interrupt) => {
    const onDelete = vi.fn();
    render(<HoldToDeleteButton onDelete={onDelete} />);

    fireEvent.pointerDown(button());
    await wait(1000);
    expect(button()).toHaveAttribute('data-holding', 'true');
    interrupt();
    expect(button()).not.toHaveAttribute('data-holding');
    await wait(3000);
    expect(onDelete).not.toHaveBeenCalled();
  });

  it('works by holding a key', async () => {
    const onDelete = vi.fn();
    render(<HoldToDeleteButton onDelete={onDelete} />);

    fireEvent.keyDown(button(), { key: 'Enter' });
    await wait(1000);
    fireEvent.keyUp(button(), { key: 'Enter' });
    await wait(2000);
    expect(onDelete).not.toHaveBeenCalled();

    fireEvent.keyDown(button(), { key: ' ' });
    await wait(2100);
    expect(onDelete).toHaveBeenCalledOnce();
  });

  it('shows its tooltip to a mouse, but not to touch or while disabled', () => {
    const { rerender } = render(<HoldToDeleteButton onDelete={vi.fn()} tooltip="Hold to delete model" />);

    fireEvent.pointerEnter(button(), { pointerType: 'touch' });
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
    fireEvent.pointerEnter(button(), { pointerType: 'mouse' });
    expect(screen.getByRole('tooltip')).toHaveTextContent('Hold to delete model');

    rerender(<HoldToDeleteButton onDelete={vi.fn()} tooltip="Hold to delete model" disabled />);
    expect(screen.queryByRole('tooltip')).not.toBeInTheDocument();
  });
});
