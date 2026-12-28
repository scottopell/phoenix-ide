import { useEffect, useSyncExternalStore } from 'react';
import type { CoordinatorListEntryView, ProductConversationListResponse, ProductConversationListRow } from '../api';
import { notifyProductConversationsReconciled, setMonitoredConversationLookup } from '../notifications';
import { productConversationStream } from './productConversationStream';
import { serveProductConversationStreamFromListRead } from './productConversationStreamDouble';

const CACHE_KEY = 'phoenix:product-conversation-list:v1';
const REQUEST_TIMEOUT_MS = 15_000;
const RETRY_SUCCESS_MS = 5_000;
const RECONNECT_FIRST_MS = 1_000;
const RECONNECT_MAX_MS = 30_000;

export interface ProductConversationListSnapshot {
  rows: readonly ProductConversationListRow[];
  coordinator: CoordinatorListEntryView | null;
  /** Last refresh failure, until a refresh succeeds; rows keep the last good list. */
  error: string | null;
  /** The user asked to retry and no request has answered since. */
  retrying: boolean;
  /** How the last answered retry ended. A success is cleared after `RETRY_SUCCESS_MS`. */
  retryOutcome: { succeeded: boolean; attempt: number } | null;
  /** True once the server has sent the list at least once in this page session. */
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
interface OpenStream {
  close: () => void;
  history: boolean;
  /** Pending until the stream sends its first list. */
  firstListTimeout: number | null;
}

let stream: OpenStream | null = null;
let reconnectTimer: number | null = null;
let reconnectDelayMs = RECONNECT_FIRST_MS;
/** Mounted surfaces that list closed conversations. */
let historyDemand = 0;

function publish(next: ProductConversationListSnapshot): void {
  snapshot = next;
  listeners.forEach((listener) => listener());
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

/** Retry after a failure: connect to the list stream again at once. */
export function retryProductConversationList(): void {
  if (snapshot.retrying) return;
  publish({ ...snapshot, retrying: true });
  connect();
}

/**
 * The open conversations and the Coordinator, plus the closed ones when the
 * list holds them. A page showing a conversation absent from these rereads
 * itself.
 */
function listedIdentities(response: ProductConversationListResponse): ReadonlySet<string> {
  const identities = new Set(response.product_conversations.map((row) => row.product_conversation_id));
  if (response.coordinator) identities.add(response.coordinator.product_conversation_id);
  return identities;
}

/**
 * What a list row says about its transcript rows (the `/api/conversations`
 * rows the conversation store holds): which rows exist, which is latest, the
 * root's slug and title, the lifecycle, and the presentation and attention,
 * which follow the latest row's state.
 */
function transcriptSignature(rows: readonly ProductConversationListRow[]): string {
  return JSON.stringify(rows
    .map((row) => [
      row.product_conversation_id,
      row.latest_transcript_row_id,
      row.canonical_root,
      row.lifecycle,
      row.presentation,
      row.attention,
    ])
    .sort(([a], [b]) => String(a).localeCompare(String(b))));
}

let sentTranscriptSignature: string | null = null;
const transcriptListeners = new Set<() => void>();

/**
 * Called when the transcript rows may have changed: on each connection's
 * first list, and when a list changes what its rows say about them.
 */
export function subscribeTranscriptRowsMayHaveChanged(listener: () => void): () => void {
  transcriptListeners.add(listener);
  return () => { transcriptListeners.delete(listener); };
}

function applyList(response: ProductConversationListResponse, history: boolean, connected: boolean): void {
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
  // A connection's first list may lack conversations deleted while it was
  // down; later lists follow from changes this page also receives.
  if (connected) notifyProductConversationsReconciled(listedIdentities(response));
  const signature = transcriptSignature(response.product_conversations);
  if (connected || signature !== sentTranscriptSignature) {
    sentTranscriptSignature = signature;
    transcriptListeners.forEach((listener) => listener());
  }
}

function disconnect(): void {
  if (stream?.firstListTimeout != null) window.clearTimeout(stream.firstListTimeout);
  stream?.close();
  stream = null;
  if (reconnectTimer !== null) window.clearTimeout(reconnectTimer);
  reconnectTimer = null;
}

/** Open the list stream for the lists the mounted surfaces need. */
function connect(): void {
  disconnect();
  const history = historyDemand > 0;
  const opened: OpenStream = { close: () => {}, history, firstListTimeout: null };
  const failed = (message: string) => {
    if (stream !== opened) return;
    disconnect();
    publish({ ...snapshot, retrying: false, retryOutcome: answered(false), error: message });
    if (listeners.size > 0) {
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = null;
        connect();
      }, reconnectDelayMs);
      reconnectDelayMs = Math.min(reconnectDelayMs * 2, RECONNECT_MAX_MS);
    }
  };
  stream = opened;
  opened.firstListTimeout = window.setTimeout(() => {
    opened.firstListTimeout = null;
    failed('the server did not answer in time');
  }, REQUEST_TIMEOUT_MS);
  opened.close = productConversationStream.open(history ? 'all' : 'open', {
    onList: (list) => {
      if (stream !== opened) return;
      const connected = opened.firstListTimeout !== null;
      if (connected) {
        window.clearTimeout(opened.firstListTimeout!);
        opened.firstListTimeout = null;
      }
      reconnectDelayMs = RECONNECT_FIRST_MS;
      applyList(list.list, history, connected);
    },
    onError: failed,
  });
}

/** Apply an optimistic change (rename, close, delete) to the shared rows. */
export function updateProductConversationRows(
  updater: (rows: readonly ProductConversationListRow[]) => readonly ProductConversationListRow[],
): void {
  const rows = updater(snapshot.rows);
  if (rows === snapshot.rows) return;
  const closed = (list: readonly ProductConversationListRow[]) => list.filter(isClosed).length;
  const historyCount = snapshot.historyCount === null
    ? null
    : Math.max(0, snapshot.historyCount + closed(rows) - closed(snapshot.rows));
  writeCache({ ...snapshot, rows, historyCount });
  publish({ ...snapshot, rows, historyCount });
}

/**
 * Keep the list stream open while `listener` is subscribed. The list store
 * connects when its first listener subscribes and disconnects after the last
 * one leaves.
 */
export function subscribeProductConversationList(listener: () => void): () => void {
  listeners.add(listener);
  if (listeners.size === 1) {
    window.addEventListener('online', reconnectWhenOnline);
    connect();
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      window.removeEventListener('online', reconnectWhenOnline);
      disconnect();
      reconnectDelayMs = RECONNECT_FIRST_MS;
    }
  };
}

/** Back online: a stream waiting to reconnect connects now. */
function reconnectWhenOnline(): void {
  if (reconnectTimer === null) return;
  reconnectDelayMs = RECONNECT_FIRST_MS;
  connect();
}

export function getProductConversationListSnapshot(): ProductConversationListSnapshot {
  return snapshot;
}

/**
 * Lists closed conversations while `wanted`: the stream then sends every
 * conversation. Otherwise it sends open ones, and the closed rows already
 * held are kept.
 */
export function useProductConversationHistory(wanted: boolean): void {
  useEffect(() => {
    if (!wanted) return;
    historyDemand += 1;
    if (listeners.size > 0 && stream?.history !== true) connect();
    return () => {
      historyDemand -= 1;
      if (historyDemand === 0 && listeners.size > 0 && stream?.history === true) connect();
    };
  }, [wanted]);
}

/** The one product conversation list every surface renders from. */
export function useProductConversationList(): ProductConversationListSnapshot {
  return useSyncExternalStore(
    subscribeProductConversationList,
    getProductConversationListSnapshot,
    getProductConversationListSnapshot,
  );
}

export const __testing = {
  reset: resetForTests,
  /** Re-read the snapshot from the current cache, as a fresh page load would. */
  resetCachedSnapshotForTests(): void {
    snapshot = initialSnapshot();
  },
  cacheKey: CACHE_KEY,
};

let restoreStreamDouble: (() => void) | null = null;

/**
 * Tests start from an empty list store whose stream sends the mocked list
 * read; a test of the stream itself replaces `productConversationStream.open`.
 */
function resetForTests(): void {
  restoreStreamDouble?.();
  restoreStreamDouble = serveProductConversationStreamFromListRead();
  window.removeEventListener('online', reconnectWhenOnline);
  listeners.clear();
  disconnect();
  reconnectDelayMs = RECONNECT_FIRST_MS;
  historyDemand = 0;
  sentTranscriptSignature = null;
  transcriptListeners.clear();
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
