import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  activeProductCreationRequestId,
  activateProductCreationRequest,
  clearActiveProductCreationRequestId,
  clearProductCreationRequest,
  parsePendingCreationRequest,
  pauseProductCreationRequest,
  readProductCreationRequest,
  storeProductCreationRequest,
} from './productCreationStore';

const activeRequestKey = 'phoenix-active-product-create-request';
const records = new Map<IDBValidKey, unknown>();
let priorIndexedDb: IDBFactory;

function fakeRequest(): Record<string, unknown> {
  return { result: undefined, error: null, onsuccess: null, onerror: null };
}

function installIndexedDb(): void {
  const database = {
    objectStoreNames: { contains: () => true },
    close: vi.fn(),
    onversionchange: null,
    transaction: () => {
      const transaction = {
        error: null,
        oncomplete: null as (() => void) | null,
        onerror: null as (() => void) | null,
        onabort: null as (() => void) | null,
        objectStore: () => ({
          put: (value: unknown, key: IDBValidKey) => {
            records.set(key, value);
            queueMicrotask(() => transaction.oncomplete?.());
          },
          get: (key: IDBValidKey) => {
            const request = fakeRequest();
            queueMicrotask(() => {
              request['result'] = records.get(key);
              (request['onsuccess'] as (() => void) | null)?.();
              queueMicrotask(() => transaction.oncomplete?.());
            });
            return request;
          },
          delete: (key: IDBValidKey) => {
            records.delete(key);
            queueMicrotask(() => transaction.oncomplete?.());
          },
        }),
      };
      return transaction;
    },
  };
  const indexedDb = {
    open: () => {
      const request: Record<string, unknown> & {
        result: unknown;
        onsuccess: (() => void) | null;
      } = {
        ...fakeRequest(),
        result: undefined,
        onsuccess: null,
        onupgradeneeded: null,
      };
      queueMicrotask(() => {
        request.result = database;
        request.onsuccess?.();
      });
      return request;
    },
  };
  globalThis.indexedDB = indexedDb as unknown as IDBFactory;
}

describe('product creation recovery records', () => {
  beforeAll(() => {
    priorIndexedDb = globalThis.indexedDB;
    installIndexedDb();
  });

  afterAll(() => {
    globalThis.indexedDB = priorIndexedDb;
  });

  beforeEach(() => {
    records.clear();
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => vi.restoreAllMocks());

  it('persists a complete image request outside localStorage', async () => {
    const image = { data: 'a'.repeat(5_500_000), media_type: 'image/png' };
    const stored = {
      version: 3 as const,
      kind: 'uncertain' as const,
      request: {
        request_id: 'request-1',
        cwd: '/repo',
        objective: 'Create with image',
        model: 'model-1',
        effort: 'high' as const,
        llm_language: null,
        images: [image],
      },
    };
    const localWrite = vi.spyOn(localStorage, 'setItem');

    await storeProductCreationRequest(stored);
    expect(activeProductCreationRequestId()).toBeNull();
    activateProductCreationRequest('request-1');

    expect(await readProductCreationRequest('request-1')).toEqual(stored);
    expect(localWrite).not.toHaveBeenCalled();
    expect(activeProductCreationRequestId()).toBe('request-1');
    await clearProductCreationRequest('request-1');
    expect(activeProductCreationRequestId()).toBeNull();
    localWrite.mockRestore();
  });

  it.each([
    null,
    { version: 2, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' },
    { version: 3, kind: 'accepted', requestId: '', productConversationId: 'product-1' },
    { version: 3, kind: 'uncertain', request: { request_id: 'request-1' } },
    { version: 3, kind: 'uncertain', request: { request_id: 'request-1', cwd: '/repo', objective: 'x', model: 'm', images: [{}] } },
    { version: 3, kind: 'uncertain', request: { request_id: 'request-1', cwd: '/repo', objective: 'x', model: 'm', workspace: 'worktree' } },
    { version: 3, kind: 'uncertain', request: { request_id: 'request-1', cwd: '/repo', objective: 'x', model: 'm', workspace: null } },
  ])('rejects an invalid recovery record: %j', (stored) => {
    expect(parsePendingCreationRequest(stored)).toBeNull();
  });

  it.each([
    [undefined, 'managed_worktree'],
    ['managed_worktree', 'managed_worktree'],
    ['use_this_checkout', 'use_this_checkout'],
  ])('replays the recorded workspace choice (%s) and reads an old record as managed', (workspace, expected) => {
    const request = { request_id: 'request-1', cwd: '/repo', objective: 'x', model: 'm', ...(workspace ? { workspace } : {}) };
    const parsed = parsePendingCreationRequest({ version: 3, kind: 'uncertain', request });
    expect(parsed).toEqual({ version: 3, kind: 'uncertain', request });
    expect(parsed?.kind === 'uncertain' ? parsed.request.workspace ?? 'managed_worktree' : null).toBe(expected);
  });

  it('preserves the managed Project route across uncertain submission recovery', async () => {
    const request = { request_id: 'managed-request', cwd: '/repo', objective: 'x', model: 'm' };
    const stored = { version: 3 as const, kind: 'uncertain' as const, request, managedProjectId: 'project-1' };
    await storeProductCreationRequest(stored);
    expect(await readProductCreationRequest(request.request_id)).toEqual(stored);
    expect(parsePendingCreationRequest({ ...stored, managedProjectId: '' })).toBeNull();
  });

  it('persists accepted managed identity and captured recipe, including legacy requests without roots', async () => {
    const request = { request_id: 'managed-request', cwd: '/repo', objective: 'original', model: 'm' };
    const legacy = { version: 3 as const, kind: 'managed-accepted' as const, request, managedProjectId: 'project-1', productConversationId: 'product-1' };
    const captured = { ...legacy, expectedRoots: [['git_checkout', '/repo'], ['git_checkout', '/other'], ['directory', '/shared']] as [string, string][] };
    await storeProductCreationRequest(captured);
    expect(await readProductCreationRequest(request.request_id)).toEqual(captured);
    expect(parsePendingCreationRequest(legacy)).toEqual(legacy);
    expect(parsePendingCreationRequest({ ...captured, managedProjectId: '' })).toBeNull();
    expect(parsePendingCreationRequest({ ...captured, productConversationId: '' })).toBeNull();
  });

  it('persists and reloads a paused single-checkout request through the store compare', async () => {
    const request = { request_id: 'single-request', cwd: '/repo', objective: 'original', model: 'm' };
    const expectedRoots: [string, string][] = [['git_checkout', '/repo']];
    const uncertain = { version: 3 as const, kind: 'uncertain' as const, request, managedProjectId: 'project-1', expectedRoots };
    const paused = { ...uncertain, kind: 'paused' as const, guidance: 'Restore root' };
    await storeProductCreationRequest(uncertain);
    await pauseProductCreationRequest(paused);
    expect(await readProductCreationRequest(request.request_id)).toEqual(paused);
  });

  it.each([
    { expectedRoots: [] }, { expectedRoots: [['git_checkout', '']] }, { expectedRoots: [['directory', '/repo']] },
    { expectedRoots: [['git_checkout', '/repo'], ['git_checkout', '/second']] },
    { expectedRoots: [['git_checkout', '/repo'], ['directory', '/shared'], ['git_checkout', '/second']] },
    { expectedRoots: [['git_checkout', '/repo'], ['git_checkout', '/second'], ['directory', '']] },
  ])('rejects malformed captured roots: $expectedRoots', ({ expectedRoots }) => {
    const request = { request_id: 'single-request', cwd: '/repo', objective: 'original', model: 'm' };
    expect(parsePendingCreationRequest({ version: 3, kind: 'uncertain', request, managedProjectId: 'project-1', expectedRoots })).toBeNull();
  });

  it('does not let a delayed paused write replace accepted or cleared recovery state', async () => {
    const request = { request_id: 'managed-request', cwd: '/repo', objective: 'original', model: 'm' };
    const uncertain = { version: 3 as const, kind: 'uncertain' as const, request, managedProjectId: 'project-1' };
    const paused = { ...uncertain, kind: 'paused' as const, expectedRoots: [['git_checkout', '/repo'], ['git_checkout', '/repo2'], ['directory', '/shared']] as [string, string][], guidance: 'Restore root' };
    const accepted = { ...uncertain, kind: 'managed-accepted' as const, productConversationId: 'product-1' };
    await storeProductCreationRequest(uncertain);
    await pauseProductCreationRequest(paused);
    expect(await readProductCreationRequest(request.request_id)).toEqual(paused);
    await storeProductCreationRequest(accepted);
    await expect(pauseProductCreationRequest(paused)).rejects.toThrow('recovery state changed');
    expect(await readProductCreationRequest(request.request_id)).toEqual(accepted);
    await clearProductCreationRequest(request.request_id);
    await expect(pauseProductCreationRequest(paused)).rejects.toThrow('recovery state changed');
    expect(await readProductCreationRequest(request.request_id)).toBeNull();
  });

  it('rejects a saved recipe without its managed Project identity', () => {
    const request = { request_id: 'request-1', cwd: '/repo', objective: 'x', model: 'm' };
    const expectedRoots = [['git_checkout', '/repo'], ['git_checkout', '/other'], ['directory', '/shared']];
    expect(parsePendingCreationRequest({ version: 3, kind: 'uncertain', request, expectedRoots })).toBeNull();
  });

  it('does not discard malformed persisted recovery state', async () => {
    records.set('request-1', { version: 3, kind: 'uncertain', request: { request_id: 'request-1' } });
    activateProductCreationRequest('request-1');
    await expect(readProductCreationRequest('request-1')).rejects.toThrow('Saved creation recovery state is invalid');
    expect(activeProductCreationRequestId()).toBe('request-1');
    expect(records.has('request-1')).toBe(true);
  });

  it('does not clear a newer request pointer when an older request completes', () => {
    sessionStorage.setItem(activeRequestKey, 'request-2');

    clearActiveProductCreationRequestId('request-1');

    expect(activeProductCreationRequestId()).toBe('request-2');
    clearActiveProductCreationRequestId('request-2');
    expect(activeProductCreationRequestId()).toBeNull();
  });
});
