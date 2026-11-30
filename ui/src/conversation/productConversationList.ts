import { useSyncExternalStore } from 'react';
import { api } from '../api';
import type {
  CoordinatorListEntryView,
  ProductConversationListResponse,
  ProductConversationListRow,
  ProductConversationReadStateView,
} from '../api';
import { setMonitoredConversationLookup, subscribeProductConversationListRevision } from '../notifications';

const CACHE_KEY = 'phoenix:product-conversation-list:v1';
const REQUEST_TIMEOUT_MS = 15_000;

export interface ProductConversationListSnapshot {
  rows: readonly ProductConversationListRow[];
  coordinator: CoordinatorListEntryView | null;
  /** Last refresh failure; rows keep the last good list (possibly from cache). */
  error: string | null;
  /** True once the server has answered at least once in this page session. */
  fresh: boolean;
  /** True when rows came from the local cache and no refresh has succeeded yet. */
  fromCache: boolean;
}

function readCache(): Pick<ProductConversationListSnapshot, 'rows' | 'coordinator'> | null {
  try {
    const raw = localStorage.getItem(CACHE_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<ProductConversationListResponse>;
    if (!Array.isArray(parsed.product_conversations)) return null;
    const rows = parsed.product_conversations.filter((row) => (
      typeof row?.product_conversation_id === 'string' && typeof row.read_state?.state === 'string'
    ));
    return { rows, coordinator: parsed.coordinator ?? null };
  } catch {
    return null;
  }
}

function writeCache(rows: readonly ProductConversationListRow[], coordinator: CoordinatorListEntryView | null): void {
  try {
    const value: ProductConversationListResponse = { product_conversations: [...rows], coordinator };
    localStorage.setItem(CACHE_KEY, JSON.stringify(value));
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
    fresh: false,
    fromCache: cached !== null,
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
let inFlight: { controller: AbortController; promise: Promise<void>; rowsChanged: boolean; started: number } | null = null;
/** Orders list requests by when they began, so an older answer never replaces a newer one. */
let requestSequence = 0;
let publishedSequence = 0;
let rowEditSequence = 0;
/** Read states the server confirmed, kept until a list request begun afterwards answers. */
const confirmedReadStates = new Map<string, { state: ProductConversationReadStateView; after: number }>();
let stopRevisionSubscription: (() => void) | null = null;
let refreshAfterCurrent = false;

function publish(next: ProductConversationListSnapshot): void {
  snapshot = next;
  listeners.forEach((listener) => listener());
}

/**
 * Fetch the list. A newer refresh supersedes (and aborts) an older one still
 * in flight, so a slow response can never overwrite fresher rows.
 */
export function refreshProductConversationList(): Promise<void> {
  return fetchProductConversationList(true);
}

function fetchProductConversationList(clearError: boolean): Promise<void> {
  inFlight?.controller.abort();
  if (clearError && snapshot.error !== null) publish({ ...snapshot, error: null });
  const controller = new AbortController();
  const timeout = window.setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS);
  const started = ++requestSequence;
  const promise = api.listProductConversations(controller.signal)
    .then((response) => {
      if (inFlight?.controller !== controller || inFlight.rowsChanged) return;
      publishResponse(response, started);
    })
    .catch((error: unknown) => {
      if (inFlight?.controller !== controller) return;
      publish({ ...snapshot, error: error instanceof Error ? error.message : 'Failed to refresh conversations' });
    })
    .finally(() => {
      window.clearTimeout(timeout);
      if (inFlight?.controller === controller) {
        inFlight = null;
        if (refreshAfterCurrent) {
          refreshAfterCurrent = false;
          if (listeners.size > 0) void fetchProductConversationList(false);
        }
      }
    });
  inFlight = { controller, promise, rowsChanged: false, started };
  return promise;
}

function refreshInvalidatedList(): void {
  if (inFlight !== null) {
    refreshAfterCurrent = true;
  } else {
    void fetchProductConversationList(false);
  }
}

function publishResponse(response: ProductConversationListResponse, started: number): void {
  publishedSequence = started;
  for (const [id, confirmed] of confirmedReadStates) {
    if (confirmed.after < started) confirmedReadStates.delete(id);
  }
  const next = withConfirmedReadStates(response.product_conversations, response.coordinator);
  writeCache(next.rows, next.coordinator);
  publish({ ...next, error: null, fresh: true, fromCache: false });
}

function withConfirmedReadStates(
  rows: readonly ProductConversationListRow[],
  coordinator: CoordinatorListEntryView | null,
): Pick<ProductConversationListSnapshot, 'rows' | 'coordinator'> {
  if (confirmedReadStates.size === 0) return { rows, coordinator };
  const own = coordinator ? confirmedReadStates.get(coordinator.product_conversation_id) : undefined;
  return {
    rows: rows.map((row) => {
      const confirmed = confirmedReadStates.get(row.product_conversation_id);
      return confirmed ? { ...row, read_state: confirmed.state } : row;
    }),
    coordinator: coordinator && own ? { ...coordinator, read_state: own.state } : coordinator,
  };
}

/** Apply a read state the server returned, without reading the list again. */
export function applyConfirmedReadState(productConversationId: string, state: ProductConversationReadStateView): void {
  confirmedReadStates.set(productConversationId, { state, after: requestSequence });
  const next = withConfirmedReadStates(snapshot.rows, snapshot.coordinator);
  writeCache(next.rows, next.coordinator);
  publish({ ...snapshot, ...next });
}

/**
 * Publish a list that another reader is about to request itself. Call before
 * requesting; the returned function takes the answer, and drops it when a
 * newer request already answered.
 */
export function beginProductConversationListRead(): (response: ProductConversationListResponse) => void {
  const started = ++requestSequence;
  const edits = rowEditSequence;
  return (response) => {
    if (publishedSequence > started) return;
    if (edits !== rowEditSequence) {
      refreshInvalidatedList();
      return;
    }
    if (inFlight !== null && inFlight.started < started) {
      const again = refreshAfterCurrent;
      inFlight.controller.abort();
      inFlight = null;
      refreshAfterCurrent = false;
      publishResponse(response, started);
      if (again && listeners.size > 0) void fetchProductConversationList(false);
      return;
    }
    publishResponse(response, started);
  };
}

/** Apply an optimistic change (rename, close, delete) to the shared rows. */
export function updateProductConversationRows(
  updater: (rows: readonly ProductConversationListRow[]) => readonly ProductConversationListRow[],
): void {
  const rows = updater(snapshot.rows);
  if (rows === snapshot.rows) return;
  rowEditSequence += 1;
  if (inFlight !== null) {
    inFlight.rowsChanged = true;
    refreshAfterCurrent = true;
  }
  writeCache(rows, snapshot.coordinator);
  publish({ ...snapshot, rows });
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  if (listeners.size === 1) {
    stopRevisionSubscription = subscribeProductConversationListRevision(refreshInvalidatedList);
    void fetchProductConversationList(false);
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
  requestSequence = 0;
  publishedSequence = 0;
  rowEditSequence = 0;
  confirmedReadStates.clear();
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
