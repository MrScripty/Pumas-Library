import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { RemoteModelInfo, RemoteSearchSource } from '../types/apps';

const {
  getHfDownloadDetailsMock,
  isApiAvailableMock,
  searchHfModelsMock,
} = vi.hoisted(() => ({
  getHfDownloadDetailsMock: vi.fn(),
  isApiAvailableMock: vi.fn<() => boolean>(),
  searchHfModelsMock: vi.fn(),
}));

vi.mock('../api/adapter', () => ({
  api: {
    get_hf_download_details: getHfDownloadDetailsMock,
    search_hf_models: searchHfModelsMock,
  },
  isAPIAvailable: isApiAvailableMock,
}));

import { useRemoteModelSearch } from './useRemoteModelSearch';

/** The search's own call: known models are asked for separately (`local: 'only'`). */
const included = { local: 'include', session: expect.stringMatching(/^find-models-/) as string };

function searches() {
  return searchHfModelsMock.mock.calls.filter((call) => (call[5] as { local?: string } | undefined)?.local !== 'only');
}

/** Answer the known-models call with `known`, and the others with `answer`. */
function answerWith(known: RemoteModelInfo[], answer: () => unknown) {
  searchHfModelsMock.mockImplementation((...args: unknown[]) =>
    (args[5] as { local?: string } | undefined)?.local === 'only'
      ? Promise.resolve({ success: true, models: known, answered_from: 'catalog' })
      : Promise.resolve(answer()));
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
  });
}

const baseRemoteModel = (overrides: Partial<RemoteModelInfo> = {}): RemoteModelInfo => ({
  repoId: 'acme/model-a',
  name: 'Model A',
  developer: 'acme',
  kind: 'text-generation',
  formats: ['gguf'],
  quants: ['Q4_K_M'],
  url: 'https://huggingface.co/acme/model-a',
  ...overrides,
});

function cachedModel(): RemoteModelInfo {
  return baseRemoteModel({ modelCard: { pumas_discovery: {
    source: 'anonymous-hf-detail-cache', seen_with: 'anonymous', source_url: 'https://huggingface.co/api/models/acme/model-a',
    observed_at: '2026-01-01T00:00:00Z', freshness: 'stale', fresh_until: '2026-01-02T00:00:00Z',
    revision_observed: 'a'.repeat(40), discovery_only: true, visibility_observed: 'public-ungated',
  } } });
}

describe('useRemoteModelSearch', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    isApiAvailableMock.mockReturnValue(true);
    searchHfModelsMock.mockResolvedValue({
      success: true,
      models: [],
    });
    getHfDownloadDetailsMock.mockResolvedValue({
      success: true,
      details: {
        repoId: 'acme/model-a',
        downloadOptions: [
          {
            quant: 'Q4_K_M',
            sizeBytes: 4096,
            fileGroup: null,
          },
        ],
        totalSizeBytes: 4096,
      },
    });
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it('searches at once, populates results, and derives unique kinds', async () => {
    answerWith([], () => ({
      success: true,
      models: [
        baseRemoteModel(),
        baseRemoteModel({ repoId: 'acme/model-b', name: 'Model B', kind: 'vision' }),
        baseRemoteModel({ repoId: 'acme/model-c', name: 'Model C', kind: 'unknown' }),
      ],
    }));

    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'mistral' }));
    // The backend paces what is sent to Hugging Face.
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });

    expect(searchHfModelsMock).toHaveBeenCalledWith('mistral', null, 25, 0, false, { local: 'only' });
    expect(searches()).toEqual([['mistral', null, 25, 0, false, included]]);
    expect(result.current.results).toHaveLength(3);
    expect(result.current.kinds).toEqual(['all', 'text-generation', 'vision']);
    expect(result.current.error).toBeNull();
    expect(result.current.isLoading).toBe(false);
  });

  it('shows known models while Hugging Face is asked, then its answer, keeping loaded details', async () => {
    let answer!: (value: unknown) => void;
    const known = baseRemoteModel({ cached: true, observedAt: '2026-12-01T00:00:00Z' });
    answerWith([known], () => new Promise((resolve) => { answer = resolve; }));
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'model' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(result.current.results).toEqual([known]);
    expect(result.current.isLoading).toBe(true);
    await act(async () => { await result.current.hydrateModelDetails(known); });
    await act(async () => {
      answer({ success: true, answered_from: 'huggingface', models: [
        baseRemoteModel({ repoId: 'acme/live' }), baseRemoteModel({ cached: false }),
      ] });
    });
    expect(result.current.isLoading).toBe(false);
    expect(result.current.results.map((model) => [model.repoId, model.cached])).toEqual([
      ['acme/live', undefined], ['acme/model-a', false],
    ]);
    expect(result.current.results[1]?.downloadOptions?.[0]?.sizeBytes).toBe(4096);
  });

  it('loads download details again when the live result is newer than the saved one', async () => {
    let answer!: (value: unknown) => void;
    const known = baseRemoteModel({ cached: true, releaseDate: '2026-11-01T00:00:00Z' });
    const live = baseRemoteModel({ cached: false, releaseDate: '2026-12-01T00:00:00Z' });
    answerWith([known], () => new Promise((resolve) => { answer = resolve; }));
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'model' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    await act(async () => { await result.current.hydrateModelDetails(known); });
    expect(result.current.results[0]?.downloadOptions?.[0]?.sizeBytes).toBe(4096);
    const asked = getHfDownloadDetailsMock.mock.calls.length;
    let load!: (value: unknown) => void;
    getHfDownloadDetailsMock.mockReturnValueOnce(new Promise((resolve) => { load = resolve; }));
    await act(async () => { answer({ success: true, answered_from: 'huggingface', models: [live] }); });
    expect(getHfDownloadDetailsMock).toHaveBeenCalledTimes(asked + 1);
    expect(result.current.results[0]?.downloadOptions).toBeUndefined();
    expect(result.current.hydratedRepoIds.has('acme/model-a')).toBe(false);
    await act(async () => { load({ success: true, details: { repoId: 'acme/model-a',
      downloadOptions: [{ quant: 'Q8_0', sizeBytes: 8192 }], totalSizeBytes: 8192 } }); });
    expect(result.current.results[0]?.downloadOptions?.map((option) => option.quant)).toEqual(['Q8_0']);
    expect(getHfDownloadDetailsMock).toHaveBeenCalledTimes(asked + 1);
  });

  it('asks once more, not twice, for details a newer result overtook before it was rendered', async () => {
    let answer!: (value: unknown) => void;
    const loads: Array<(value: unknown) => void> = [];
    const details = (quant: string) => ({ success: true, details: { repoId: 'acme/model-a',
      downloadOptions: [{ quant, sizeBytes: 1 }], totalSizeBytes: 1 } });
    const known = baseRemoteModel({ cached: true, releaseDate: '2026-11-01T00:00:00Z' });
    answerWith([known], () => new Promise((resolve) => { answer = resolve; }));
    getHfDownloadDetailsMock.mockReset().mockImplementation(() => new Promise((resolve) => { loads.push(resolve); }));
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'model' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    await act(async () => { void result.current.hydrateModelDetails(known); });
    // Within one `act` nothing is rendered between the answers.
    await act(async () => {
      answer({ success: true, answered_from: 'huggingface',
        models: [baseRemoteModel({ releaseDate: '2026-12-01T00:00:00Z' })] });
      for (let turn = 0; turn < 10; turn += 1) await Promise.resolve();
      loads[0]?.(details('OLD'));
      for (let turn = 0; turn < 10; turn += 1) await Promise.resolve();
      loads[1]?.(details('NEW'));
      for (let turn = 0; turn < 10; turn += 1) await Promise.resolve();
    });
    expect(loads).toHaveLength(2);
    expect(result.current.results[0]?.downloadOptions?.map((option) => option.quant)).toEqual(['NEW']);
  });

  it.each([0, 1, 2, 3, 4, 8])('does not show details that were asked for before a newer result arrived (%s turns apart)', async (turns) => {
    let answer!: (value: unknown) => void;
    let load!: (value: unknown) => void;
    const known = baseRemoteModel({ cached: true, releaseDate: '2026-11-01T00:00:00Z' });
    answerWith([known], () => new Promise((resolve) => { answer = resolve; }));
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'model' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    const asked = getHfDownloadDetailsMock.mock.calls.length;
    getHfDownloadDetailsMock.mockReturnValueOnce(new Promise((resolve) => { load = resolve; }));
    await act(async () => { void result.current.hydrateModelDetails(known); });
    // Both at once: the newer result is not rendered yet when the details come.
    await act(async () => {
      answer({ success: true, answered_from: 'huggingface',
        models: [baseRemoteModel({ releaseDate: '2026-12-01T00:00:00Z' })] });
      for (let turn = 0; turn < turns; turn += 1) await Promise.resolve();
      load({ success: true, details: { repoId: 'acme/model-a',
      downloadOptions: [{ quant: 'OLD', sizeBytes: 1 }], totalSizeBytes: 1 } });
    });
    expect(getHfDownloadDetailsMock).toHaveBeenCalledTimes(asked + 2);
    expect(result.current.results[0]?.downloadOptions?.[0]?.sizeBytes).toBe(4096);
  });

  it.each(['cleared', 'closed', 'switched to saved details'])('calls off a waiting search when it is %s', async (how) => {
    answerWith([], () => new Promise(() => undefined));
    const { rerender, unmount } = renderHook(
      (props: { searchQuery: string }) => useRemoteModelSearch({ enabled: true, ...props }),
      { initialProps: { searchQuery: 'model' } },
    );
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    const session = (searches()[0]?.[5] as { session: string }).session;
    const calledOff = ['', null, 1, 0, false, { local: 'only', session }];
    expect(searchHfModelsMock).not.toHaveBeenCalledWith(...calledOff);
    if (how === 'closed') unmount();
    else rerender({ searchQuery: how === 'cleared' ? '' : 'cache:model' });
    expect(searchHfModelsMock).toHaveBeenCalledWith(...calledOff);
  });

  it('asks again when the current search was taken for an older one', async () => {
    const live = baseRemoteModel({ repoId: 'acme/live' });
    const answers = [
      { success: true, models: [], answered_from: 'catalog', superseded: true },
      { success: true, models: [live], answered_from: 'huggingface' },
    ];
    answerWith([], () => answers.shift());
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'live' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(searches()).toHaveLength(2);
    expect(result.current.results.map((model) => model.repoId)).toEqual(['acme/live']);
    expect(result.current.isLoading).toBe(false);
  });

  it('says why only known models are shown, and keeps them below a failure', async () => {
    const known = baseRemoteModel({ cached: true });
    answerWith([known], () => ({ success: true, models: [known], answered_from: 'catalog',
      notice: { code: 'offline', message: 'Hugging Face could not be reached.', retry_after_secs: null } }));
    const { result, rerender } = renderHook(
      (props: { searchQuery: string }) => useRemoteModelSearch({ enabled: true, ...props }),
      { initialProps: { searchQuery: 'model' } },
    );
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(result.current.notice).toBe('Hugging Face could not be reached.');
    expect(result.current.error).toBeNull();
    expect(result.current.results).toEqual([known]);

    answerWith([known], () => ({ success: false, models: [], error: 'Refused' }));
    rerender({ searchQuery: 'model-a' });
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(result.current.notice).toBeNull();
    expect(result.current.error).toBe('Refused');
    expect(result.current.results).toEqual([known]);
  });

  it('reuses the backend cache by default and asks it to fetch again only on refresh', async () => {
    const { result } = renderHook(() => useRemoteModelSearch({
      enabled: true,
      searchQuery: 'mistral',
    }));
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    expect(searches()).toEqual([['mistral', null, 25, 0, false, included]]);

    act(() => result.current.refresh());
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    expect(searches()).toHaveLength(2);
    expect(searchHfModelsMock).toHaveBeenLastCalledWith('mistral', null, 25, 0, true, included);

    // The refresh is one request; the next search reuses the cache again.
    act(() => result.current.refresh());
    act(() => result.current.refresh());
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    expect(searches()).toHaveLength(3);
  });

  it('sends an edited query as an ordinary search, not as the refresh asked for the old one', async () => {
    const { result, rerender } = renderHook(
      (props: { searchQuery: string }) => useRemoteModelSearch({ enabled: true, ...props }),
      { initialProps: { searchQuery: 'mistral' } },
    );
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    act(() => result.current.refresh());
    rerender({ searchQuery: 'qwen' });
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    expect(searchHfModelsMock).toHaveBeenLastCalledWith('qwen', null, 25, 0, false, included);
  });

  it('does not refresh the offline cached view, which makes no request upstream', async () => {
    const { result } = renderHook(() => useRemoteModelSearch({
      enabled: true,
      searchQuery: 'mistral',
      source: 'cached',
    }));
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    expect(result.current.canRefresh).toBe(false);
    act(() => result.current.refresh());
    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });
    expect(searchHfModelsMock).toHaveBeenCalledTimes(1);
    expect(searchHfModelsMock).toHaveBeenLastCalledWith('cache:mistral', null, 25, 0);
  });

  it('clears results without searching when the query is blank or the hook is disabled', async () => {
    const { result, rerender } = renderHook(
      (props: { enabled: boolean; searchQuery: string }) => useRemoteModelSearch(props),
      {
        initialProps: {
          enabled: true,
          searchQuery: '   ',
        },
      }
    );

    await flushMicrotasks();

    expect(result.current.results).toEqual([]);
    expect(searchHfModelsMock).not.toHaveBeenCalled();

    rerender({
      enabled: false,
      searchQuery: 'llama',
    });

    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });

    expect(searchHfModelsMock).not.toHaveBeenCalled();
  });

  it('reports an unavailable search API after the debounce window', async () => {
    isApiAvailableMock.mockReturnValue(false);

    const { result } = renderHook(() => useRemoteModelSearch({
      enabled: true,
      searchQuery: 'llama',
    }));

    await act(async () => {
      vi.advanceTimersByTime(300);
      await Promise.resolve();
    });

    expect(result.current.error).toBe('Hugging Face search is unavailable.');
    expect(result.current.results).toEqual([]);
    expect(searchHfModelsMock).not.toHaveBeenCalled();
  });

  it('browses with explicit cached mode, zero hydration and no tree lookup', async () => {
    searchHfModelsMock.mockResolvedValue({ success: true, models: [cachedModel()] });
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: '', source: 'cached' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(searchHfModelsMock).toHaveBeenCalledWith('cache:', null, 25, 0);
    expect(result.current.results[0]?.cachedDiscovery?.freshness).toBe('stale');
    await act(async () => { await result.current.hydrateModelDetails(cachedModel()); });
    expect(getHfDownloadDetailsMock).not.toHaveBeenCalled();
  });

  it('projects token-seen and search-cache records with how they were seen', async () => {
    const tagged = (discovery: Record<string, unknown>) => baseRemoteModel({ modelCard: { pumas_discovery: {
      ...cachedModel().modelCard?.['pumas_discovery'] as Record<string, unknown>, ...discovery,
    } } });
    searchHfModelsMock.mockResolvedValue({ success: true, models: [
      tagged({ source: 'authenticated-hf-detail-cache', seen_with: 'token', visibility_observed: 'private' }),
      tagged({ source: 'hf-search-cache', seen_with: null, visibility_observed: 'unknown', revision_observed: null }),
    ] });
    const { result } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: '', source: 'cached' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(result.current.results.map((model) => model.cachedDiscovery && {
      source: model.cachedDiscovery.source,
      seenWith: model.cachedDiscovery.seenWith,
      visibilityObserved: model.cachedDiscovery.visibilityObserved,
    })).toEqual([
      { source: 'authenticated-hf-detail-cache', seenWith: 'token', visibilityObserved: 'private' },
      { source: 'hf-search-cache', seenWith: null, visibilityObserved: 'unknown' },
    ]);
  });

  it('rejects an unknown cached source or a seen-with tag that contradicts it', async () => {
    for (const discovery of [
      { source: 'provider-spoof' },
      { seen_with: 'someone-else' },
      { seen_with: undefined },
      { source: 'anonymous-hf-detail-cache', seen_with: 'token' },
      { source: 'anonymous-hf-detail-cache', seen_with: null },
      { source: 'authenticated-hf-detail-cache', seen_with: 'anonymous' },
    ]) {
      searchHfModelsMock.mockResolvedValue({ success: true, models: [baseRemoteModel({ modelCard: { pumas_discovery: {
        ...cachedModel().modelCard?.['pumas_discovery'] as Record<string, unknown>, ...discovery,
      } } })] });
      const { result, unmount } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: '', source: 'cached' }));
      await act(async () => { await vi.advanceTimersByTimeAsync(300); });
      expect(result.current.error).toBe('Cached search returned incomplete provenance.');
      unmount();
    }
  });

  it('cancels queued searches and hides results immediately when the source switches', async () => {
    searchHfModelsMock.mockResolvedValue({ success: true, models: [cachedModel()] });
    const { result, rerender } = renderHook((props: { source: RemoteSearchSource; searchQuery: string }) =>
      useRemoteModelSearch({ enabled: true, ...props }), { initialProps: { source: 'cached', searchQuery: 'first' } });
    rerender({ source: 'cached', searchQuery: 'second' });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(searchHfModelsMock).toHaveBeenCalledTimes(1);
    expect(searchHfModelsMock).toHaveBeenCalledWith('cache:second', null, 25, 0);
    expect(result.current.results).toHaveLength(1);
    rerender({ source: 'huggingface', searchQuery: 'second' });
    expect(result.current.results).toEqual([]);
    expect(result.current.isCachedSearch).toBe(false);
  });

  it('ignores a late cached reply after switching to ordinary search', async () => {
    let release!: (value: unknown) => void;
    searchHfModelsMock.mockReturnValueOnce(new Promise((resolve) => { release = resolve; }));
    const { result, rerender } = renderHook((props: { source: RemoteSearchSource }) =>
      useRemoteModelSearch({ enabled: true, searchQuery: 'same', ...props }), { initialProps: { source: 'cached' } });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    rerender({ source: 'huggingface' });
    searchHfModelsMock.mockResolvedValue({ success: true, models: [baseRemoteModel({ name: 'Ordinary result' })] });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    await act(async () => { release({ success: true, models: [cachedModel()] }); });
    expect(result.current.results[0]?.name).toBe('Ordinary result');
    expect(result.current.results[0]?.cachedDiscovery).toBeUndefined();
  });

  it('rejects missing cached provenance and strips spoofed annotations from ordinary results', async () => {
    searchHfModelsMock.mockResolvedValue({ success: true, models: [baseRemoteModel()] });
    const { result, rerender } = renderHook((props: { source: RemoteSearchSource }) =>
      useRemoteModelSearch({ enabled: true, searchQuery: 'same', ...props }), { initialProps: { source: 'cached' } });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(result.current.error).toBe('Cached search returned incomplete provenance.');
    expect(result.current.results).toEqual([]);
    searchHfModelsMock.mockResolvedValue({ success: true, models: [cachedModel()] });
    rerender({ source: 'huggingface' });
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(result.current.results[0]?.cachedDiscovery).toBeUndefined();
  });

  it('recognizes the preserved explicit cache prefix and ignores completion after unmount', async () => {
    let release!: (value: unknown) => void;
    searchHfModelsMock.mockReturnValueOnce(new Promise((resolve) => { release = resolve; }));
    const { result, unmount } = renderHook(() => useRemoteModelSearch({ enabled: true, searchQuery: 'cache:alpha' }));
    await act(async () => { await vi.advanceTimersByTimeAsync(300); });
    expect(result.current.isCachedSearch).toBe(true);
    expect(searchHfModelsMock).toHaveBeenCalledWith('cache:alpha', null, 25, 0);
    unmount();
    await act(async () => { release({ success: true, models: [cachedModel()] }); });
  });

});
