import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { PARSE_TIMEOUT_MS, useParsedDocument } from './useParsedDocument';

class SilentWorker {
  static all: SilentWorker[] = [];
  onmessage: ((event: { data: unknown }) => void) | null = null;
  onerror: (() => void) | null = null;
  sent: string[] = [];
  terminated = false;
  constructor() {
    SilentWorker.all.push(this);
  }
  postMessage(markdown: string) {
    this.sent.push(markdown);
  }
  terminate() {
    this.terminated = true;
  }
}

beforeEach(() => {
  vi.useFakeTimers();
  SilentWorker.all = [];
  vi.stubGlobal('Worker', SilentWorker);
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('stops a parse that takes too long and says so', () => {
  const { result } = renderHook(() => useParsedDocument('hostile'));
  expect(result.current).toBeNull();
  act(() => { vi.advanceTimersByTime(PARSE_TIMEOUT_MS); });
  expect(result.current).toEqual({ refusal: expect.stringContaining('too long') as string });
  expect(SilentWorker.all[0]?.terminated).toBe(true);
});

it('drops the parse of a text that was replaced, and stops with the view', () => {
  const { result, rerender, unmount } = renderHook(({ text }) => useParsedDocument(text), { initialProps: { text: 'a' } });
  rerender({ text: 'b' });
  const [first, second] = SilentWorker.all;
  expect(first).toMatchObject({ terminated: true, onmessage: null });
  const parsed = { tree: { type: 'root', children: [] } };
  act(() => second?.onmessage?.({ data: parsed }));
  expect(result.current).toBe(parsed);
  rerender({ text: 'c' });
  unmount();
  expect(SilentWorker.all[2]?.terminated).toBe(true);
});

it('says so when the worker fails', () => {
  const { result } = renderHook(() => useParsedDocument('x'));
  act(() => SilentWorker.all[0]?.onerror?.());
  expect(result.current).toEqual({ refusal: expect.stringContaining('could not be formatted') as string });
});
