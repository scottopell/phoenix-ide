import { useEffect, useSyncExternalStore } from 'react';
import { api } from '../api';
import type { CoordinatorListEntryView, ProductConversationListResponse, ProductConversationListRow } from '../api';
import { setMonitoredConversationLookup, subscribeProductConversationListRevision } from '../notifications';

const CACHE_KEY = 'phoenix:product-conversation-list:v1';
const REQUEST_TIMEOUT_MS = 15_000;
const RETRY_SUCCESS_MS = 5_000;

export interface ProductConversationListSnapshot {
  rows: readonly ProductConversationListRow[];
  coordinator: CoordinatorListEntryView | null;
  /** Last refresh failure, until a refresh succeeds; rows keep the last good list. */
  error: string | null;
  /** The user asked to retry and no request has answered since. */
  retrying: boolean;
  /** How the last answered retry ended. A success is cleared after `RETRY_SUCCESS_MS`. */
  retryOutcome: { succeeded: boolean; attempt: number } | null;
  /** True once the server has answered at least once in this page session. */
  fresh: boolean;
  /** True when rows came from the local cache and no refresh has succeeded yet. */
  fromCache: boolean;
  /** Closed conversations the server last reported; null when it never has. */
  historyCount: number | null;
  /** True when `rows` holds closed conversations that were loaded at some point. */
  historyLoaded: boolean;
  /** True when the last answer listed the closed conversations. */
  historyFresh: boolean;
}

type CachedList = Pick<ProductConversationListSnapshot, 'rows' | 'coordinator' | 'historyCount' | 'historyLoaded'>;

function isClosed(row: ProductConversationListRow): boolean {
  return row.lifecycle.state === 'history';
}

function readCache(): CachedList | null {
  try {
    const raw = localStorage.getItem(CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<ProductConversationListResponse> & { history_loaded?: boolean };
    if (!Array.isArray(parsed.product_conversations)) return null;
    const rows = parsed.product_conversations.filter((row) => (
      typeof row?.product_conversation_id === 'string' && typeof row.read_state?.state === 'string'
    ));
    // A cached response without a count is one that listed every conversation.
    return {
      rows,
      coordinator: parsed.coordinator ?? null,
      historyCount: parsed.history_count
        ?? (parsed.history_loaded === undefined ? rows.filter(isClosed).length : null),
      historyLoaded: parsed.history_loaded ?? parsed.history_count === undefined,
    };
  } catch {
    return null;
  }
}

function writeCache(list: CachedList): void {
  try {
    localStorage.setItem(CACHE_KEY, JSON.stringify({
      product_conversations: list.rows,
      coordinator: list.coordinator,
      ...(list.historyCount === null ? {} : { history_count: list.historyCount }),
      history_loaded: list.historyLoaded,
    }));
  } catch {
    // Storage may be unavailable or full; the list still works without it.
  }
}

function initialSnapshot(): ProductConversationListSnapshot {
  const cached = readCache();
  return {
    rows: cached?.rows ?? [],
    coordinator: cached?.coordinator ?? null,
    error: null,
    retrying: false,
    retryOutcome: null,
    fresh: false,
    fromCache: cached !== null,
    historyCount: cached?.historyCount ?? null,
    historyLoaded: cached?.historyLoaded ?? false,
    historyFresh: false,
  };
}

let snapshot: ProductConversationListSnapshot = initialSnapshot();
const listeners = new Set<() => void>();

// Notifications ask this list whether Ember monitors a conversation.
setMonitoredConversationLookup((conversation) => (
  conversation.product_conversation_id !== undefined
  && snapshot.rows.some((row) => (
    row.product_conversation_id === conversation.product_conversation_id && row.monitored
  ))
));
let inFlight: { controller: AbortController; promise: Promise<void>; rowsChanged: boolean } | null = null;
let stopRevisionSubscription: (() => void) | null = null;
let refreshAfterCurrent = false;
/** Mounted surfaces that list closed conversations. */
let historyDemand = 0;

function publish(next: ProductConversationListSnapshot): void {
  snapshot = next;
  listeners.forEach((listener) => listener());
}

/**
 * Fetch the list. A newer refresh supersedes (and aborts) an older one still
 * in flight, so a slow response can never overwrite fresher rows.
 */
export function refreshProductConversationList(): Promise<void> {
  return fetchProductConversationList();
}

function refreshFailure(error: unknown, signal: AbortSignal): string {
  if (signal.aborted) return 'the server did not answer in time';
  return error instanceof Error ? error.message : 'Failed to refresh conversations';
}

let retryAttempts = 0;

function answered(succeeded: boolean): ProductConversationListSnapshot['retryOutcome'] {
  if (snapshot.retrying) {
    const outcome = { succeeded, attempt: ++retryAttempts };
    if (succeeded) {
      window.setTimeout(() => {
        if (snapshot.retryOutcome === outcome) publish({ ...snapshot, retryOutcome: null });
      }, RETRY_SUCCESS_MS);
    }
    return outcome;
  }
  return succeeded && snapshot.retryOutcome?.succeeded ? snapshot.retryOutcome : null;
}

/** Retry after a failure; a newer refresh takes the retry over. */
export function retryProductConversationList(): void {
  if (snapshot.retrying) return;
  publish({ ...snapshot, retrying: true });
  void fetchProductConversationList();
}

function fetchProductConversationList(): Promise<void> {
  inFlight?.controller.abort();
  const controller = new AbortController();
  const timeout = window.setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS);
  const history = historyDemand > 0;
  const promise = api.listProductConversations(controller.signal, history ? 'all' : 'open')
    .then((response) => {
      if (inFlight?.controller !== controller || inFlight.rowsChanged) return;
      const listed = new Set(response.product_conversations.map((row) => row.product_conversation_id));
      const list: CachedList = {
        rows: history
          ? response.product_conversations
          : [...response.product_conversations, ...snapshot.rows.filter((row) => (
              isClosed(row) && !listed.has(row.product_conversation_id)
            ))],
        coordinator: response.coordinator,
        historyCount: response.history_count,
        historyLoaded: history || snapshot.historyLoaded,
      };
      writeCache(list);
      publish({ ...list, error: null, retrying: false, retryOutcome: answered(true), fresh: true, fromCache: false, historyFresh: history });
    })
    .catch((error: unknown) => {
      if (inFlight?.controller !== controller) return;
      publish({ ...snapshot, retrying: false, retryOutcome: answered(false), error: refreshFailure(error, controller.signal) });
    })
    .finally(() => {
      window.clearTimeout(timeout);
      if (inFlight?.controller === controller) {
        inFlight = null;
        if (refreshAfterCurrent) {
          refreshAfterCurrent = false;
          if (listeners.size > 0) void fetchProductConversationList();
        }
      }
    });
  inFlight = { controller, promise, rowsChanged: false };
  return promise;
}

function refreshInvalidatedList(): void {
  if (inFlight !== null) {
    refreshAfterCurrent = true;
  } else {
    void fetchProductConversationList();
  }
}

/** Apply an optimistic change (rename, close, delete) to the shared rows. */
export function updateProductConversationRows(
  updater: (rows: readonly ProductConversationListRow[]) => readonly ProductConversationListRow[],
): void {
  const rows = updater(snapshot.rows);
  if (rows === snapshot.rows) return;
  if (inFlight !== null) {
    inFlight.rowsChanged = true;
    refreshAfterCurrent = true;
  }
  const closed = (list: readonly ProductConversationListRow[]) => list.filter(isClosed).length;
  const historyCount = snapshot.historyCount === null
    ? null
    : Math.max(0, snapshot.historyCount + closed(rows) - closed(snapshot.rows));
  writeCache({ ...snapshot, rows, historyCount });
  publish({ ...snapshot, rows, historyCount });
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (listeners.size === 1) {
    stopRevisionSubscription = subscribeProductConversationListRevision(refreshInvalidatedList);
    void fetchProductConversationList();
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      stopRevisionSubscription?.();
      stopRevisionSubscription = null;
      refreshAfterCurrent = false;
    }
  };
}

function getSnapshot(): ProductConversationListSnapshot {
  return snapshot;
}

/**
 * Refreshes closed conversations with the list while `wanted`. Otherwise a
 * refresh asks for open ones only and keeps the closed rows already held.
 */
export function useProductConversationHistory(wanted: boolean): void {
  useEffect(() => {
    if (!wanted) return;
    historyDemand += 1;
    // A request already in flight may have asked for open conversations only.
    if (!snapshot.historyFresh || inFlight !== null) void fetchProductConversationList();
    return () => { historyDemand -= 1; };
  }, [wanted]);
}

/** The one product conversation list every surface renders from. */
export function useProductConversationList(): ProductConversationListSnapshot {
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

export const __testing = {
  reset: resetForTests,
  /** Re-read the snapshot from the current cache, as a fresh page load would. */
  resetCachedSnapshotForTests(): void {
    snapshot = initialSnapshot();
  },
  cacheKey: CACHE_KEY,
};

function resetForTests(): void {
  stopRevisionSubscription?.();
  stopRevisionSubscription = null;
  listeners.clear();
  inFlight?.controller.abort();
  inFlight = null;
  refreshAfterCurrent = false;
  historyDemand = 0;
  try { localStorage.removeItem(CACHE_KEY); } catch { /* ignore */ }
  snapshot = initialSnapshot();
}

if (import.meta.env.MODE === 'test') {
  const testGlobals = globalThis as {
    __phoenixResetProductConversationList?: () => void;
    __phoenixResetProductConversationListSnapshot?: () => void;
  };
  testGlobals.__phoenixResetProductConversationList = resetForTests;
  testGlobals.__phoenixResetProductConversationListSnapshot = () => { snapshot = initialSnapshot(); };
}
