import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from '../api';
import type { ProductConversationListRow } from '../api';
import { notifyProductConversationListMayHaveChanged } from '../notifications';
import {
  __testing,
  refreshProductConversationList,
  retryProductConversationList,
  updateProductConversationRows,
  useProductConversationHistory,
  useProductConversationList,
} from './productConversationList';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}
function row(id: string): ProductConversationListRow {
  return {
    product_conversation_id: id,
    canonical_route: `/c/${id}`,
    canonical_root: { transcript_row_id: `root-${id}`, slug: id, title: id },
    lifecycle: { state: 'open', close_action: { availability: 'available' } },
    latest_transcript_row_id: `latest-${id}`,
    updated_at: '2026-11-12T00:00:00Z',
    presentation: { kind: 'state', display_name: id, presentation_mode: 'idle' },
    read_state: { state: 'read' },
    cached_pr: null,
    monitored: false,
    question_with_coordinator_since: null,
    attention: null,
  };
}

describe('useProductConversationList', () => {
  beforeEach(() => __testing.reset());
  afterEach(() => {
    __testing.reset();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('loads, caches, and keeps the last good rows when a refresh fails', async () => {
    const list = vi.spyOn(api, 'listProductConversations')
      .mockResolvedValueOnce({ product_conversations: [row('a')], coordinator: null, history_count: 0 });
    const { result } = renderHook(() => useProductConversationList());
    await waitFor(() => expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['a']));
    expect(result.current.fresh).toBe(true);
    expect(localStorage.getItem(__testing.cacheKey)).toContain('"a"');

    list.mockRejectedValueOnce(new Error('offline'));
    await act(() => refreshProductConversationList());
    expect(result.current.error).toBe('offline');
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['a']);
  });

  it('hydrates from the cache before the server answers', async () => {
    localStorage.setItem(__testing.cacheKey, JSON.stringify({ product_conversations: [row('cached')], coordinator: null, history_count: 0 }));
    __testing.resetCachedSnapshotForTests();
    vi.spyOn(api, 'listProductConversations').mockReturnValue(new Promise(() => {}));
    const { result } = renderHook(() => useProductConversationList());
    expect(result.current.fromCache).toBe(true);
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['cached']);
  });

  it('keeps an uncached initial list not fresh until the empty server response succeeds', async () => {
    const request = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    vi.spyOn(api, 'listProductConversations').mockReturnValue(request.promise);

    const { result } = renderHook(() => useProductConversationList());
    expect(result.current.rows).toEqual([]);
    expect(result.current.fresh).toBe(false);
    expect(result.current.fromCache).toBe(false);

    await act(async () => request.resolve({ product_conversations: [], coordinator: null, history_count: 0 }));
    expect(result.current.rows).toEqual([]);
    expect(result.current.fresh).toBe(true);
    expect(result.current.fromCache).toBe(false);
  });

  it('keeps an initial failure and its unverified provenance until a refresh succeeds', async () => {
    const retry = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const list = vi.spyOn(api, 'listProductConversations')
      .mockRejectedValueOnce(new Error('offline'))
      .mockReturnValueOnce(retry.promise);
    const { result } = renderHook(() => useProductConversationList());

    await waitFor(() => expect(result.current.error).toBe('offline'));
    expect(result.current.fresh).toBe(false);
    expect(result.current.fromCache).toBe(false);

    let retryPromise!: Promise<void>;
    act(() => { retryPromise = refreshProductConversationList(); });
    expect(result.current.error).toBe('offline');
    expect(result.current.fresh).toBe(false);
    expect(result.current.fromCache).toBe(false);
    expect(list).toHaveBeenCalledTimes(2);

    await act(async () => {
      retry.resolve({ product_conversations: [], coordinator: null, history_count: 0 });
      await retryPromise;
    });
    expect(result.current.error).toBeNull();
    expect(result.current.fresh).toBe(true);
    expect(result.current.rows).toEqual([]);
  });

  it('coalesces passive revision notifications during a slow fetch into one latest follow-up', async () => {
    vi.useFakeTimers();
    const first = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const followUp = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const list = vi.spyOn(api, 'listProductConversations')
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(followUp.promise);
    const { result } = renderHook(() => useProductConversationList());
    expect(list).toHaveBeenCalledTimes(1);

    const signal = list.mock.calls[0]![0] as AbortSignal;
    for (let revision = 0; revision < 3; revision += 1) {
      act(() => { notifyProductConversationListMayHaveChanged(); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(list).toHaveBeenCalledTimes(1);
      expect(signal.aborted).toBe(false);
    }

    const latestRename = row('renamed-latest');
    await act(async () => first.resolve({ product_conversations: [row('slow-old')], coordinator: null, history_count: 0 }));
    expect(list).toHaveBeenCalledTimes(2);
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['slow-old']);

    await act(async () => followUp.resolve({ product_conversations: [latestRename], coordinator: null, history_count: 0 }));
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['renamed-latest']);
    expect(list).toHaveBeenCalledTimes(2);
  });

  it('runs a queued invalidation after initial failure without publishing false empty success', async () => {
    vi.useFakeTimers();
    const first = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const followUp = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const list = vi.spyOn(api, 'listProductConversations')
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(followUp.promise);
    const { result } = renderHook(() => useProductConversationList());
    act(() => { notifyProductConversationListMayHaveChanged(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    await act(async () => first.reject(new Error('offline')));
    expect(list).toHaveBeenCalledTimes(2);
    expect(result.current.fresh).toBe(false);
    expect(result.current.fromCache).toBe(false);
    expect(result.current.error).toBe('offline');
    await act(async () => followUp.resolve({ product_conversations: [row('recovered')], coordinator: null, history_count: 0 }));
    expect(result.current.fresh).toBe(true);
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['recovered']);
  });

  it('keeps timeout failures visible during repeated passive retries until a request succeeds', async () => {
    vi.useFakeTimers();
    const recovery = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const hungRequest = (signal?: AbortSignal) => new Promise<never>((_resolve, reject) => {
      signal?.addEventListener('abort', () => reject(new DOMException('signal is aborted without reason', 'AbortError')), { once: true });
    });
    const list = vi.spyOn(api, 'listProductConversations')
      .mockImplementationOnce(hungRequest)
      .mockImplementationOnce(hungRequest)
      .mockReturnValueOnce(recovery.promise);
    const { result } = renderHook(() => useProductConversationList());
    const invalidations = window.setInterval(notifyProductConversationListMayHaveChanged, 5_000);
    await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
    expect(list).toHaveBeenCalledTimes(2);
    expect(result.current.error).toBe('the server did not answer in time');
    expect(result.current.fresh).toBe(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
    window.clearInterval(invalidations);
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(list).toHaveBeenCalledTimes(3);
    expect(result.current.error).toBe('the server did not answer in time');
    expect(result.current.fresh).toBe(false);
    await act(async () => recovery.resolve({ product_conversations: [], coordinator: null, history_count: 0 }));
    expect(result.current.error).toBeNull();
    expect(result.current.fresh).toBe(true);
    expect(result.current.rows).toEqual([]);
  });

  it.each(['rename', 'delete'] as const)('retains acknowledged %s rows and cache when a pre-mutation response arrives and reconciliation fails', async (mutation) => {
    vi.useFakeTimers();
    const original = row('original');
    const renamed: ProductConversationListRow = {
      ...original,
      canonical_route: '/c/renamed',
      canonical_root: { ...original.canonical_root, slug: 'renamed', title: 'Renamed' },
    };
    const expected = mutation === 'rename' ? [renamed] : [];
    const initial = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const stale = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const list = vi.spyOn(api, 'listProductConversations')
      .mockReturnValueOnce(initial.promise)
      .mockReturnValueOnce(stale.promise)
      .mockRejectedValueOnce(new Error('reconciliation offline'));
    const { result } = renderHook(() => useProductConversationList());
    await act(async () => initial.resolve({ product_conversations: [original], coordinator: null, history_count: 0 }));
    expect(result.current.rows).toEqual([original]);
    let pending!: Promise<void>;
    act(() => { pending = refreshProductConversationList(); });
    const signal = list.mock.calls[1]![0] as AbortSignal;
    act(() => {
      updateProductConversationRows(() => expected);
      notifyProductConversationListMayHaveChanged();
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(result.current.rows).toEqual(expected);
    expect(signal.aborted).toBe(false);
    await act(async () => {
      stale.resolve({ product_conversations: [original], coordinator: null, history_count: 0 });
      await pending;
    });
    expect(list).toHaveBeenCalledTimes(3);
    expect(result.current.error).toBe('reconciliation offline');
    expect(result.current.rows).toEqual(expected);
    expect(JSON.parse(localStorage.getItem(__testing.cacheKey)!).product_conversations).toEqual(expected);
  });

  it('keeps stale superseded request failures and finalizers from replacing a newer success', async () => {
    const stale = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const current = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const list = vi.spyOn(api, 'listProductConversations')
      .mockReturnValueOnce(stale.promise)
      .mockReturnValueOnce(current.promise);
    const { result } = renderHook(() => useProductConversationList());
    expect(list).toHaveBeenCalledTimes(1);

    let newerPromise!: Promise<void>;
    act(() => { newerPromise = refreshProductConversationList(); });
    expect(list).toHaveBeenCalledTimes(2);
    await act(async () => {
      current.resolve({ product_conversations: [row('newer')], coordinator: null, history_count: 0 });
      await newerPromise;
    });
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['newer']);
    expect(result.current.error).toBeNull();

    await act(async () => stale.reject(new Error('stale failure')));
    expect(result.current.rows.map((r) => r.product_conversation_id)).toEqual(['newer']);
    expect(result.current.error).toBeNull();
    expect(list).toHaveBeenCalledTimes(2);
  });

  it('shares one initial request across concurrent list consumers', async () => {
    const request = deferred<{ product_conversations: ProductConversationListRow[]; coordinator: null, history_count: 0 }>();
    const list = vi.spyOn(api, 'listProductConversations').mockReturnValue(request.promise);
    const first = renderHook(() => useProductConversationList());
    const second = renderHook(() => useProductConversationList());
    expect(list).toHaveBeenCalledTimes(1);

    first.unmount();
    const remounted = renderHook(() => useProductConversationList());
    expect(list).toHaveBeenCalledTimes(1);
    await act(async () => request.resolve({ product_conversations: [row('shared')], coordinator: null, history_count: 0 }));
    expect(second.result.current.rows.map((r) => r.product_conversation_id)).toEqual(['shared']);
    expect(remounted.result.current.rows.map((r) => r.product_conversation_id)).toEqual(['shared']);
  });

  it('applies optimistic updates to every consumer', async () => {
    vi.spyOn(api, 'listProductConversations').mockResolvedValue({ product_conversations: [row('a'), row('b')], coordinator: null, history_count: 0 });
    const first = renderHook(() => useProductConversationList());
    const second = renderHook(() => useProductConversationList());
    await waitFor(() => expect(first.result.current.rows).toHaveLength(2));
    act(() => updateProductConversationRows((rows) => rows.filter((r) => r.product_conversation_id !== 'a')));
    expect(first.result.current.rows.map((r) => r.product_conversation_id)).toEqual(['b']);
    expect(second.result.current.rows.map((r) => r.product_conversation_id)).toEqual(['b']);
  });

  it('hands a retry to the refresh that supersedes it, and ends it when one answers', async () => {
    const list = vi.spyOn(api, 'listProductConversations').mockRejectedValueOnce(new Error('offline'));
    const { result } = renderHook(() => useProductConversationList());
    await waitFor(() => expect(result.current.error).toBe('offline'));
    expect(result.current.retrying).toBe(false);

    const first = deferred<Awaited<ReturnType<typeof api.listProductConversations>>>();
    const second = deferred<Awaited<ReturnType<typeof api.listProductConversations>>>();
    list.mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    act(() => { retryProductConversationList(); retryProductConversationList(); });
    expect(list).toHaveBeenCalledTimes(2);
    act(() => { void refreshProductConversationList(); });
    await act(async () => first.reject(new Error('aborted')));
    expect([result.current.retrying, result.current.error]).toEqual([true, 'offline']);

    await act(async () => second.reject(new Error('still offline')));
    expect([result.current.retrying, result.current.error]).toEqual([false, 'still offline']);
    const failed = result.current.retryOutcome;
    expect(failed?.succeeded).toBe(false);

    list.mockResolvedValueOnce({ product_conversations: [], coordinator: null, history_count: 0 });
    act(() => { retryProductConversationList(); });
    await waitFor(() => expect([result.current.retrying, result.current.error]).toEqual([false, null]));
    expect(result.current.retryOutcome?.succeeded).toBe(true);
    expect(result.current.retryOutcome?.attempt).not.toBe(failed?.attempt);

    const succeeded = result.current.retryOutcome;
    list.mockResolvedValueOnce({ product_conversations: [], coordinator: null, history_count: 0 });
    await act(() => refreshProductConversationList());
    expect(result.current.retryOutcome).toBe(succeeded);
    list.mockRejectedValueOnce(new Error('offline again'));
    await act(() => refreshProductConversationList());
    expect(result.current.retryOutcome).toBeNull();
  });

  it('stops saying a retry succeeded after a few seconds, unless a newer retry has', async () => {
    vi.useFakeTimers();
    const answer = { product_conversations: [], coordinator: null, history_count: 0 };
    vi.spyOn(api, 'listProductConversations').mockRejectedValueOnce(new Error('offline')).mockResolvedValue(answer);
    const { result } = renderHook(() => useProductConversationList());
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    const retry = () => act(async () => { retryProductConversationList(); await vi.advanceTimersByTimeAsync(0); });
    const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

    await retry();
    await wait(3_000);
    expect(result.current.retryOutcome?.succeeded).toBe(true);
    await retry();
    await wait(3_000);
    expect(result.current.retryOutcome?.succeeded).toBe(true);
    await wait(2_000);
    expect(result.current.retryOutcome).toBeNull();
    expect(result.current.error).toBeNull();
  });

  it('keeps the failure shown through a refresh the user did not ask for', async () => {
    const list = vi.spyOn(api, 'listProductConversations').mockRejectedValueOnce(new Error('offline'));
    const { result } = renderHook(() => useProductConversationList());
    await waitFor(() => expect(result.current.error).toBe('offline'));
    const pending = deferred<Awaited<ReturnType<typeof api.listProductConversations>>>();
    list.mockReturnValueOnce(pending.promise);
    act(() => { void refreshProductConversationList(); });
    expect([result.current.error, result.current.retrying, result.current.retryOutcome]).toEqual(['offline', false, null]);
    await act(async () => pending.resolve({ product_conversations: [], coordinator: null, history_count: 0 }));
    expect(result.current.error).toBeNull();
  });

  describe('closed conversations', () => {
    const closed = (id: string): ProductConversationListRow => ({ ...row(id), lifecycle: { state: 'history' } });
    const serve = () => vi.spyOn(api, 'listProductConversations').mockImplementation(async (_signal, lifecycle) => ({
      product_conversations: lifecycle === 'all' ? [row('open'), closed('closed')] : [row('open')],
      coordinator: null, history_count: 1,
    }));
    const useBoth = ({ wanted }: { wanted: boolean }) => {
      useProductConversationHistory(wanted);
      return useProductConversationList();
    };
    const ids = (rows: readonly ProductConversationListRow[]) => rows.map((r) => r.product_conversation_id);

    it('are requested only while something lists them, and counted always', async () => {
      const list = serve();
      const { result, rerender } = renderHook(useBoth, { initialProps: { wanted: false } });
      await waitFor(() => expect(result.current.fresh).toBe(true));
      expect(ids(result.current.rows)).toEqual(['open']);
      expect([result.current.historyCount, result.current.historyLoaded]).toEqual([1, false]);

      rerender({ wanted: true });
      await waitFor(() => expect(result.current.historyLoaded).toBe(true));
      expect(ids(result.current.rows)).toEqual(['open', 'closed']);

      await act(() => refreshProductConversationList());
      expect(list.mock.lastCall![1]).toBe('all');

      rerender({ wanted: false });
      await act(() => refreshProductConversationList());
      expect(list.mock.lastCall![1]).toBe('open');
      expect(ids(result.current.rows)).toEqual(['open', 'closed']);
      expect([result.current.historyLoaded, result.current.historyFresh]).toEqual([true, false]);
    });

    it('stay requested until the last surface that lists them goes away', async () => {
      const list = serve();
      const first = renderHook(useBoth, { initialProps: { wanted: true } });
      const second = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(first.result.current.historyLoaded).toBe(true));
      second.unmount();
      await act(() => refreshProductConversationList());
      expect(list.mock.lastCall![1]).toBe('all');
      first.rerender({ wanted: false });
      await act(() => refreshProductConversationList());
      expect(list.mock.lastCall![1]).toBe('open');
    });

    it('are requested again when an open-only request was already in flight', async () => {
      const list = serve();
      const { result, rerender } = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(result.current.historyLoaded).toBe(true));
      rerender({ wanted: false });
      const pending = deferred<Awaited<ReturnType<typeof api.listProductConversations>>>();
      list.mockImplementationOnce(() => pending.promise);
      act(() => { void refreshProductConversationList(); });
      rerender({ wanted: true });
      pending.resolve({ product_conversations: [row('open')], coordinator: null, history_count: 1 });
      await waitFor(() => expect(list.mock.lastCall![1]).toBe('all'));
      await waitFor(() => expect(ids(result.current.rows)).toEqual(['open', 'closed']));
      expect(result.current.historyLoaded).toBe(true);
    });

    const reload = () => { __testing.resetCachedSnapshotForTests(); };

    it('survive a reload and an open-only answer, offline too', async () => {
      const list = serve();
      const first = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(first.result.current.historyFresh).toBe(true));
      first.rerender({ wanted: false });
      await act(() => refreshProductConversationList());
      first.unmount();
      reload();
      list.mockRejectedValue(new Error('offline'));
      const second = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(second.result.current.error).toBe('offline'));
      expect(ids(second.result.current.rows)).toEqual(['open', 'closed']);
      expect([second.result.current.historyCount, second.result.current.historyLoaded, second.result.current.historyFresh])
        .toEqual([1, true, false]);
    });

    it('have an unknown count without a cache and the cached one after a reload', async () => {
      const pending = deferred<Awaited<ReturnType<typeof api.listProductConversations>>>();
      vi.spyOn(api, 'listProductConversations').mockReturnValue(pending.promise);
      const first = renderHook(useBoth, { initialProps: { wanted: false } });
      expect(first.result.current.historyCount).toBeNull();
      await act(async () => pending.resolve({ product_conversations: [row('open')], coordinator: null, history_count: 7 }));
      first.unmount();
      reload();
      vi.spyOn(api, 'listProductConversations').mockReturnValue(new Promise(() => {}));
      const second = renderHook(useBoth, { initialProps: { wanted: false } });
      expect([second.result.current.historyCount, second.result.current.historyLoaded]).toEqual([7, false]);
    });

    it('come from a cache that predates the count', () => {
      localStorage.setItem(__testing.cacheKey, JSON.stringify({
        product_conversations: [row('open'), closed('closed')], coordinator: null,
      }));
      reload();
      vi.spyOn(api, 'listProductConversations').mockReturnValue(new Promise(() => {}));
      const { result } = renderHook(useBoth, { initialProps: { wanted: false } });
      expect([result.current.historyCount, result.current.historyLoaded]).toEqual([1, true]);
    });

    it('have an unknown count when the cache kept no count', () => {
      localStorage.setItem(__testing.cacheKey, JSON.stringify({
        product_conversations: [row('open')], coordinator: null, history_loaded: false,
      }));
      reload();
      vi.spyOn(api, 'listProductConversations').mockReturnValue(new Promise(() => {}));
      const { result } = renderHook(useBoth, { initialProps: { wanted: false } });
      expect([result.current.historyCount, result.current.historyLoaded]).toEqual([null, false]);
    });

    it('drop out when a full answer no longer lists them', async () => {
      const list = serve();
      const { result } = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(ids(result.current.rows)).toEqual(['open', 'closed']));
      list.mockResolvedValue({ product_conversations: [row('open')], coordinator: null, history_count: 0 });
      await act(() => refreshProductConversationList());
      expect(ids(result.current.rows)).toEqual(['open']);
    });

    it('give way to the open row of the same conversation', async () => {
      const list = serve();
      const { result, rerender } = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(result.current.historyFresh).toBe(true));
      rerender({ wanted: false });
      list.mockResolvedValue({ product_conversations: [row('closed')], coordinator: null, history_count: 0 });
      await act(() => refreshProductConversationList());
      expect(result.current.rows.map((r) => r.lifecycle.state)).toEqual(['open']);
    });

    it('change the count when a row is closed or deleted locally', async () => {
      serve();
      const { result } = renderHook(useBoth, { initialProps: { wanted: true } });
      await waitFor(() => expect(result.current.historyLoaded).toBe(true));
      act(() => updateProductConversationRows((rows) => rows.map((r) => closed(r.product_conversation_id))));
      expect(result.current.historyCount).toBe(2);
      act(() => updateProductConversationRows(() => []));
      expect(result.current.historyCount).toBe(0);
    });
  });
});
