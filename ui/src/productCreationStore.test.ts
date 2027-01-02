import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  activeProductCreationRequestId,
  activateProductCreationRequest,
  clearActiveProductCreationRequestId,
  clearProductCreationRequest,
  listFreshProjectRecoveries,
  saveFreshProjectRecovery,
  bindFreshProjectIntent,
  parsePendingCreationRequest,
  pauseProductCreationRequest,
  readProductCreationRequest,
  storeProductCreationRequest,
} from './productCreationStore';

const activeRequestKey = 'phoenix-active-product-create-request';
const records = new Map<IDBValidKey, unknown>();
let priorIndexedDb: IDBFactory;
let abortNextAdd = false;

function fakeRequest(): Record<string, unknown> {
  return { result: undefined, error: null, onsuccess: null, onerror: null };
}

function installIndexedDb(): void {
  const database = {
    objectStoreNames: { contains: () => true },
    close: vi.fn(),
    onversionchange: null,
    transaction: () => {
      let aborted = false;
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
          add: (value: unknown, key: IDBValidKey) => {
            if (abortNextAdd) {
              abortNextAdd = false;
              aborted = true;
              queueMicrotask(() => transaction.onabort?.());
              return;
            }
            if (records.has(key)) throw new Error('ConstraintError');
            records.set(key, value);
            queueMicrotask(() => transaction.oncomplete?.());
          },
          getAll: () => {
            const request = fakeRequest();
            queueMicrotask(() => {
              request['result'] = [...records.values()];
              (request['onsuccess'] as (() => void) | null)?.();
              queueMicrotask(() => transaction.oncomplete?.());
            });
            return request;
          },
          get: (key: IDBValidKey) => {
            const request = fakeRequest();
            queueMicrotask(() => {
              request['result'] = records.get(key);
              (request['onsuccess'] as (() => void) | null)?.();
              queueMicrotask(() => queueMicrotask(() => { if (!aborted) transaction.oncomplete?.(); }));
            });
            return request;
          },
          delete: (key: IDBValidKey) => {
            if (aborted) return;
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
    abortNextAdd = false;
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => vi.restoreAllMocks());

  it('discovers a paused request without exposing a superseded original twice', async () => {
    const paused = { version: 3 as const, kind: 'paused' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Preserved', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][], guidance: 'Restore' };
    await storeProductCreationRequest(paused);
    expect(await listFreshProjectRecoveries()).toEqual([paused]);
    const ready = { ...paused, kind: 'recovery-ready' as const, successorRequestId: 'successor' };
    await saveFreshProjectRecovery(ready);
    expect(await listFreshProjectRecoveries()).toEqual([ready]);
  });

  it('discovers a managed uncertain original without requiring a successor', async () => {
    const uncertain = { version: 3 as const, kind: 'uncertain' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Saved', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][] };
    await storeProductCreationRequest(uncertain);
    expect(await listFreshProjectRecoveries()).toEqual([uncertain]);
  });

  it('does not rediscover the settled original after its bound successor pauses again', async () => {
    const original = { version: 3 as const, kind: 'paused' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Original', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][], guidance: 'Restore' };
    await storeProductCreationRequest(original);
    await saveFreshProjectRecovery({ ...original, kind: 'recovery-ready', successorRequestId: 'successor' });
    const intent = { version: 3 as const, kind: 'uncertain' as const,
      request: { ...original.request, request_id: 'successor' },
      managedProjectId: 'project-2', expectedRoots: [['git_checkout', '/other']] as [string, string][] };
    await bindFreshProjectIntent('successor', intent);
    await pauseProductCreationRequest({ ...intent, kind: 'paused', guidance: 'Restore the new Project' });
    const recoveries = await listFreshProjectRecoveries();
    expect(recoveries.map(item => item.request.request_id)).toEqual(['successor']);
  });

  it('retires each ancestor atomically and never revives it after the final accepted request is cleared', async () => {
    const roots: [string, string][] = [['git_checkout', '/repo']];
    const request = { request_id: 'first', cwd: '/repo', objective: 'Keep', model: 'model-1', images: [{ media_type: 'image/png', data: 'image' }] };
    const first = { version: 3 as const, kind: 'paused' as const, request, managedProjectId: 'project-1', expectedRoots: roots, guidance: 'Restore' };
    await storeProductCreationRequest(first);
    const firstReady = { ...first, kind: 'recovery-ready' as const, successorRequestId: 'second' };
    await saveFreshProjectRecovery(firstReady);
    expect(await readProductCreationRequest('first')).toBeNull();
    const second = { version: 3 as const, kind: 'uncertain' as const, request: { ...request, request_id: 'second' }, managedProjectId: 'project-2', expectedRoots: roots };
    await bindFreshProjectIntent('second', second);
    const secondPaused = { ...second, kind: 'paused' as const, guidance: 'Restore again' };
    await pauseProductCreationRequest(secondPaused);
    expect((await listFreshProjectRecoveries()).map(item => item.request.request_id)).toEqual(['second']);
    const secondReady = { ...secondPaused, kind: 'recovery-ready' as const, successorRequestId: 'third' };
    await saveFreshProjectRecovery(secondReady);
    expect(await readProductCreationRequest('second')).toBeNull();
    expect((await listFreshProjectRecoveries()).map(item => item.request.request_id)).toEqual(['second']);
    const third = { ...second, request: { ...request, request_id: 'third' } };
    await bindFreshProjectIntent('third', third);
    await storeProductCreationRequest({ ...third, kind: 'managed-accepted', productConversationId: 'product' });
    await clearProductCreationRequest('third');
    await expect(pauseProductCreationRequest(secondPaused)).rejects.toThrow('recovery state changed');
    await expect(saveFreshProjectRecovery(firstReady)).rejects.toThrow('Another tab');
    await expect(saveFreshProjectRecovery(secondReady)).rejects.toThrow('Another tab');
    expect(await listFreshProjectRecoveries()).toEqual([]);
  });

  it('retains the original when the settlement transaction aborts', async () => {
    const paused = { version: 3 as const, kind: 'paused' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Keep', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][], guidance: 'Restore' };
    await storeProductCreationRequest(paused);
    abortNextAdd = true;
    await expect(saveFreshProjectRecovery({ ...paused, kind: 'recovery-ready', successorRequestId: 'successor' })).rejects.toThrow('aborted');
    expect(await readProductCreationRequest('original')).toEqual(paused);
    expect(await readProductCreationRequest('successor')).toBeNull();
    expect(await listFreshProjectRecoveries()).toEqual([paused]);
  });

  it('does not retire the original for a mismatched or missing settlement', async () => {
    const paused = { version: 3 as const, kind: 'paused' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Keep', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][], guidance: 'Restore' };
    await storeProductCreationRequest(paused);
    const ready = { ...paused, kind: 'recovery-ready' as const, successorRequestId: 'successor' };
    await expect(saveFreshProjectRecovery({ ...ready, managedProjectId: 'other' })).rejects.toThrow('Another tab');
    expect(await readProductCreationRequest('original')).toEqual(paused);
    expect(await readProductCreationRequest('successor')).toBeNull();
  });

  it('stores a durable unbound recovery and atomically binds only the first chosen successor intent', async () => {
    const ready = { version: 3 as const, kind: 'recovery-ready' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Original', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][],
      guidance: 'Restore', successorRequestId: 'successor' };
    await storeProductCreationRequest({ ...ready, kind: 'paused' });
    await saveFreshProjectRecovery(ready);
    expect(await listFreshProjectRecoveries()).toEqual([ready]);
    const intent = { version: 3 as const, kind: 'uncertain' as const,
      request: { request_id: 'successor', cwd: '/other', objective: 'Fresh choice', model: 'model-2' },
      managedProjectId: 'another-project', expectedRoots: [['git_checkout', '/elsewhere']] as [string, string][] };
    await bindFreshProjectIntent('successor', intent);
    expect(records.get('successor')).toMatchObject({ ...intent, recoveryOriginalRequestId: 'original', recoveryOriginalRequest: ready.request });
    expect(await listFreshProjectRecoveries()).toMatchObject([{ ...intent, recoveryOriginalRequestId: 'original', recoveryOriginalRequest: ready.request }]);
    await expect(bindFreshProjectIntent('successor', { ...intent, request: { ...intent.request, objective: 'Other tab choice' } }))
      .rejects.toThrow('different intent');
    expect(records.get('successor')).toMatchObject({ ...intent, recoveryOriginalRequestId: 'original' });
  });

  it('rejects successor binding when the Project identity or ordered roots changed', async () => {
    const ready = { version: 3 as const, kind: 'recovery-ready' as const,
      request: { request_id: 'original', cwd: '/repo', objective: 'Original', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/repo']] as [string, string][],
      guidance: 'Restore', successorRequestId: 'successor' };
    await storeProductCreationRequest({ ...ready, kind: 'paused' });
    await saveFreshProjectRecovery(ready);
    const intent = { version: 3 as const, kind: 'uncertain' as const,
      request: { request_id: 'successor', cwd: '/other', objective: 'Fresh choice', model: 'model-2' },
      managedProjectId: 'project-1', expectedRoots: ready.expectedRoots };
    await bindFreshProjectIntent('successor', intent);
    await expect(bindFreshProjectIntent('successor', { ...intent, managedProjectId: 'project-2' }))
      .rejects.toThrow('different intent');
    await expect(bindFreshProjectIntent('successor', { ...intent, expectedRoots: [['git_checkout', '/changed']] }))
      .rejects.toThrow('different intent');
    expect(records.get('successor')).toMatchObject({ ...intent, recoveryOriginalRequestId: 'original', recoveryOriginalRequest: ready.request });
  });

  it('refuses changed or missing original images before binding a successor', async () => {
    const image = { media_type: 'image/png', data: 'original' };
    const ready = { version: 3 as const, kind: 'recovery-ready' as const,
      request: { request_id: 'original', cwd: '/old', objective: 'Original', model: 'model-1', images: [image] },
      managedProjectId: 'project', expectedRoots: [['git_checkout', '/old']] as [string, string][],
      guidance: 'Restore', successorRequestId: 'successor' };
    await storeProductCreationRequest({ ...ready, kind: 'paused' });
    await saveFreshProjectRecovery(ready);
    const intent = { version: 3 as const, kind: 'uncertain' as const,
      request: { ...ready.request, request_id: 'successor', images: [] },
      managedProjectId: 'project', expectedRoots: ready.expectedRoots };
    await expect(bindFreshProjectIntent('successor', intent)).rejects.toThrow('different intent');
    expect(await readProductCreationRequest('successor')).toMatchObject(ready);
    await bindFreshProjectIntent('successor', { ...intent, request: { ...intent.request, images: [image] } });
    expect(await readProductCreationRequest('successor')).toMatchObject({ request: { images: [image] } });
  });

  it('keeps immutable recovery data separate from tab-local edits and the ordinary draft', async () => {
    const ready = { version: 3 as const, kind: 'recovery-ready' as const,
      request: { request_id: 'original', cwd: '/old', objective: 'Original objective', model: 'model-1' },
      managedProjectId: 'original-project', expectedRoots: [['git_checkout', '/old']] as [string, string][],
      guidance: 'Restore', successorRequestId: 'successor' };
    await storeProductCreationRequest({ ...ready, kind: 'paused' });
    await saveFreshProjectRecovery(ready);
    expect(await readProductCreationRequest('successor')).toMatchObject({ kind: 'recovery-ready', request: ready.request });
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBeNull();
  });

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
