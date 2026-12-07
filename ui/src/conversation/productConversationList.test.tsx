import { act, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CoordinatorListEntryView, ProductConversationListRow } from '../api';
import { notifyProductConversationListMayHaveChanged, subscribeProductConversationsReconciled } from '../notifications';
import {
  __testing,
  retryProductConversationList,
  subscribeTranscriptRowsMayHaveChanged,
  updateProductConversationRows,
  useProductConversationHistory,
  useProductConversationList,
} from './productConversationList';
import {
  productConversationStream,
  type ProductConversationListLifecycle,
  type ProductConversationStreamHandlers,
} from './productConversationStream';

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
    work_in_flight: false,
    attention: null,
  };
}
const closed = (id: string): ProductConversationListRow => ({ ...row(id), lifecycle: { state: 'history' } });
const ids = (rows: readonly ProductConversationListRow[]) => rows.map((r) => r.product_conversation_id);

interface Connection {
  lifecycle: ProductConversationListLifecycle;
  handlers: ProductConversationStreamHandlers;
  closed: boolean;
}

let connections: Connection[] = [];
let sequence = 0;
const latest = () => connections[connections.length - 1]!;
const live = () => connections.filter((connection) => !connection.closed);

function send(
  rows: ProductConversationListRow[],
  { historyCount = 0, coordinator = null }: { historyCount?: number; coordinator?: CoordinatorListEntryView | null } = {},
): void {
  act(() => latest().handlers.onList({
    sequence_id: ++sequence,
    list: { product_conversations: rows, coordinator, history_count: historyCount },
  }));
}

function fail(message: string): void {
  act(() => {
    // The real stream closes itself before it reports.
    latest().closed = true;
    latest().handlers.onError(message);
  });
}

describe('useProductConversationList', () => {
  beforeEach(() => {
    __testing.reset();
    connections = [];
    vi.spyOn(productConversationStream, 'open').mockImplementation((lifecycle, handlers) => {
      const connection: Connection = { lifecycle, handlers, closed: false };
      connections.push(connection);
      return () => { connection.closed = true; };
    });
  });
  afterEach(() => {
    __testing.reset();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('shows and caches the first list, then each list the stream sends', () => {
    const { result } = renderHook(() => useProductConversationList());
    expect(result.current.fresh).toBe(false);
    send([row('a')]);
    expect(ids(result.current.rows)).toEqual(['a']);
    expect(result.current.fresh).toBe(true);
    expect(localStorage.getItem(__testing.cacheKey)).toContain('"a"');
    send([row('b'), row('a')]);
    expect(ids(result.current.rows)).toEqual(['b', 'a']);
  });

  it('hydrates from the cache before the first list arrives', () => {
    localStorage.setItem(__testing.cacheKey, JSON.stringify({ product_conversations: [row('cached')], coordinator: null, history_count: 0 }));
    __testing.resetCachedSnapshotForTests();
    const { result } = renderHook(() => useProductConversationList());
    expect(result.current.fromCache).toBe(true);
    expect(ids(result.current.rows)).toEqual(['cached']);
  });

  it('keeps an uncached list not fresh until the first list arrives, even an empty one', () => {
    const { result } = renderHook(() => useProductConversationList());
    expect([result.current.rows, result.current.fresh, result.current.fromCache]).toEqual([[], false, false]);
    send([]);
    expect([result.current.rows, result.current.fresh, result.current.fromCache]).toEqual([[], true, false]);
  });

  it('keeps the last good rows through a lost stream, and reconnects with growing delays', () => {
    vi.useFakeTimers();
    const { result } = renderHook(() => useProductConversationList());
    send([row('a')]);
    fail('the connection to the server was lost');
    expect(result.current.error).toBe('the connection to the server was lost');
    expect(ids(result.current.rows)).toEqual(['a']);
    expect(live()).toHaveLength(0);

    act(() => { vi.advanceTimersByTime(1_000); });
    expect(live()).toHaveLength(1);
    fail('the connection to the server was lost');
    act(() => { vi.advanceTimersByTime(1_000); });
    expect(live()).toHaveLength(0);
    act(() => { vi.advanceTimersByTime(1_000); });
    expect(live()).toHaveLength(1);

    send([row('b')]);
    expect(result.current.error).toBeNull();
    expect(ids(result.current.rows)).toEqual(['b']);
  });

  it('reports a stream that sends no list in time, and connects again', () => {
    vi.useFakeTimers();
    const { result } = renderHook(() => useProductConversationList());
    act(() => { vi.advanceTimersByTime(15_000); });
    expect(result.current.error).toBe('the server did not answer in time');
    expect(connections[0]!.closed).toBe(true);
    act(() => { vi.advanceTimersByTime(1_000); });
    expect(live()).toHaveLength(1);
  });

  it('connects at once when the browser comes back online', () => {
    vi.useFakeTimers();
    renderHook(() => useProductConversationList());
    fail('the connection to the server was lost');
    expect(live()).toHaveLength(0);
    act(() => { window.dispatchEvent(new Event('online')); });
    expect(live()).toHaveLength(1);
  });

  it('retries by connecting again, and says how the retry ended', () => {
    vi.useFakeTimers();
    const { result } = renderHook(() => useProductConversationList());
    fail('offline');
    act(() => retryProductConversationList());
    expect(result.current.retrying).toBe(true);
    expect(live()).toHaveLength(1);
    fail('offline');
    expect(result.current.retryOutcome).toEqual({ succeeded: false, attempt: 1 });
    act(() => retryProductConversationList());
    send([]);
    expect(result.current.retrying).toBe(false);
    expect(result.current.retryOutcome).toEqual({ succeeded: true, attempt: 2 });
    act(() => { vi.advanceTimersByTime(5_000); });
    expect(result.current.retryOutcome).toBeNull();
  });

  it('shares one connection across consumers, and closes it when the last one leaves', () => {
    const first = renderHook(() => useProductConversationList());
    const second = renderHook(() => useProductConversationList());
    expect(connections).toHaveLength(1);
    send([row('a')]);
    expect(ids(second.result.current.rows)).toEqual(['a']);
    first.unmount();
    expect(latest().closed).toBe(false);
    second.unmount();
    expect(latest().closed).toBe(true);
  });

  it('reads nothing on a revision notification: the stream sends changes', () => {
    vi.useFakeTimers();
    renderHook(() => useProductConversationList());
    act(() => {
      notifyProductConversationListMayHaveChanged();
      vi.runOnlyPendingTimers();
    });
    expect(connections).toHaveLength(1);
  });

  it('reports the listed conversations and the Coordinator on each connection\'s first list only', () => {
    const reconciled: string[][] = [];
    const stop = subscribeProductConversationsReconciled((identities) => reconciled.push([...identities].sort()));
    renderHook(() => useProductConversationList());
    const coordinator = { product_conversation_id: 'coordinator', read_state: { state: 'read' as const } };
    send([row('a')], { coordinator });
    send([row('a'), row('b')], { coordinator });
    expect(reconciled).toEqual([['a', 'coordinator']]);
    stop();
  });

  it('says transcript rows may have changed on each connection\'s first list and when rows say something new about them', () => {
    vi.useFakeTimers();
    const signals = vi.fn();
    const stop = subscribeTranscriptRowsMayHaveChanged(signals);
    renderHook(() => useProductConversationList());
    send([row('a')]);
    expect(signals).toHaveBeenCalledTimes(1);
    send([{ ...row('a'), read_state: { state: 'unread', reason: 'marked' }, cached_pr: null, monitored: true }]);
    expect(signals).toHaveBeenCalledTimes(1);
    send([{ ...row('a'), presentation: { kind: 'state', display_name: 'a', presentation_mode: 'working' } }]);
    expect(signals).toHaveBeenCalledTimes(2);
    const waiting = { kind: 'state' as const, display_name: 'a', presentation_mode: 'needs_action' };
    send([{ ...row('a'), presentation: waiting, attention: 'task_approval' }]);
    send([{ ...row('a'), presentation: waiting, attention: 'question' }]);
    expect(signals).toHaveBeenCalledTimes(4);
    fail('the connection to the server was lost');
    act(() => { vi.advanceTimersByTime(1_000); });
    send([{ ...row('a'), presentation: { kind: 'state', display_name: 'a', presentation_mode: 'working' } }]);
    expect(signals).toHaveBeenCalledTimes(5);
    stop();
  });

  it('applies optimistic updates to every consumer until the next list', () => {
    const first = renderHook(() => useProductConversationList());
    const second = renderHook(() => useProductConversationList());
    send([row('a'), row('b')]);
    act(() => updateProductConversationRows((rows) => rows.filter((r) => r.product_conversation_id !== 'a')));
    expect(ids(first.result.current.rows)).toEqual(['b']);
    expect(ids(second.result.current.rows)).toEqual(['b']);
    send([row('b'), row('c')]);
    expect(ids(first.result.current.rows)).toEqual(['b', 'c']);
  });

  describe('closed conversations', () => {
    const useBoth = ({ wanted }: { wanted: boolean }) => {
      useProductConversationHistory(wanted);
      return useProductConversationList();
    };

    it('are asked for only while something lists them, and counted always', () => {
      const { result, rerender } = renderHook(useBoth, { initialProps: { wanted: false } });
      expect(latest().lifecycle).toBe('open');
      send([row('open')], { historyCount: 1 });
      expect([result.current.historyCount, result.current.historyLoaded]).toEqual([1, false]);

      rerender({ wanted: true });
      expect(latest().lifecycle).toBe('all');
      expect(connections[0]!.closed).toBe(true);
      send([row('open'), closed('closed')], { historyCount: 1 });
      expect(ids(result.current.rows)).toEqual(['open', 'closed']);
      expect([result.current.historyLoaded, result.current.historyFresh]).toEqual([true, true]);

      rerender({ wanted: false });
      expect(latest().lifecycle).toBe('open');
      send([row('open')], { historyCount: 1 });
      expect(ids(result.current.rows)).toEqual(['open', 'closed']);
      expect([result.current.historyLoaded, result.current.historyFresh]).toEqual([true, false]);
    });

    it('stay asked for until the last surface that lists them goes away', () => {
      const first = renderHook(useBoth, { initialProps: { wanted: true } });
      const second = renderHook(useBoth, { initialProps: { wanted: true } });
      expect(live().map((connection) => connection.lifecycle)).toEqual(['all']);
      second.unmount();
      expect(live().map((connection) => connection.lifecycle)).toEqual(['all']);
      first.rerender({ wanted: false });
      expect(live().map((connection) => connection.lifecycle)).toEqual(['open']);
    });

    it('drop out when a full list no longer has them', () => {
      const { result } = renderHook(useBoth, { initialProps: { wanted: true } });
      send([row('open'), closed('closed')], { historyCount: 1 });
      send([row('open')]);
      expect(ids(result.current.rows)).toEqual(['open']);
    });

    it('give way to the open row of the same conversation', () => {
      const { result, rerender } = renderHook(useBoth, { initialProps: { wanted: true } });
      send([row('open'), closed('closed')], { historyCount: 1 });
      rerender({ wanted: false });
      send([row('closed')]);
      expect(result.current.rows.map((r) => r.lifecycle.state)).toEqual(['open']);
    });

    it('survive a reload and an open-only list', () => {
      const first = renderHook(useBoth, { initialProps: { wanted: true } });
      send([row('open'), closed('closed')], { historyCount: 1 });
      first.unmount();
      __testing.resetCachedSnapshotForTests();
      const second = renderHook(useBoth, { initialProps: { wanted: false } });
      expect(ids(second.result.current.rows)).toEqual(['open', 'closed']);
      send([row('open')], { historyCount: 1 });
      expect(ids(second.result.current.rows)).toEqual(['open', 'closed']);
      expect([second.result.current.historyCount, second.result.current.historyLoaded]).toEqual([1, true]);
    });

    it('have an unknown count without a cache, and the cached one after a reload', () => {
      const first = renderHook(useBoth, { initialProps: { wanted: false } });
      expect(first.result.current.historyCount).toBeNull();
      send([row('open')], { historyCount: 7 });
      first.unmount();
      __testing.resetCachedSnapshotForTests();
      const second = renderHook(useBoth, { initialProps: { wanted: false } });
      expect([second.result.current.historyCount, second.result.current.historyLoaded]).toEqual([7, false]);
    });

    it('come from a cache that predates the count', () => {
      localStorage.setItem(__testing.cacheKey, JSON.stringify({
        product_conversations: [row('open'), closed('closed')], coordinator: null,
      }));
      __testing.resetCachedSnapshotForTests();
      const { result } = renderHook(useBoth, { initialProps: { wanted: false } });
      expect([result.current.historyCount, result.current.historyLoaded]).toEqual([1, true]);
    });

    it('have an unknown count when the cache kept no count', () => {
      localStorage.setItem(__testing.cacheKey, JSON.stringify({
        product_conversations: [row('open')], coordinator: null, history_loaded: false,
      }));
      __testing.resetCachedSnapshotForTests();
      const { result } = renderHook(useBoth, { initialProps: { wanted: false } });
      expect([result.current.historyCount, result.current.historyLoaded]).toEqual([null, false]);
    });

    it('change the count when a row is closed or deleted locally', () => {
      const { result } = renderHook(useBoth, { initialProps: { wanted: true } });
      send([row('open'), closed('closed')], { historyCount: 1 });
      act(() => updateProductConversationRows((rows) => rows.map((r) => closed(r.product_conversation_id))));
      expect(result.current.historyCount).toBe(2);
      act(() => updateProductConversationRows(() => []));
      expect(result.current.historyCount).toBe(0);
    });
  });
});
