import { useCallback, useContext, useEffect, useRef } from 'react';
import { ConversationContext } from './ConversationContext';
import { DraftContext } from './DraftContext';
import type { ConversationStore } from './ConversationStore';
import { api } from '../api';
import type { Conversation, ProductConversationListResponse } from '../api';
import { cacheDB } from '../cache';
import { clearLastViewer } from '../storage/lastViewerStorage';
import { clearTerminalPaneStorage } from '../storage/terminalPaneStorage';
import { clearDraftStorage } from '../hooks/useDraft';
import {
  notifyProductConversationDeleted,
  notifyProductConversationListMayHaveChanged,
  notifyProductConversationSnapshotChanged,
  notifyProductConversationsReconciled,
} from '../notifications';

const POLL_INTERVAL_MS = 5000;
/** Longest a poll reuses the archived rows it already holds. */
const ARCHIVED_REUSE_MS = 60_000;

/** A poll may reuse archived rows; every other refresh reads them. */
type RefreshKind = 'poll' | 'full';
interface LoadedRows {
  activeIds: ReadonlySet<string>;
  archived: Conversation[];
  /** When the archived answer arrived; null when a poll may not reuse it. */
  archivedAt: number | null;
}
const AGGREGATE_EVENT_RETRY_MAX_MS = 30_000;

/**
 * The open conversations and the Coordinator. Asking for closed ones here would
 * list every conversation on each connect; a page showing a closed one rereads
 * itself instead, because it finds its identity absent.
 */
function authoritativeIdentities(response: ProductConversationListResponse): ReadonlySet<string> {
  const identities = new Set(response.product_conversations.map((row) => row.product_conversation_id));
  if (response.coordinator) identities.add(response.coordinator.product_conversation_id);
  return identities;
}

export function subscribeToAggregateDeletionEvents(): () => void {
  let source: EventSource | null = null;
  let retryTimer: number | null = null;
  let retryDelayMs = 1_000;
  let stopped = false;

  const connect = () => {
    if (stopped || !navigator.onLine || typeof EventSource === 'undefined') return;
    const openedSource = new EventSource('/api/product-conversations/events');
    source = openedSource;
    openedSource.onopen = () => {
      void api.listProductConversations()
        .then((response) => {
          if (stopped) return;
          notifyProductConversationsReconciled(authoritativeIdentities(response));
          notifyProductConversationListMayHaveChanged();
        })
        .catch(() => {
          if (source !== openedSource) return;
          openedSource.close();
          source = null;
          retryDelayMs = Math.min(retryDelayMs * 2, AGGREGATE_EVENT_RETRY_MAX_MS);
          scheduleReconciliation();
        });
    };
    openedSource.addEventListener('conversation_hard_deleted', (event) => {
      retryDelayMs = 1_000;
      let payload: unknown;
      try {
        payload = JSON.parse((event as MessageEvent<string>).data);
      } catch {
        return;
      }
      if (
        typeof payload !== 'object' || payload === null
        || typeof (payload as { conversation_id?: unknown }).conversation_id !== 'string'
        || !Array.isArray((payload as { deleted_conversation_ids?: unknown }).deleted_conversation_ids)
        || !(payload as { deleted_conversation_ids: unknown[] }).deleted_conversation_ids.every(
          (id) => typeof id === 'string',
        )
      ) return;
      const data = payload as { conversation_id: string; deleted_conversation_ids: string[] };
      window.dispatchEvent(new CustomEvent('phoenix:conversation-hard-deleted', {
        detail: {
          conversationId: data.conversation_id,
          deletedConversationIds: data.deleted_conversation_ids,
        },
      }));
    });
    openedSource.onerror = () => {
      openedSource.close();
      if (source !== openedSource) return;
      source = null;
      retryDelayMs = Math.min(retryDelayMs * 2, AGGREGATE_EVENT_RETRY_MAX_MS);
      scheduleReconciliation();
    };
  };

  const scheduleReconciliation = () => {
    if (stopped || retryTimer !== null) return;
    retryTimer = window.setTimeout(() => {
      retryTimer = null;
      void api.listProductConversations()
        .then((response) => {
          if (stopped) return;
          notifyProductConversationsReconciled(authoritativeIdentities(response));
          notifyProductConversationListMayHaveChanged();
          connect();
        })
        .catch(() => {
          retryDelayMs = Math.min(retryDelayMs * 2, AGGREGATE_EVENT_RETRY_MAX_MS);
          scheduleReconciliation();
        });
    }, retryDelayMs);
  };

  const handleOnline = () => {
    if (!stopped && source === null && retryTimer === null) scheduleReconciliation();
  };
  window.addEventListener('online', handleOnline);
  connect();
  return () => {
    stopped = true;
    source?.close();
    if (retryTimer !== null) window.clearTimeout(retryTimer);
    window.removeEventListener('online', handleOnline);
  };
}

/**
 * Pure refresh implementation. Reconciles the store with the cache and
 * the server's `listConversations` / `listArchivedConversations`
 * endpoints in this order:
 *
 *   1. Until a read has filled the store, hydrate it from
 *      `cacheDB.getAllConversations()`. The monotonic guard inside
 *      `upsertSnapshot` keeps stale cache rows from clobbering data SSE
 *      has already pushed into a live atom.
 *   2. When online, read the active rows and write them to the store, then
 *      reuse or read the archived rows ({@link loadRows}); persist both to
 *      the cache.
 *
 * In-flight coalescing: a `__refreshInFlight` flag on the store
 * prevents concurrent refreshes from stacking up. Pokes that arrive
 * while a refresh is already running set `__refreshPending`, which
 * triggers exactly one trailing re-fire after the in-flight call
 * settles. Any number of pokes during one in-flight collapse to that
 * single re-fire — without this, a sidebar mutation (rename / archive /
 * delete) that lands while the 5s driver tick is mid-flight would be
 * silently dropped and the sidebar would reflect pre-mutation state
 * until the next tick.
 *
 * Await semantics: callers who `await refresh()` get a promise that
 * resolves only after a refresh attempt that observed their poke has
 * settled. A poke during in-flight does not resolve when the in-flight
 * call ends — it resolves when the trailing re-fire ends. Without this,
 * `await refreshConversations()` followed by reading the store could
 * see pre-poke state because the awaited promise resolved before the
 * trailing fire ran. (Today no caller awaits, but the contract should
 * hold by default.)
 */
async function refreshOnce(store: ConversationStore, kind: RefreshKind = 'full'): Promise<void> {
  // Flags live on the store so they're shared across every consumer
  // that might trigger a refresh (the driver, post-mutation pokes from
  // ConversationListPage handlers, the onConversationCreated callback
  // in DesktopLayout).
  const f = store as ConversationStore & {
    __refreshInFlight?: boolean;
    __refreshPending?: boolean;
    __refreshPendingKind?: RefreshKind;
    __refreshLoaded?: LoadedRows;
    __refreshPendingPromise?: Promise<void> | undefined;
    __refreshPendingResolve?: (() => void) | undefined;
  };
  if (f.__refreshInFlight) {
    if (kind === 'full' || f.__refreshPendingKind === undefined) f.__refreshPendingKind = kind;
    if (!f.__refreshPending) {
      f.__refreshPending = true;
      f.__refreshPendingPromise = new Promise<void>((resolve) => {
        f.__refreshPendingResolve = resolve;
      });
    }
    // Every concurrent poke awaits the same trailing-fire promise.
    return f.__refreshPendingPromise!;
  }
  f.__refreshInFlight = true;
  // Survives a failed or offline full refresh, so a later poll completes it.
  if (kind === 'full' && f.__refreshLoaded) f.__refreshLoaded = { ...f.__refreshLoaded, archivedAt: null };
  try {
    // The cache can hold older reused rows, so it only seeds a store no read has filled.
    if (!f.__refreshLoaded) {
      try {
        const cached = await cacheDB.getAllConversations();
        if (cached.length > 0) {
          store.upsertSnapshots(cached);
        }
      } catch {
        // Cache failures are non-fatal — we'll fall through to network.
      }
    }

    if (!navigator.onLine) return;

    const { freshActive, freshArchived, archivedRead, loaded } = await loadRows(f.__refreshLoaded, (rows) => {
      store.upsertSnapshots(rows, { allowEqualTimestampSlugMove: true });
    });
    if (archivedRead) store.upsertSnapshots(freshArchived, { allowEqualTimestampSlugMove: true });
    f.__refreshLoaded = loaded;
    try {
      await cacheDB.syncConversations([...freshActive, ...freshArchived]);
    } catch {
      // Cache write failures are non-fatal.
    }
  } catch {
    // Network failure leaves the store untouched. Live atoms still
    // reflect SSE state; the next successful poll reconciles.
  } finally {
    f.__refreshInFlight = false;
    if (f.__refreshPending) {
      f.__refreshPending = false;
      const pendingKind = f.__refreshPendingKind;
      delete f.__refreshPendingKind;
      const pendingResolve = f.__refreshPendingResolve;
      // `delete` rather than `= undefined` satisfies
      // `exactOptionalPropertyTypes: true` — the field's type is `T | absent`,
      // not `T | undefined`.
      delete f.__refreshPendingResolve;
      delete f.__refreshPendingPromise;
      // Settle the pending awaiters when the trailing fire completes —
      // not when it starts. A failed trailing fire still resolves (the
      // outer try/catch swallows network errors), so awaiters never
      // hang on a transient outage.
      void refreshOnce(store, pendingKind).then(() => pendingResolve?.());
    }
  }
}

/**
 * A chat that is archived leaves the active rows, so the archived rows are
 * reread when an active row is gone, and otherwise once a minute. Active rows
 * are read first: a chat archived between the two reads is then in both
 * answers rather than neither.
 */
async function loadRows(
  previous: LoadedRows | undefined,
  onActive: (rows: Conversation[]) => void,
): Promise<{
  freshActive: Conversation[];
  freshArchived: Conversation[];
  archivedRead: boolean;
  loaded: LoadedRows;
}> {
  const freshActive = await api.listConversations();
  onActive(freshActive);
  const activeIds = new Set(freshActive.map((row) => row.id));
  const gone = [...previous?.activeIds ?? []].filter((id) => !activeIds.has(id));
  if (previous && gone.length === 0 && mayReuseArchived(previous.archivedAt)) {
    const archived = previous.archived.filter((row) => !activeIds.has(row.id));
    return {
      freshActive, freshArchived: archived, archivedRead: false, loaded: { ...previous, activeIds, archived },
    };
  }
  const freshArchived = await api.listArchivedConversations();
  const archivedIds = new Set(freshArchived.map((row) => row.id));
  // A row in neither answer moved between the reads or was deleted: the next poll looks again.
  const settled = gone.every((id) => archivedIds.has(id));
  return {
    freshActive, freshArchived, archivedRead: true,
    loaded: { activeIds, archived: freshArchived, archivedAt: settled ? Date.now() : null },
  };
}

function mayReuseArchived(archivedAt: number | null): boolean {
  if (archivedAt === null) return false;
  const age = Date.now() - archivedAt;
  return age >= 0 && age < ARCHIVED_REUSE_MS;
}

/** Test-only handle on the private refresh implementation. Not part of
 *  the public surface — consumers should use `useConversationsRefresh`. */
export const __testing = { refreshOnce };

function useStoreFromContext(label: string): ConversationStore {
  const store = useContext(ConversationContext);
  if (!store) throw new Error(`${label} must be used within ConversationProvider`);
  return store;
}

/**
 * Side-effect-free accessor: returns `{ refresh }` for callers that
 * want to trigger a manual reconcile (e.g. after a mutation API call).
 * Does NOT mount any pollers or listeners — only the driver does that.
 *
 * Mount the driver exactly once per app — see
 * {@link useConversationsRefreshDriver}, which `ConversationProvider`
 * already calls. Multiple consumers calling this accessor share the
 * same in-flight + pending flags on the store, so concurrent pokes
 * collapse to a single trailing re-fire (see {@link refreshOnce}).
 */
export function useConversationsRefresh(): {
  refresh: () => Promise<void>;
} {
  const store = useStoreFromContext('useConversationsRefresh');
  const refresh = useCallback(() => refreshOnce(store), [store]);
  return { refresh };
}

/**
 * Owns the periodic refresh + online + hard-delete listeners. Mount
 * this exactly once per app — `ConversationProvider` already does so.
 * Other consumers should use {@link useConversationsRefresh}.
 *
 * Why split: pre-split, both the provider's driver and any consumer
 * that wanted `refresh` would mount duplicate intervals + listeners,
 * causing 2× polling and 2× reactions to every cascade event
 * (Codex review on PR #26). The accessor / driver split makes the
 * side-effect surface explicit at the call site.
 */
export function useConversationsRefreshDriver(): void {
  const store = useStoreFromContext('useConversationsRefreshDriver');
  const draftStore = useContext(DraftContext);
  if (!draftStore) {
    throw new Error(
      'useConversationsRefreshDriver must be used within ConversationProvider (DraftContext missing)',
    );
  }
  // Stable refresh function for use inside effects.
  const refresh = useCallback((kind?: RefreshKind) => refreshOnce(store, kind), [store]);
  // Ref so listeners don't re-bind every render.
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  // Initial load + periodic refresh.
  useEffect(() => {
    void refreshRef.current();
    const interval = window.setInterval(() => {
      if (document.visibilityState === 'visible' && navigator.onLine) {
        void refreshRef.current('poll');
        // Read state (including the Global conversation's) lives on the
        // product list, which ordinary snapshot changes alone don't refresh.
        notifyProductConversationListMayHaveChanged();
      }
    }, POLL_INTERVAL_MS);
    return () => window.clearInterval(interval);
  }, []);

  useEffect(() => subscribeToAggregateDeletionEvents(), []);

  // REQ-BED-032: hard-delete cascade. The per-conversation SSE channel
  // emits this after the row is gone server-side. Remove the atom
  // directly so the sidebar updates immediately rather than waiting
  // for the next poll tick.
  useEffect(() => {
    const handler = (e: Event) => {
      const detail = (e as CustomEvent<{
        conversationId?: string;
        deletedConversationIds?: string[];
      }>).detail;
      if (!detail?.conversationId) return;
      notifyProductConversationListMayHaveChanged();
      notifyProductConversationSnapshotChanged(detail.conversationId);
      const deletedConversationIds = new Set(
        detail.deletedConversationIds ?? [detail.conversationId],
      );
      for (const conversation of store.listSnapshots()) {
        if (conversation.product_conversation_id === detail.conversationId) {
          deletedConversationIds.add(conversation.id);
        }
      }
      notifyProductConversationDeleted(detail.conversationId, [...deletedConversationIds]);
      localStorage.removeItem(`phoenix:product-conversation-draft:${detail.conversationId}`);
      const productDraftScope = `product:${detail.conversationId}`;
      clearDraftStorage(productDraftScope);
      draftStore.remove(productDraftScope);
      for (const conversationId of deletedConversationIds) {
        const removedSlugs = store.removeByConversationId(conversationId);
        for (const slug of removedSlugs) {
          clearLastViewer(slug);
          clearTerminalPaneStorage(slug);
          draftStore.remove(slug);
        }
        clearDraftStorage(conversationId);
      }
      // Always re-poll — the deleted row may have been part of a chain
      // whose other members' counts are now stale.
      void refreshRef.current();
    };
    window.addEventListener('phoenix:conversation-hard-deleted', handler);
    return () => {
      window.removeEventListener('phoenix:conversation-hard-deleted', handler);
    };
  }, [store, draftStore]);

  // Online → immediately reconcile (catches up after a sleep / network
  // outage).
  useEffect(() => {
    const handler = () => {
      void refreshRef.current();
    };
    window.addEventListener('online', handler);
    return () => window.removeEventListener('online', handler);
  }, []);
}
