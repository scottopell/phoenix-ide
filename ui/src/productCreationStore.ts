import type { CreateProductConversationRequest, ModelEffort } from './api';

const DATABASE_NAME = 'phoenix-product-creation';
const DATABASE_VERSION = 1;
const REQUEST_STORE = 'requests';
const ACTIVE_REQUEST_KEY = 'phoenix-active-product-create-request';

export type PendingCreationRequest =
  | { readonly version: 3; readonly kind: 'uncertain'; readonly request: CreateProductConversationRequest; readonly managedProjectId?: string; readonly expectedRoots?: [string, string][]; readonly recoveryOriginalRequestId?: string; readonly recoveryOriginalRequest?: CreateProductConversationRequest; readonly recoveryDraftObjective?: string; recoveryDraftRevision?: number }
  | { readonly version: 3; readonly kind: 'paused'; readonly request: CreateProductConversationRequest; readonly managedProjectId: string; readonly expectedRoots: [string, string][]; readonly guidance: string }
  | { readonly version: 3; readonly kind: 'recovery-ready'; readonly request: CreateProductConversationRequest; readonly managedProjectId: string; readonly expectedRoots: [string, string][]; readonly guidance: string; readonly successorRequestId: string; readonly recoveryDraftObjective?: string; recoveryDraftRevision?: number }
  | { readonly version: 3; readonly kind: 'managed-accepted'; readonly request: CreateProductConversationRequest; readonly managedProjectId: string; readonly expectedRoots?: [string, string][]; readonly productConversationId: string }
  | { readonly version: 3; readonly kind: 'accepted'; readonly requestId: string; readonly productConversationId: string };

export type FreshProjectRecovery = Extract<PendingCreationRequest, { kind: 'paused' | 'recovery-ready' }> | (Extract<PendingCreationRequest, { kind: 'uncertain' }> & { readonly recoveryOriginalRequestId: string });

export function creationRequestId(pending: PendingCreationRequest): string {
  return pending.kind === 'accepted' ? pending.requestId : pending.kind === 'recovery-ready' ? pending.successorRequestId : pending.request.request_id;
}

function isCreateRequest(value: unknown): value is CreateProductConversationRequest {
  if (!value || typeof value !== 'object') return false;
  const request = value as Record<string, unknown>;
  const efforts: readonly ModelEffort[] = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'];
  return typeof request['request_id'] === 'string' && request['request_id'].length > 0
    && typeof request['cwd'] === 'string'
    && typeof request['objective'] === 'string'
    && typeof request['model'] === 'string' && request['model'].length > 0
    && (request['effort'] == null || efforts.some((effort) => effort === request['effort']))
    && (request['llm_language'] == null || typeof request['llm_language'] === 'string')
    && (request['workspace'] === undefined || request['workspace'] === 'managed_worktree' || request['workspace'] === 'use_this_checkout')
    && (request['images'] === undefined || (Array.isArray(request['images']) && request['images'].every((image: unknown) =>
      image !== null && typeof image === 'object'
      && 'data' in image && typeof image.data === 'string'
      && 'media_type' in image && typeof image.media_type === 'string')));
}

export function parsePendingCreationRequest(value: unknown): PendingCreationRequest | null {
  if (!value || typeof value !== 'object') return null;
  const stored = value as Record<string, unknown>;
  if (stored['version'] !== 3 || (stored['kind'] !== 'uncertain' && stored['kind'] !== 'accepted' && stored['kind'] !== 'managed-accepted' && stored['kind'] !== 'paused' && stored['kind'] !== 'recovery-ready')) return null;
  if ((stored['kind'] === 'uncertain' || stored['kind'] === 'paused' || stored['kind'] === 'managed-accepted' || stored['kind'] === 'recovery-ready') && isCreateRequest(stored['request'])
    && (stored['managedProjectId'] === undefined || (typeof stored['managedProjectId'] === 'string' && stored['managedProjectId'].length > 0))) {
    const roots = stored['expectedRoots'];
    if (roots !== undefined) {
      const roles = Array.isArray(roots) && roots.length === 1
        ? ['git_checkout'] : ['git_checkout', 'git_checkout', 'directory'];
      if (!Array.isArray(roots) || roots.length !== roles.length || !roots.every((root: unknown, index: number) =>
        Array.isArray(root) && root.length === 2 && root[0] === roles[index]
        && typeof root[1] === 'string' && root[1].length > 0)) return null;
    }
    if (roots !== undefined && !stored['managedProjectId']) return null;
    if (stored['kind'] === 'managed-accepted') {
      if (!stored['managedProjectId'] || typeof stored['productConversationId'] !== 'string' || !stored['productConversationId']) return null;
      return { version: 3, kind: 'managed-accepted', request: stored['request'], managedProjectId: stored['managedProjectId'] as string, ...(roots ? { expectedRoots: roots as [string, string][] } : {}), productConversationId: stored['productConversationId'] };
    }
    if (stored['kind'] === 'recovery-ready') {
      if (typeof stored['guidance'] !== 'string' || !stored['managedProjectId'] || !roots
        || typeof stored['successorRequestId'] !== 'string' || !stored['successorRequestId']
        || stored['request'].request_id === stored['successorRequestId']) return null;
      if (stored['recoveryDraftObjective'] !== undefined && typeof stored['recoveryDraftObjective'] !== 'string') return null;
      if (stored['recoveryDraftRevision'] !== undefined && (!Number.isSafeInteger(stored['recoveryDraftRevision']) || (stored['recoveryDraftRevision'] as number) < 0)) return null;
      return { version: 3, kind: 'recovery-ready', request: stored['request'], managedProjectId: stored['managedProjectId'] as string, expectedRoots: roots as [string, string][], guidance: stored['guidance'], successorRequestId: stored['successorRequestId'] as string, ...(typeof stored['recoveryDraftObjective'] === 'string' ? { recoveryDraftObjective: stored['recoveryDraftObjective'] } : {}), ...(typeof stored['recoveryDraftRevision'] === 'number' ? { recoveryDraftRevision: stored['recoveryDraftRevision'] } : {}) };
    }
    if (stored['kind'] === 'paused' && (typeof stored['guidance'] !== 'string' || !stored['managedProjectId'] || !roots)) return null;
    if (stored['kind'] === 'paused') return { version: 3, kind: 'paused', request: stored['request'], managedProjectId: stored['managedProjectId'] as string, expectedRoots: roots as [string, string][], guidance: stored['guidance'] as string };
    if (stored['recoveryOriginalRequestId'] !== undefined && (typeof stored['recoveryOriginalRequestId'] !== 'string' || !stored['recoveryOriginalRequestId'])) return null;
    if (stored['recoveryOriginalRequest'] !== undefined && !isCreateRequest(stored['recoveryOriginalRequest'])) return null;
    if (stored['recoveryDraftObjective'] !== undefined && typeof stored['recoveryDraftObjective'] !== 'string') return null;
    if (stored['recoveryDraftRevision'] !== undefined && (!Number.isSafeInteger(stored['recoveryDraftRevision']) || (stored['recoveryDraftRevision'] as number) < 0)) return null;
    return { version: 3, kind: 'uncertain', request: stored['request'], ...(stored['managedProjectId'] ? { managedProjectId: stored['managedProjectId'] as string, ...(roots ? { expectedRoots: roots as [string, string][] } : {}) } : {}), ...(stored['recoveryOriginalRequestId'] ? { recoveryOriginalRequestId: stored['recoveryOriginalRequestId'] as string } : {}), ...(stored['recoveryOriginalRequest'] ? { recoveryOriginalRequest: stored['recoveryOriginalRequest'] as CreateProductConversationRequest } : {}), ...(typeof stored['recoveryDraftObjective'] === 'string' ? { recoveryDraftObjective: stored['recoveryDraftObjective'] } : {}), ...(typeof stored['recoveryDraftRevision'] === 'number' ? { recoveryDraftRevision: stored['recoveryDraftRevision'] } : {}) };

  }
  if (stored['kind'] === 'accepted'
    && typeof stored['requestId'] === 'string' && stored['requestId']
    && typeof stored['productConversationId'] === 'string' && stored['productConversationId']) {
    return {
      version: 3,
      kind: 'accepted',
      requestId: stored['requestId'],
      productConversationId: stored['productConversationId'],
    };
  }
  return null;
}

let databasePromise: Promise<IDBDatabase> | null = null;

function openDatabase(): Promise<IDBDatabase> {
  if (databasePromise) return databasePromise;
  databasePromise = new Promise((resolve, reject) => {
    let settled = false;
    let timeout = 0;
    function fail(error: Error): void {
      if (settled) return;
      settled = true;
      window.clearTimeout(timeout);
      reject(error);
    }
    timeout = window.setTimeout(() => {
      fail(new Error('Opening creation recovery storage timed out.'));
    }, 5000);
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(DATABASE_NAME, DATABASE_VERSION);
    } catch (error) {
      fail(error instanceof Error ? error : new Error('Unable to open creation recovery storage.'));
      return;
    }
    request.onupgradeneeded = () => {
      const database = request.result;
      if (!database.objectStoreNames.contains(REQUEST_STORE)) database.createObjectStore(REQUEST_STORE);
    };
    request.onsuccess = () => {
      const database = request.result;
      if (settled) {
        database.close();
        return;
      }
      settled = true;
      window.clearTimeout(timeout);
      database.onversionchange = () => {
        database.close();
        databasePromise = null;
      };
      resolve(database);
    };
    request.onerror = () => fail(request.error ?? new Error('Unable to open creation recovery storage.'));
    request.onblocked = () => fail(new Error('Creation recovery storage is blocked by another browser context.'));
  });
  void databasePromise.catch(() => { databasePromise = null; });
  return databasePromise;
}

function transactionComplete(transaction: IDBTransaction): Promise<void> {
  return new Promise((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error ?? new Error('Creation recovery storage transaction failed.'));
    transaction.onabort = () => reject(transaction.error ?? new Error('Creation recovery storage transaction was aborted.'));
  });
}

export function activeProductCreationRequestId(): string | null {
  try {
    return sessionStorage.getItem(ACTIVE_REQUEST_KEY);
  } catch {
    return null;
  }
}

export function activateProductCreationRequest(requestId: string): void {
  sessionStorage.setItem(ACTIVE_REQUEST_KEY, requestId);
}

export function clearActiveProductCreationRequestId(requestId: string): void {
  if (activeProductCreationRequestId() === requestId) sessionStorage.removeItem(ACTIVE_REQUEST_KEY);
}

export async function readProductCreationRequest(requestId: string): Promise<PendingCreationRequest | null> {
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readonly');
  const request = transaction.objectStore(REQUEST_STORE).get(requestId);
  const stored = await new Promise<unknown>((resolve, reject) => {
    request.onsuccess = () => resolve(request.result as unknown);
    request.onerror = () => reject(request.error ?? new Error('Unable to read creation recovery state.'));
  });
  await transactionComplete(transaction);
  if (stored === undefined) return null;
  const pending = parsePendingCreationRequest(stored);
  if (!pending || creationRequestId(pending) !== requestId) {
    throw new Error('Saved creation recovery state is invalid; the original request must remain active.');
  }
  return pending;
}

export async function storeProductCreationRequest(pending: PendingCreationRequest): Promise<void> {
  const requestId = creationRequestId(pending);
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readwrite');
  transaction.objectStore(REQUEST_STORE).put(pending, requestId);
  await transactionComplete(transaction);
}

export async function listFreshProjectRecoveries(): Promise<FreshProjectRecovery[]> {
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readonly');
  const values = await new Promise<unknown[]>((resolve, reject) => {
    const request = transaction.objectStore(REQUEST_STORE).getAll();
    request.onsuccess = () => resolve(request.result as unknown[]);
    request.onerror = () => reject(request.error ?? new Error('Unable to list Project recovery state.'));
  });
  await transactionComplete(transaction);
  const records = values.map(parsePendingCreationRequest);
  const superseded = new Set(records.flatMap(item => item?.kind === 'recovery-ready' ? [item.request.request_id]
    : item?.kind === 'uncertain' && item.recoveryOriginalRequestId ? [item.recoveryOriginalRequestId] : []));
  return records.filter((item): item is FreshProjectRecovery =>
    (item?.kind === 'paused' && !superseded.has(item.request.request_id))
    || item?.kind === 'recovery-ready' || (item?.kind === 'uncertain' && item.recoveryOriginalRequestId !== undefined));
}

export async function saveFreshProjectRecoveryDraft(successorRequestId: string, objective: string, expectedRevision: number): Promise<number> {
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readwrite');
  const store = transaction.objectStore(REQUEST_STORE);
  let saved = false;
  const existing = store.get(successorRequestId);
  existing.onsuccess = () => {
    const previous = parsePendingCreationRequest(existing.result);
    if ((previous?.kind === 'recovery-ready' || (previous?.kind === 'uncertain' && previous.recoveryOriginalRequestId))
      && (previous.recoveryDraftRevision ?? 0) === expectedRevision) {
      store.put({ ...previous, recoveryDraftObjective: objective, recoveryDraftRevision: expectedRevision + 1 }, successorRequestId);
      saved = true;
    }
  };
  await transactionComplete(transaction);
  if (!saved) throw new Error('Project recovery draft changed in another tab or the recovery is no longer editable. Reload the recovery before editing further.');
  return expectedRevision + 1;
}


export async function saveFreshProjectRecovery(pending: Extract<PendingCreationRequest, { kind: 'recovery-ready' }>): Promise<void> {
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readwrite');
  const store = transaction.objectStore(REQUEST_STORE);
  let allowed = false;
  const existing = store.get(pending.successorRequestId);
  existing.onsuccess = () => {
    if (existing.result !== undefined) {
      const previous = parsePendingCreationRequest(existing.result);
      if (previous?.kind === 'recovery-ready' && previous.successorRequestId === pending.successorRequestId
        && JSON.stringify(previous.request) === JSON.stringify(pending.request)
        && previous.managedProjectId === pending.managedProjectId
        && JSON.stringify(previous.expectedRoots) === JSON.stringify(pending.expectedRoots)) allowed = true;
      return;
    }
    const original = store.get(pending.request.request_id);
    original.onsuccess = () => {
      const previous = parsePendingCreationRequest(original.result);
      if (previous?.kind !== 'paused' || JSON.stringify(previous.request) !== JSON.stringify(pending.request)
        || previous.managedProjectId !== pending.managedProjectId
        || JSON.stringify(previous.expectedRoots) !== JSON.stringify(pending.expectedRoots)) return;
      store.add(pending, pending.successorRequestId);
      store.delete(pending.request.request_id);
      allowed = true;
    };
  };
  await transactionComplete(transaction);
  if (!allowed) throw new Error('Another tab has saved a different recovery for this Project. No request was sent.');
}

export async function bindFreshProjectIntent(
  successorRequestId: string,
  pending: Extract<PendingCreationRequest, { kind: 'uncertain' }>,
): Promise<void> {
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readwrite');
  const store = transaction.objectStore(REQUEST_STORE);
  let allowed = false;
  const existing = store.get(successorRequestId);
  existing.onsuccess = () => {
    const previous = parsePendingCreationRequest(existing.result);
    if (!previous || pending.request.request_id !== successorRequestId) return;
    if (previous.kind === 'recovery-ready'
      && previous.successorRequestId === successorRequestId) {
      store.put({ ...pending, recoveryOriginalRequestId: previous.request.request_id, recoveryOriginalRequest: previous.request, ...(previous.recoveryDraftObjective !== undefined ? { recoveryDraftObjective: previous.recoveryDraftObjective } : {}), ...(previous.recoveryDraftRevision !== undefined ? { recoveryDraftRevision: previous.recoveryDraftRevision } : {}) }, successorRequestId);
      allowed = true;
    } else if ((previous.kind === 'uncertain' || previous.kind === 'paused')
      && JSON.stringify(previous.request) === JSON.stringify(pending.request)
      && previous.managedProjectId === pending.managedProjectId
      && JSON.stringify(previous.expectedRoots) === JSON.stringify(pending.expectedRoots)) allowed = true;
  };
  await transactionComplete(transaction);
  if (!allowed) throw new Error('Another tab already bound a different intent to this recovery. No request was sent.');
}

export async function pauseProductCreationRequest(pending: Extract<PendingCreationRequest, { kind: 'paused' }>): Promise<void> {
  const requestId = creationRequestId(pending);
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readwrite');
  const store = transaction.objectStore(REQUEST_STORE);
  let written = false;
  const existing = store.get(requestId);
  existing.onsuccess = () => {
    const previous = parsePendingCreationRequest(existing.result);
    if (previous && (previous.kind === 'uncertain' || previous.kind === 'paused')) {
      store.put(pending, requestId);
      written = true;
    }
  };
  await transactionComplete(transaction);
  if (!written) throw new Error('Creation recovery state changed before it could be paused.');
}

export async function clearProductCreationRequest(requestId: string): Promise<void> {
  const database = await openDatabase();
  const transaction = database.transaction(REQUEST_STORE, 'readwrite');
  transaction.objectStore(REQUEST_STORE).delete(requestId);
  await transactionComplete(transaction);
  clearActiveProductCreationRequestId(requestId);
}
