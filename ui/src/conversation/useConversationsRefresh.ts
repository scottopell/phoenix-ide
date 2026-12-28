import { useCallback, useContext, useEffect, useRef } from 'react';
import { ConversationContext } from './ConversationContext';
import { DraftContext } from './DraftContext';
import type { ConversationStore } from './ConversationStore';
import { api } from '../api';
import type { Conversation } from '../api';
import { cacheDB } from '../cache';
import { clearLastViewer } from '../storage/lastViewerStorage';
import { clearTerminalPaneStorage } from '../storage/terminalPaneStorage';
import { clearDraftStorage } from '../hooks/useDraft';
import {
  notifyProductConversationDeleted,
  notifyProductConversationListMayHaveChanged,
  notifyProductConversationSnapshotChanged,
} from '../notifications';
import {
  getProductConversationListSnapshot,
  subscribeProductConversationList,
  subscribeTranscriptRowsMayHaveChanged,
} from './productConversationList';
import { forgetTrailReferences } from './conversationTrail';

const TRANSCRIPT_RETRY_FIRST_MS = 1_000;
const TRANSCRIPT_RETRY_MAX_MS = 30_000;
/** Longest a stream-triggered read reuses the archived rows it already holds. */
const ARCHIVED_REUSE_MS = 60_000;

/** A stream-triggered read may reuse archived rows; every other refresh reads them. */
type RefreshKind = 'changed' | 'full';
interface LoadedRows {
  activeIds: ReadonlySet<string>;
  archived: Conversation[];
  /** When the archived answer arrived; null when a stream-triggered read may not reuse it. */
  archivedAt: number | null;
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
 * delete) that lands while a stream-triggered read is mid-flight would
 * be silently dropped and the sidebar would reflect pre-mutation state
 * until the next read.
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
/** Resolves true when the server's rows were read and applied. */
async function refreshOnce(store: ConversationStore, kind: RefreshKind = 'full'): Promise<boolean> {
  // Flags live on the store so they're shared across every consumer
  // that might trigger a refresh (the driver, post-mutation pokes from
  // ConversationListPage handlers, the onConversationCreated callback
  // in DesktopLayout).
  const f = store as ConversationStore & {
    __refreshInFlight?: boolean;
    __refreshPending?: boolean;
    __refreshPendingKind?: RefreshKind;
    __refreshLoaded?: LoadedRows;
    __refreshPendingPromise?: Promise<boolean> | undefined;
    __refreshPendingResolve?: ((read: boolean) => void) | undefined;
  };
  if (f.__refreshInFlight) {
    if (kind === 'full' || f.__refreshPendingKind === undefined) f.__refreshPendingKind = kind;
    if (!f.__refreshPending) {
      f.__refreshPending = true;
      f.__refreshPendingPromise = new Promise<boolean>((resolve) => {
        f.__refreshPendingResolve = resolve;
      });
    }
    // Every concurrent poke awaits the same trailing-fire promise.
    return f.__refreshPendingPromise!;
  }
  f.__refreshInFlight = true;
  let read = false;
  // Survives a failed or offline full refresh, so a later read completes it.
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

    if (!navigator.onLine) return false;

    const { freshActive, freshArchived, archivedRead, loaded } = await loadRows(f.__refreshLoaded, (rows) => {
      store.upsertSnapshots(rows, { allowEqualTimestampSlugMove: true });
    });
    if (archivedRead) store.upsertSnapshots(freshArchived, { allowEqualTimestampSlugMove: true });
    f.__refreshLoaded = loaded;
    read = true;
    try {
      await cacheDB.syncConversations([...freshActive, ...freshArchived]);
    } catch {
      // Cache write failures are non-fatal.
    }
  } catch {
    // Network failure leaves the store untouched. Live atoms still
    // reflect SSE state; the next successful read reconciles.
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
      void refreshOnce(store, pendingKind).then((trailingRead) => pendingResolve?.(trailingRead));
    }
  }
  return read;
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
  // A row in neither answer moved between the reads or was deleted: the next read looks again.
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
 * Does NOT mount any listeners — only the driver does that.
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
  const refresh = useCallback(async () => { await refreshOnce(store); }, [store]);
  return { refresh };
}

/**
 * Owns the stream-triggered refresh + online + hard-delete listeners. Mount
 * this exactly once per app — `ConversationProvider` already does so.
 * Other consumers should use {@link useConversationsRefresh}.
 *
 * Why split: pre-split, both the provider's driver and any consumer
 * that wanted `refresh` would mount duplicate listeners, causing 2×
 * reads and 2× reactions to every cascade event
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

  // Initial load (from the cache too, offline), then a read whenever the
  // list stream says transcript rows may have changed. The open
  // conversation's own stream keeps its row current between reads. Rows the
  // list said changed stay owed until a read succeeds: a failed read is
  // retried with growing delays, and again on the next signal or online.
  useEffect(() => {
    let stopped = false;
    /** Reads asked for (the initial load is the first); a count, not a time. */
    let owed = 1;
    /** The highest `owed` a successful read has covered. */
    let applied = 0;
    let retryTimer: number | null = null;
    let retryDelayMs = TRANSCRIPT_RETRY_FIRST_MS;
    const clearRetry = () => {
      if (retryTimer !== null) window.clearTimeout(retryTimer);
      retryTimer = null;
    };
    const read = (kind: RefreshKind) => {
      const covers = owed;
      void refreshRef.current(kind).then((succeeded) => {
        if (stopped) return;
        if (succeeded) applied = Math.max(applied, covers);
        if (applied >= owed) {
          retryDelayMs = TRANSCRIPT_RETRY_FIRST_MS;
          clearRetry();
          return;
        }
        if (succeeded || retryTimer !== null) return;
        retryTimer = window.setTimeout(() => {
          retryTimer = null;
          if (applied < owed) read('changed');
        }, retryDelayMs);
        retryDelayMs = Math.min(retryDelayMs * 2, TRANSCRIPT_RETRY_MAX_MS);
      });
    };
    read('full');
    const stopTranscriptChanges = subscribeTranscriptRowsMayHaveChanged(() => {
      owed += 1;
      read('changed');
    });
    const stopList = subscribeProductConversationList(() => {});
    // Online → read at once (catches up after a sleep or a network outage).
    const handleOnline = () => {
      retryDelayMs = TRANSCRIPT_RETRY_FIRST_MS;
      clearRetry();
      read('full');
    };
    window.addEventListener('online', handleOnline);
    return () => {
      stopped = true;
      clearRetry();
      stopTranscriptChanges();
      stopList();
      window.removeEventListener('online', handleOnline);
    };
  }, []);

  // REQ-BED-032: hard-delete cascade. The per-conversation SSE channel
  // emits this after the row is gone server-side. Remove the atom
  // directly so the sidebar updates immediately rather than waiting
  // for the next read.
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
      const trailReferences = new Set([detail.conversationId, ...deletedConversationIds]);
      for (const row of getProductConversationListSnapshot().rows) {
        if (row.product_conversation_id === detail.conversationId && row.canonical_root.slug) {
          trailReferences.add(row.canonical_root.slug);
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
          trailReferences.add(slug);
          clearLastViewer(slug);
          clearTerminalPaneStorage(slug);
          draftStore.remove(slug);
        }
        clearDraftStorage(conversationId);
      }
      forgetTrailReferences(trailReferences);
      // Always reread — the deleted row may have been part of a chain
      // whose other members' counts are now stale.
      void refreshRef.current();
    };
    window.addEventListener('phoenix:conversation-hard-deleted', handler);
    return () => {
      window.removeEventListener('phoenix:conversation-hard-deleted', handler);
    };
  }, [store, draftStore]);
}
