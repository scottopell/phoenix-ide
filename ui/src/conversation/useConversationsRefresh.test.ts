import { afterEach, describe, it, expect, vi, beforeEach } from 'vitest';
import { ConversationStore } from './ConversationStore';

// Defer-resolving mocks so the test can interleave a second `refreshOnce`
// call while the first is still in flight.
let activePromises: Array<{
  resolve: (rows: unknown[]) => void;
  reject: (err: unknown) => void;
}> = [];

function makeDeferred() {
  let resolve!: (rows: unknown[]) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<unknown[]>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const listConversations = vi.fn((): Promise<unknown[]> => {
  const d = makeDeferred();
  activePromises.push({ resolve: d.resolve, reject: d.reject });
  return d.promise;
});
const listArchivedConversations = vi.fn(
  (): Promise<unknown[]> => Promise.resolve([]),
);

vi.mock('../api', () => ({
  api: {
    listConversations: () => listConversations(),
    listArchivedConversations: () => listArchivedConversations(),
  },
}));

vi.mock('../cache', () => ({
  cacheDB: {
    getAllConversations: vi.fn(() => Promise.resolve([])),
    syncConversations: vi.fn(() => Promise.resolve()),
    putConversation: vi.fn(() => Promise.resolve()),
  },
}));

// Imported after mocks are registered.
import { cacheDB } from '../cache';
import { __testing } from './useConversationsRefresh';

async function flushMicrotasks() {
  // Two ticks: one for the cache promise, one for the api promise chain.
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

describe('refreshOnce coalescing (REQ-SIDEBAR-CREATE-TRAILING)', () => {
  beforeEach(() => {
    activePromises = [];
    listConversations.mockClear();
    listArchivedConversations.mockClear();
  });

  it('drops nothing: poke during in-flight schedules exactly one trailing re-fire', async () => {
    const store = new ConversationStore();

    // Kick off first refresh — leaves listConversations promise pending.
    const first = __testing.refreshOnce(store);
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(1);

    // Three pokes while the first is still in flight should collapse to
    // a single trailing re-fire — not three more, not zero.
    void __testing.refreshOnce(store);
    void __testing.refreshOnce(store);
    void __testing.refreshOnce(store);
    await flushMicrotasks();
    // No new network calls yet — still gated by __refreshInFlight.
    expect(listConversations).toHaveBeenCalledTimes(1);

    // Resolve the first call. The trailing re-fire should now run and
    // make exactly one additional listConversations call.
    activePromises[0]!.resolve([]);
    await first;
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(2);

    // Resolve the trailing call's promise so we don't leak a pending
    // promise into the next test.
    activePromises[1]!.resolve([]);
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(2);
  });

  it('no poke during in-flight => no trailing re-fire', async () => {
    const store = new ConversationStore();

    const first = __testing.refreshOnce(store);
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(1);

    activePromises[0]!.resolve([]);
    await first;
    await flushMicrotasks();
    // No second call — the pending flag was never set.
    expect(listConversations).toHaveBeenCalledTimes(1);
  });

  it('await refresh() waits for the trailing re-fire that observed the poke', async () => {
    // Regression for PR #68 review (Copilot bot): callers awaiting a
    // poked refresh must not see their await resolve before the
    // reconcile that included their poke has actually run. Without
    // this, `await refreshConversations(); /* read store */` could
    // observe pre-mutation state.
    const store = new ConversationStore();

    const first = __testing.refreshOnce(store);
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(1);

    // Poke during in-flight. Await the returned promise.
    let pokeResolved = false;
    const pokeAwait = __testing.refreshOnce(store).then(() => {
      pokeResolved = true;
    });

    // Resolve the in-flight call. The trailing re-fire kicks off but
    // its listConversations promise is itself pending — the poke's
    // await must NOT resolve yet.
    activePromises[0]!.resolve([]);
    await first;
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(2);
    expect(pokeResolved).toBe(false);

    // Resolve the trailing call. Now the poke's await resolves.
    activePromises[1]!.resolve([]);
    await pokeAwait;
    expect(pokeResolved).toBe(true);
  });

  it('all concurrent pokes share one trailing re-fire promise', async () => {
    const store = new ConversationStore();

    const first = __testing.refreshOnce(store);
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(1);

    const pokeA = __testing.refreshOnce(store);
    const pokeB = __testing.refreshOnce(store);
    const pokeC = __testing.refreshOnce(store);

    activePromises[0]!.resolve([]);
    await first;
    await flushMicrotasks();
    expect(listConversations).toHaveBeenCalledTimes(2);

    // All three pokes resolve when the single trailing re-fire ends.
    activePromises[1]!.resolve([]);
    await Promise.all([pokeA, pokeB, pokeC]);
    expect(listConversations).toHaveBeenCalledTimes(2);
  });
});

describe('archived rows between polls', () => {
  const row = (id: string) => ({ id, slug: id, updated_at: '2026-11-01T00:00:00Z', archived: false });
  const gone = { ...row('old'), archived: true };
  const serve = (active: unknown[], archived: unknown[] = [gone]) => {
    listConversations.mockImplementation(() => Promise.resolve(active));
    listArchivedConversations.mockImplementation(() => Promise.resolve(archived));
  };
  const reads = () => listArchivedConversations.mock.calls.length;
  let store: ConversationStore;

  beforeEach(async () => {
    vi.useFakeTimers();
    store = new ConversationStore();
    serve([row('a'), row('b')]);
    listArchivedConversations.mockClear();
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(1);
    vi.mocked(cacheDB.syncConversations).mockClear();
  });
  afterEach(() => {
    vi.useRealTimers();
    listConversations.mockImplementation(() => {
      const d = makeDeferred();
      activePromises.push({ resolve: d.resolve, reject: d.reject });
      return d.promise;
    });
    listArchivedConversations.mockImplementation(() => Promise.resolve([]));
  });

  it('reuses them for a minute of polls and keeps them in the cache', async () => {
    for (let poll = 0; poll < 11; poll += 1) {
      vi.advanceTimersByTime(5_000);
      await __testing.refreshOnce(store, 'changed');
    }
    expect(reads()).toBe(1);
    expect(vi.mocked(cacheDB.syncConversations).mock.lastCall![0].map((c) => c.id)).toEqual(['a', 'b', 'old']);
    vi.advanceTimersByTime(5_000);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(2);
  });

  it('rereads them when an active row disappears', async () => {
    serve([row('a')], [gone, { ...row('b'), archived: true, updated_at: '2026-11-02T00:00:00Z' }]);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(2);
    expect(store.getSnapshot('b').conversation?.archived).toBe(true);
  });

  it('retries on the next poll when that reread fails', async () => {
    serve([row('a')]);
    listArchivedConversations.mockImplementation(() => Promise.reject(new Error('offline')));
    await __testing.refreshOnce(store, 'changed');
    serve([row('a')]);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(3);
  });

  it('reads active rows before archived ones', async () => {
    const order: string[] = [];
    listConversations.mockImplementation(async () => { order.push('active'); await Promise.resolve(); order.push('active answered'); return []; });
    listArchivedConversations.mockImplementation(async () => { order.push('archived'); return []; });
    await __testing.refreshOnce(store);
    expect(order).toEqual(['active', 'active answered', 'archived']);
  });

  it('shows active rows while archived ones are still being read', async () => {
    const pending = makeDeferred();
    listConversations.mockImplementation(() => Promise.resolve([{ ...row('a'), updated_at: '2026-11-02T00:00:00Z' }]));
    listArchivedConversations.mockImplementation(() => pending.promise);
    const refresh = __testing.refreshOnce(store);
    await flushMicrotasks();
    expect(store.getSnapshot('a').conversation?.updated_at).toBe('2026-11-02T00:00:00Z');
    pending.reject(new Error('offline'));
    await refresh;
    expect(store.getSnapshot('a').conversation?.updated_at).toBe('2026-11-02T00:00:00Z');
  });

  it.each(['full', 'changed'] as const)('looks again on the next poll when a %s refresh found a row in neither answer', async (kind) => {
    serve([row('a')], [gone]);
    await __testing.refreshOnce(store, kind);
    expect(reads()).toBe(2);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(3);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(3);
  });

  it.each(['fails', 'is skipped offline'])('finishes a full refresh on the next poll when it %s', async (how) => {
    const onLine = vi.spyOn(navigator, 'onLine', 'get').mockReturnValue(how === 'fails');
    listConversations.mockImplementation(() => Promise.reject(new Error('offline')));
    await __testing.refreshOnce(store);
    onLine.mockRestore();
    expect(reads()).toBe(1);
    serve([row('a'), row('b')], []);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(2);
    expect(vi.mocked(cacheDB.syncConversations).mock.lastCall![0].map((c) => c.id)).toEqual(['a', 'b']);
  });

  it('rereads them when the clock was set back', async () => {
    vi.setSystemTime(Date.now() - 1);
    await __testing.refreshOnce(store, 'changed');
    expect(reads()).toBe(2);
  });

  it('does not put an older cached row back over a newer one', async () => {
    vi.mocked(cacheDB.getAllConversations).mockClear();
    vi.mocked(cacheDB.getAllConversations).mockResolvedValueOnce([
      { ...gone, cached_pr: { number: 1 } },
    ] as unknown as Awaited<ReturnType<typeof cacheDB.getAllConversations>>);
    store.upsertSnapshot('old', {
      ...gone, cached_pr: { number: 2 },
    } as unknown as Parameters<typeof store.upsertSnapshot>[1]);
    await __testing.refreshOnce(store, 'changed');
    expect(store.getSnapshot('old').conversation?.cached_pr).toEqual({ number: 2 });
    expect(cacheDB.getAllConversations).not.toHaveBeenCalled();
    vi.mocked(cacheDB.getAllConversations).mockReset();
    vi.mocked(cacheDB.getAllConversations).mockResolvedValue([]);
  });

  it('does not keep a row archived once it is active again', async () => {
    serve([row('a'), row('b'), row('old')]);
    await __testing.refreshOnce(store, 'changed');
    expect(vi.mocked(cacheDB.syncConversations).mock.lastCall![0].map((c) => [c.id, c.archived])).toEqual([
      ['a', false], ['b', false], ['old', false],
    ]);
  });

  it('rereads them for every other refresh, including one queued behind a poll', async () => {
    await __testing.refreshOnce(store);
    expect(reads()).toBe(2);
    const poll = __testing.refreshOnce(store, 'changed');
    const queued = [__testing.refreshOnce(store, 'changed'), __testing.refreshOnce(store), __testing.refreshOnce(store, 'changed')];
    await Promise.all([poll, ...queued]);
    expect(reads()).toBe(3);
  });
});
