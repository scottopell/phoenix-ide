// Tests for useConversationsRefresh side-effect surface.
//
// REQ-VS-014: the hard-delete cascade must clear the per-conversation
// last-viewer storage entry. Without this, slug-keyed entries accumulate
// for conversations the user has explicitly removed; if the server ever
// recycles a slug, an orphan entry would silently restore a viewer under
// the wrong conversation.

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { cleanup, render, act, waitFor } from '@testing-library/react';
import { useContext } from 'react';
import {
  ConversationProvider,
  ConversationStore,
} from './';
import { useConversationsRefresh } from './useConversationsRefresh';
import { ConversationContext } from './ConversationContext';
import { DraftContext } from './DraftContext';
import type { DraftStore } from './DraftStore';
import {
  getLastViewer,
  setLastViewer,
} from '../storage/lastViewerStorage';
import { terminalPaneStorageKey } from '../storage/terminalPaneStorage';
import { api, type Conversation, type ProductConversationListRow } from '../api';
import { sendListAgain } from './productConversationStreamDouble';
import {
  subscribeProductConversationListRevision,
  subscribeProductConversationSnapshotChanged,
} from '../notifications';

// The polling refresh tries to call api.listConversations on mount.
// No-op so the test isolates the hard-delete listener.
vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api');
  return {
    ...actual,
    api: {
      ...actual.api,
      listConversations: vi.fn(() => Promise.resolve([])),
      listArchivedConversations: vi.fn(() => Promise.resolve([])),
      listProductConversations: vi.fn(() => Promise.resolve({ product_conversations: [] })),
    },
  };
});

vi.mock('../cache', () => ({
  cacheDB: {
    getAllConversations: vi.fn(() => Promise.resolve([])),
    syncConversations: vi.fn(() => Promise.resolve()),
    putConversation: vi.fn(() => Promise.resolve()),
  },
}));

function makeConv(slug: string, id: string): Conversation {
  return {
    id,
    slug,
    model: 'claude-3-5-sonnet',
    cwd: '/repo',
    created_at: '2024-01-01T00:00:00Z',
    updated_at: '2024-06-01T00:00:00Z',
    message_count: 0,
    archived: false,
  } as Conversation;
}

function CaptureStore({
  onStore,
}: {
  onStore: (s: ConversationStore) => void;
}) {
  const store = useContext(ConversationContext);
  if (store) onStore(store);
  return null;
}

describe('useConversationsRefreshDriver requests', () => {
  const active = vi.mocked(api.listConversations);
  const archived = vi.mocked(api.listArchivedConversations);
  const products = vi.mocked(api.listProductConversations);
  const counts = () => [active.mock.calls.length, archived.mock.calls.length];
  const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  const listRow = (id: string, overrides: Partial<ProductConversationListRow> = {}): ProductConversationListRow => ({
    product_conversation_id: id,
    canonical_route: `/c/${id}`,
    canonical_root: { transcript_row_id: `root-${id}`, slug: id, title: id },
    lifecycle: { state: 'open', close_action: { availability: 'available' } },
    latest_transcript_row_id: `root-${id}`,
    updated_at: '2026-12-01T00:00:00Z',
    presentation: { kind: 'state', display_name: id, presentation_mode: 'idle' },
    read_state: { state: 'read' },
    cached_pr: null,
    monitored: false,
    question_with_coordinator_since: null,
    work_in_flight: false,
    attention: null,
    ...overrides,
  });
  const serveList = (rows: ProductConversationListRow[]) => {
    products.mockImplementation(() => Promise.resolve({ product_conversations: rows, coordinator: null, history_count: 0 }));
  };
  let refresh: () => Promise<void>;

  function Capture() {
    refresh = useConversationsRefresh().refresh;
    return null;
  }

  beforeEach(async () => {
    vi.useFakeTimers();
    active.mockClear();
    archived.mockClear();
    serveList([listRow('a')]);
    render(<ConversationProvider><Capture /></ConversationProvider>);
    await advance(0);
    // The initial load, then a read for the list stream's first list,
    // which reuses the archived rows just read.
    expect(counts()).toEqual([2, 1]);
  });
  afterEach(async () => {
    cleanup();
    await vi.runOnlyPendingTimersAsync();
    vi.restoreAllMocks();
    active.mockImplementation(() => Promise.resolve([]));
    archived.mockImplementation(() => Promise.resolve([]));
    products.mockImplementation(() => Promise.resolve({ product_conversations: [], coordinator: null, history_count: 0 }));
    vi.useRealTimers();
  });

  it('reads nothing on a timer', async () => {
    await advance(120_000);
    expect(counts()).toEqual([2, 1]);
  });

  it('reads nothing when a list changes only what it says about reading, PRs or watching', async () => {
    serveList([listRow('a', { read_state: { state: 'unread', reason: 'new_activity' }, monitored: true, updated_at: '2026-12-02T00:00:00Z' })]);
    await act(async () => { await sendListAgain(); });
    await advance(0);
    expect(counts()).toEqual([2, 1]);
  });

  it.each([
    ['a new conversation', [listRow('a'), listRow('b')]],
    ['a continuation', [listRow('a', { latest_transcript_row_id: 'successor-a' })]],
    ['a rename', [listRow('a', { canonical_root: { transcript_row_id: 'root-a', slug: 'renamed', title: 'Renamed' } })]],
    ['a close', [listRow('a', { lifecycle: { state: 'history' } })]],
    ['a state change', [listRow('a', { presentation: { kind: 'state', display_name: 'a', presentation_mode: 'needs_action' } })]],
    ['a switch between kinds of waiting', [listRow('a', { attention: 'question' })]],
  ])('reads transcript rows after a list with %s', async (_, rows) => {
    serveList(rows);
    await act(async () => { await sendListAgain(); });
    await advance(0);
    expect(counts()[0]).toBe(3);
  });

  it('keeps changed rows owed through a failed read, retries with growing delays, then stops', async () => {
    active.mockRejectedValueOnce(new Error('offline')).mockRejectedValueOnce(new Error('offline'));
    serveList([listRow('a'), listRow('b')]);
    await act(async () => { await sendListAgain(); });
    await advance(0);
    expect(counts()[0]).toBe(3);
    await advance(1_000);
    expect(counts()[0]).toBe(4);
    await advance(1_000);
    expect(counts()[0]).toBe(4);
    await advance(1_000);
    expect(counts()[0]).toBe(5);
    await advance(120_000);
    expect(counts()[0]).toBe(5);
  });

  it('settles owed rows with the next signal\'s read after a failure', async () => {
    active.mockRejectedValueOnce(new Error('offline'));
    serveList([listRow('a'), listRow('b')]);
    await act(async () => { await sendListAgain(); });
    await advance(0);
    serveList([listRow('a'), listRow('b'), listRow('c')]);
    await act(async () => { await sendListAgain(); });
    await advance(0);
    expect(counts()[0]).toBe(4);
    await advance(120_000);
    expect(counts()[0]).toBe(4);
  });

  it.each([
    ['coming online', () => { window.dispatchEvent(new Event('online')); }],
    ['a deletion', () => {
      window.dispatchEvent(new CustomEvent('phoenix:conversation-hard-deleted', { detail: { conversationId: 'gone' } }));
    }],
    ['an explicit refresh', () => { void refresh(); }],
  ])('reads both after %s', async (_, trigger) => {
    act(trigger);
    await advance(0);
    expect(counts()).toEqual([3, 2]);
  });
});

describe('useConversationsRefreshDriver — REQ-VS-014 hard-delete cascade', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('clears the slug-keyed last-viewer entry on phoenix:conversation-hard-deleted', async () => {
    let store: ConversationStore | undefined;
    const captureStore = (s: ConversationStore) => {
      store = s;
    };

    render(
      <ConversationProvider>
        <CaptureStore onStore={captureStore} />
      </ConversationProvider>,
    );
    expect(store).toBeDefined();

    act(() => {
      store!.upsertSnapshot('doomed', makeConv('doomed', 'conv-doomed'));
    });
    setLastViewer('doomed', 'file=%2Frepo%2Ffoo&root=%2Frepo');
    expect(getLastViewer('doomed')).not.toBeNull();

    act(() => {
      window.dispatchEvent(
        new CustomEvent('phoenix:conversation-hard-deleted', {
          detail: { conversationId: 'conv-doomed' },
        }),
      );
    });

    await waitFor(() => {
      expect(getLastViewer('doomed')).toBeNull();
    });
  });

  it('clears slug-keyed terminal pane storage on phoenix:conversation-hard-deleted', async () => {
    let store: ConversationStore | undefined;
    const captureStore = (s: ConversationStore) => {
      store = s;
    };

    render(
      <ConversationProvider>
        <CaptureStore onStore={captureStore} />
      </ConversationProvider>,
    );
    expect(store).toBeDefined();

    act(() => {
      store!.upsertSnapshot('doomed', makeConv('doomed', 'conv-doomed'));
    });
    const key = terminalPaneStorageKey('doomed');
    localStorage.setItem(key, '420');
    localStorage.setItem(`${key}-collapsed`, 'false');

    act(() => {
      window.dispatchEvent(
        new CustomEvent('phoenix:conversation-hard-deleted', {
          detail: { conversationId: 'conv-doomed' },
        }),
      );
    });

    await waitFor(() => {
      expect(localStorage.getItem(key)).toBeNull();
      expect(localStorage.getItem(`${key}-collapsed`)).toBeNull();
    });
  });

  it('clears the slug-keyed DraftStore atom and the conversationId-keyed localStorage draft', async () => {
    // PR #92 review: when a conversation is hard-deleted, the per-slug
    // DraftStore atom and the localStorage entry keyed by conversationId
    // both have to go — otherwise a slug the server later recycles for
    // a new conversation surfaces stale text in the composer (or worse,
    // re-persists it under the new id once the user types).
    let store: ConversationStore | undefined;
    let draftStore: DraftStore | undefined;
    function CaptureBoth() {
      store = useContext(ConversationContext) ?? undefined;
      draftStore = useContext(DraftContext) ?? undefined;
      return null;
    }

    render(
      <ConversationProvider>
        <CaptureBoth />
      </ConversationProvider>,
    );
    expect(store).toBeDefined();
    expect(draftStore).toBeDefined();

    act(() => {
      store!.upsertSnapshot('doomed', makeConv('doomed', 'conv-doomed'));
      draftStore!.dispatch('doomed', { type: 'set_draft', text: 'half-typed' });
    });
    localStorage.setItem('phoenix:draft:conv-doomed', 'half-typed');
    expect(draftStore!.getSnapshot('doomed').draft).toBe('half-typed');
    expect(localStorage.getItem('phoenix:draft:conv-doomed')).toBe('half-typed');

    act(() => {
      window.dispatchEvent(
        new CustomEvent('phoenix:conversation-hard-deleted', {
          detail: { conversationId: 'conv-doomed' },
        }),
      );
    });

    await waitFor(() => {
      // After remove, getSnapshot lazy-creates a fresh initial atom —
      // the assertion is that the previous draft text is gone.
      expect(draftStore!.getSnapshot('doomed').draft).toBe('');
      expect(localStorage.getItem('phoenix:draft:conv-doomed')).toBeNull();
    });
  });

  it('clears every retained alias for a hard-deleted conversation', async () => {
    let store: ConversationStore | undefined;
    let draftStore: DraftStore | undefined;
    function CaptureBoth() {
      store = useContext(ConversationContext) ?? undefined;
      draftStore = useContext(DraftContext) ?? undefined;
      return null;
    }

    render(
      <ConversationProvider>
        <CaptureBoth />
      </ConversationProvider>,
    );
    expect(store).toBeDefined();
    expect(draftStore).toBeDefined();

    act(() => {
      store!.dispatch('old-slug', {
        type: 'set_initial_data',
        conversationId: 'conv-doomed',
        conversation: makeConv('old-slug', 'conv-doomed'),
        messages: [{
          event_presentation: null,
          message_id: 'msg-1',
          sequence_id: 1,
          conversation_id: 'conv-doomed',
          message_type: 'user',
          content: { text: 'active alias' },
          created_at: '2024-06-01T00:00:00Z',
        } as never],
        phase: { type: 'idle' },
        contextWindow: { used: 0 },
      });
      store!.upsertSnapshot('new-slug', {
        ...makeConv('new-slug', 'conv-doomed'),
        updated_at: '2024-06-02T00:00:00Z',
      });
      draftStore!.dispatch('old-slug', { type: 'set_draft', text: 'old draft' });
      draftStore!.dispatch('new-slug', { type: 'set_draft', text: 'new draft' });
    });
    setLastViewer('old-slug', 'file=%2Frepo%2Fold&root=%2Frepo');
    setLastViewer('new-slug', 'file=%2Frepo%2Fnew&root=%2Frepo');
    localStorage.setItem(terminalPaneStorageKey('old-slug'), '1');
    localStorage.setItem(terminalPaneStorageKey('new-slug'), '2');

    act(() => {
      window.dispatchEvent(
        new CustomEvent('phoenix:conversation-hard-deleted', {
          detail: { conversationId: 'conv-doomed' },
        }),
      );
    });

    await waitFor(() => {
      expect(store!.listSnapshots()).toEqual([]);
      expect(getLastViewer('old-slug')).toBeNull();
      expect(getLastViewer('new-slug')).toBeNull();
      expect(localStorage.getItem(terminalPaneStorageKey('old-slug'))).toBeNull();
      expect(localStorage.getItem(terminalPaneStorageKey('new-slug'))).toBeNull();
      expect(draftStore!.getSnapshot('old-slug').draft).toBe('');
      expect(draftStore!.getSnapshot('new-slug').draft).toBe('');
    });
  });

  it('notifies mounted product list and exact aggregate snapshot projections', async () => {
    const listChanged = vi.fn();
    const snapshotChanged = vi.fn();
    const unsubscribeList = subscribeProductConversationListRevision(listChanged);
    const unsubscribeSnapshot = subscribeProductConversationSnapshotChanged('product-id', snapshotChanged);

    render(
      <ConversationProvider>
        <CaptureStore onStore={() => {}} />
      </ConversationProvider>,
    );

    act(() => {
      window.dispatchEvent(
        new CustomEvent('phoenix:conversation-hard-deleted', {
          detail: {
            conversationId: 'product-id',
            deletedConversationIds: ['root-id', 'leaf-id'],
          },
        }),
      );
    });

    expect(snapshotChanged).toHaveBeenCalledOnce();
    await waitFor(() => expect(listChanged).toHaveBeenCalledOnce());
    unsubscribeList();
    unsubscribeSnapshot();
  });

  it('clears every transcript store and draft named by one aggregate delete event', async () => {
    let store: ConversationStore | undefined;
    let draftStore: DraftStore | undefined;
    function CaptureBoth() {
      store = useContext(ConversationContext) ?? undefined;
      draftStore = useContext(DraftContext) ?? undefined;
      return null;
    }

    render(
      <ConversationProvider>
        <CaptureBoth />
      </ConversationProvider>,
    );

    act(() => {
      store!.upsertSnapshot('root-slug', makeConv('root-slug', 'root-id'));
      store!.upsertSnapshot('leaf-slug', makeConv('leaf-slug', 'leaf-id'));
      draftStore!.dispatch('root-slug', { type: 'set_draft', text: 'root draft' });
      draftStore!.dispatch('leaf-slug', { type: 'set_draft', text: 'leaf draft' });
      draftStore!.dispatch('product:product-id', { type: 'set_draft', text: 'aggregate draft' });
    });
    localStorage.setItem('phoenix:draft:root-id', 'root draft');
    localStorage.setItem('phoenix:draft:leaf-id', 'leaf draft');
    localStorage.setItem('phoenix:draft:product:product-id', 'aggregate draft');

    act(() => {
      window.dispatchEvent(
        new CustomEvent('phoenix:conversation-hard-deleted', {
          detail: {
            conversationId: 'product-id',
            deletedConversationIds: ['root-id', 'leaf-id'],
          },
        }),
      );
    });

    await waitFor(() => {
      expect(store!.listSnapshots()).toEqual([]);
      expect(draftStore!.getSnapshot('root-slug').draft).toBe('');
      expect(draftStore!.getSnapshot('leaf-slug').draft).toBe('');
      expect(draftStore!.getSnapshot('product:product-id').draft).toBe('');
      expect(localStorage.getItem('phoenix:draft:root-id')).toBeNull();
      expect(localStorage.getItem('phoenix:draft:leaf-id')).toBeNull();
      expect(localStorage.getItem('phoenix:draft:product:product-id')).toBeNull();
    });
  });

  it('expands an already-absent aggregate delete through cached member ownership', async () => {
    let store: ConversationStore | undefined;
    function CaptureBoth() {
      store = useContext(ConversationContext) ?? undefined;
      return null;
    }
    render(
      <ConversationProvider>
        <CaptureBoth />
      </ConversationProvider>,
    );
    act(() => {
      store!.upsertSnapshot('root-slug', {
        ...makeConv('root-slug', 'root-id'),
        product_conversation_id: 'product-id',
      });
      store!.upsertSnapshot('agent-slug', {
        ...makeConv('agent-slug', 'agent-id'),
        product_conversation_id: 'product-id',
      });
    });
    localStorage.setItem('phoenix:draft:agent-id', 'agent draft');
    localStorage.setItem('phoenix:product-conversation-draft:product-id', 'product draft');

    act(() => {
      window.dispatchEvent(new CustomEvent('phoenix:conversation-hard-deleted', {
        detail: { conversationId: 'product-id', deletedConversationIds: ['root-id'] },
      }));
    });

    await waitFor(() => {
      expect(store!.listSnapshots()).toEqual([]);
      expect(localStorage.getItem('phoenix:draft:agent-id')).toBeNull();
      expect(localStorage.getItem('phoenix:product-conversation-draft:product-id')).toBeNull();
    });
  });

  it('does not throw when the deleted id is unknown to the store', () => {
    render(
      <ConversationProvider>
        <CaptureStore onStore={() => {}} />
      </ConversationProvider>,
    );

    setLastViewer('orphan', 'file=%2Frepo%2Ffoo&root=%2Frepo');
    expect(() => {
      act(() => {
        window.dispatchEvent(
          new CustomEvent('phoenix:conversation-hard-deleted', {
            detail: { conversationId: 'never-existed' },
          }),
        );
      });
    }).not.toThrow();
    // Storage entry untouched — store has no slug for the unknown id, so
    // there is nothing to clear and the helper isn't invoked.
    expect(getLastViewer('orphan')).not.toBeNull();
  });
});
