import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { CreateProductConversationRequest, CreateProductConversationResponse, ProductConversationCreationObservation } from '../api';
import { ApiResponseError } from '../api';
import { useCreateConversation } from './useCreateConversation';
import { clearNewConversationDraft, readManagedRecoveryDraft } from '../newConversationDraft';
import * as recoveryDraft from '../newConversationDraft';
import { generateUUID } from '../utils/uuid';
import type { FreshProjectRecovery } from '../productCreationStore';
import { processImageFiles } from '../utils/images';

const { apiMock, generateUUIDMock, creationStoreMock, creationStoreState } = vi.hoisted(() => ({
  apiMock: {
    getEnv: vi.fn().mockResolvedValue({ home_dir: '/home/user' }),
    creationRecoveryDestination: vi.fn<() => Promise<'ordinary' | 'managed' | 'unsupported_project'>>(),
    listRecentManagementRootSuggestions: vi.fn().mockResolvedValue({ suggestions: [] }),
    settlePausedProject: vi.fn(),
    createProductConversation: vi.fn<(request: CreateProductConversationRequest, projectId?: string, expectedRoots?: [string, string][]) => Promise<CreateProductConversationResponse>>(),
    getProductConversationCreation: vi.fn<(requestId: string, signal?: AbortSignal) => Promise<ProductConversationCreationObservation>>(),
  },
  generateUUIDMock: vi.fn(() => 'request-1'),
  creationStoreMock: {
    activeProductCreationRequestId: vi.fn<() => string | null>(),
    activateProductCreationRequest: vi.fn(),
    clearActiveProductCreationRequestId: vi.fn(),
    bindFreshProjectIntent: vi.fn(),
    listFreshProjectRecoveries: vi.fn(),
    saveFreshProjectRecovery: vi.fn(),
    readProductCreationRequest: vi.fn(),
    storeProductCreationRequest: vi.fn(),
    clearProductCreationRequest: vi.fn(),
  },
  creationStoreState: {
    activeRequestId: null as string | null,
    records: new Map<string, unknown>(),
  },
}));

vi.mock('../api', async () => ({
  ...await vi.importActual<typeof import('../api')>('../api'),
  api: apiMock,
}));
vi.mock('../modelsPoller', () => ({ subscribeModels: () => () => {} }));
vi.mock('../utils/images', async () => ({
  ...await vi.importActual<typeof import('../utils/images')>('../utils/images'),
  processImageFiles: vi.fn().mockResolvedValue([{ media_type: 'image/png', data: 'ordinary-image' }]),
}));
vi.mock('../utils/uuid', () => ({ generateUUID: generateUUIDMock }));
vi.mock('../productCreationStore', async () => ({
  ...await vi.importActual<typeof import('../productCreationStore')>('../productCreationStore'),
  ...creationStoreMock,
  pauseProductCreationRequest: creationStoreMock.storeProductCreationRequest,
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

const stageFields = {
  product_conversation_id: 'product-1',
  provisioning_stage: 'materialize_worktree',
  stage_updated_at: '2026-01-01T00:00:00Z',
} as const;
const pending: ProductConversationCreationObservation = {
  ...stageFields,
  kind: 'pending', request_id: 'request-1', status: 'retry_scheduled',
  retry_at: '2026-01-01T00:00:02Z',
  allowed_actions: ['cancel', 'delete'],
};
const failed: ProductConversationCreationObservation = {
  ...stageFields,
  kind: 'failed', request_id: 'request-1', status: 'delivery_failed',
  error: 'Delivery failed', allowed_actions: ['retry_delivery', 'delete'],
};
const cancelled: ProductConversationCreationObservation = {
  ...stageFields,
  kind: 'cancelled', request_id: 'request-1',
  error: null, allowed_actions: ['start_over', 'delete'],
};
const historical: ProductConversationCreationObservation = {
  kind: 'historical_published', request_id: 'request-1', product_conversation_id: 'product-1',
  transcript_row_id: 'transcript-1',
};
const published: ProductConversationCreationObservation = {
  kind: 'published', request_id: 'request-1', product_conversation_id: 'product-1',
  transcript_row_id: 'transcript-1', canonical_route: '/c/canonical-product-1',
};
function storedCreation(): Record<string, unknown> | null {
  const activeRequestId = creationStoreState.activeRequestId;
  const stored = activeRequestId ? creationStoreState.records.get(activeRequestId) : null;
  return stored && typeof stored === 'object' ? stored as Record<string, unknown> : null;
}

function seedStoredCreation(requestId: string, value: unknown): void {
  creationStoreState.activeRequestId = requestId;
  creationStoreState.records.set(requestId, value);
}

function mountCreation() {
  const navigate = vi.fn();
  return { ...renderHook(() => useCreateConversation(navigate)), navigate };
}

async function prepareCreation(hook: ReturnType<typeof mountCreation>) {
  await act(async () => {
    await apiMock.getEnv.mock.results.at(-1)?.value;
    await apiMock.listRecentManagementRootSuggestions.mock.results.at(-1)?.value;
    hook.result.current.setDirStatus('exists');
    hook.result.current.setDraft('Create the original objective');
  });
}

describe('exact-request creation observation', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    sessionStorage.clear();
    localStorage.setItem('phoenix-last-cwd', '/repo');
    localStorage.setItem('phoenix-last-model', 'model-1');
    apiMock.createProductConversation.mockReset().mockResolvedValue({ request_id: 'request-1', product_conversation_id: 'product-1' });
    vi.mocked(generateUUID).mockReset().mockReturnValue('request-1');
    apiMock.getProductConversationCreation.mockReset();
    apiMock.creationRecoveryDestination.mockReset().mockResolvedValue('ordinary');
    generateUUIDMock.mockReset().mockReturnValue('request-1');
    creationStoreState.activeRequestId = null;
    creationStoreState.records.clear();
    creationStoreMock.activeProductCreationRequestId.mockReset().mockImplementation(() => creationStoreState.activeRequestId);
    creationStoreMock.activateProductCreationRequest.mockReset().mockImplementation((requestId: string) => {
      creationStoreState.activeRequestId = requestId;
    });
    creationStoreMock.clearActiveProductCreationRequestId.mockReset().mockImplementation((id: string) => { if (creationStoreState.activeRequestId === id) creationStoreState.activeRequestId = null; });
    creationStoreMock.listFreshProjectRecoveries.mockReset().mockImplementation(async () => [...creationStoreState.records.values()].filter((item): boolean => {
      if (!item || typeof item !== 'object' || !('kind' in item)) return false;
      return item.kind === 'paused' || item.kind === 'recovery-ready' || item.kind === 'managed-accepted' || (item.kind === 'uncertain' && 'managedProjectId' in item && !!item.managedProjectId);
    }));
    creationStoreMock.saveFreshProjectRecovery.mockReset().mockImplementation(async (stored: { successorRequestId: string; request: { request_id: string } }) => { creationStoreState.records.delete(stored.request.request_id); creationStoreState.records.set(stored.successorRequestId, stored); });
    creationStoreMock.bindFreshProjectIntent.mockReset().mockImplementation(async (id: string, stored: unknown) => { creationStoreState.records.set(id, stored); });
    apiMock.settlePausedProject.mockReset();
    creationStoreMock.readProductCreationRequest.mockReset().mockImplementation(async (requestId: string) =>
      creationStoreState.records.get(requestId) ?? null);
    creationStoreMock.storeProductCreationRequest.mockReset().mockImplementation(async (stored: { kind: string; request?: { request_id: string }; requestId?: string }) => {
      const storedRequestId = stored.kind !== 'accepted' ? stored.request!.request_id : stored.requestId!;
      creationStoreState.records.set(storedRequestId, stored);
    });
    creationStoreMock.clearProductCreationRequest.mockReset().mockImplementation(async (requestId: string) => {
      creationStoreState.records.delete(requestId);
      if (creationStoreState.activeRequestId === requestId) creationStoreState.activeRequestId = null;
    });
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
  });

  it('discovers a paused Project without replacing an unrelated ordinary draft or resending', async () => {
    const paused = { version: 3, kind: 'paused', request: { request_id: 'saved', cwd: '/checkout', objective: 'Saved objective', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Restore' };
    creationStoreState.records.set('saved', paused);
    const hook = mountCreation();
    await act(async () => { hook.result.current.setDraft('Unrelated draft'); await Promise.resolve(); await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Unrelated draft');
    expect(hook.result.current.freshProjectRecoveries).toContainEqual(paused);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    await act(async () => { hook.result.current.selectFreshProjectRecovery(paused as never); });
    expect(hook.result.current.missingRootRecovery).toEqual(paused);
    expect(hook.result.current.draft).toBe('Unrelated draft');
    expect(hook.result.current.savedRequest).toEqual(paused.request);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('does not enumerate recoveries while restoring an owned request', async () => {
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request: { request_id: 'request-1', cwd: '/checkout', objective: 'Saved', model: 'model-1' }, managedProjectId: 'project-1', productConversationId: 'product-1' });
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(creationStoreMock.listFreshProjectRecoveries).not.toHaveBeenCalled();
  });

  it('does not overwrite a release failure with delayed discovery results', async () => {
    const discovery = deferred<FreshProjectRecovery[]>();
    creationStoreMock.listFreshProjectRecoveries.mockReturnValue(discovery.promise);
    creationStoreMock.clearProductCreationRequest.mockRejectedValueOnce(new Error('storage failed'));
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Rejected', 400));
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.error).toContain('storage failed');
    await act(async () => { discovery.resolve([]); await discovery.promise; });
    expect(hook.result.current.error).toContain('storage failed');
  });

  it('preserves a legacy tab-local recovery edit on read', () => {
    sessionStorage.setItem('phoenix-managed-recovery-draft', JSON.stringify({ requestId: 'legacy', text: 'Edited before reload' }));
    expect(readManagedRecoveryDraft()).toEqual({ requestId: 'legacy', text: 'Edited before reload' });
    expect(readManagedRecoveryDraft()?.text).toBe('Edited before reload');
  });

  it('rejects edits during delayed restoration of an immutable submission', async () => {
    const pendingRead = deferred<unknown>();
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Original', model: 'model-1', images: [{ media_type: 'image/png', data: 'original-image' }] };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.activeRequestId = 'successor';
    creationStoreMock.readProductCreationRequest.mockImplementation(async () => pendingRead.promise);
    const hook = mountCreation();
    act(() => { hook.result.current.setDraft('My in-flight edit'); });
    await act(async () => { pendingRead.resolve(ready); await pendingRead.promise; await Promise.resolve(); await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('My in-flight edit');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(hook.result.current.images).toEqual([]);
    act(() => { hook.result.current.removeImage(0); });
    expect(hook.result.current.images).toEqual([]);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('returns to the ordinary draft without discarding the saved request', async () => {
    localStorage.setItem('phoenix-new-conversation-draft', 'Ordinary draft');
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Saved objective', model: 'model-1' };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.records.set('successor', ready);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    act(() => hook.result.current.selectFreshProjectRecovery(ready as never));
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    act(() => hook.result.current.setDraft('Must not replace the saved objective'));
    expect(hook.result.current.draft).toBe('Ordinary draft');
    expect(hook.result.current.savedRequest).toEqual(request);
    localStorage.setItem('phoenix-new-conversation-draft', 'Newer text from another tab');
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.draft).toBe('Ordinary draft');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Newer text from another tab');
    expect(readManagedRecoveryDraft()).toBeNull();
    expect(creationStoreState.records.get('successor')).toEqual(ready);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it.each(['before', 'after'] as const)('Back %s an accepted write keeps the winner discoverable and observe-only', async order => {
    localStorage.setItem('phoenix-new-conversation-draft', 'Ordinary draft');
    const request = { request_id: 'request-1', cwd: '/checkout', objective: 'Saved objective', model: 'model-1' };
    const uncertain = { version: 3, kind: 'uncertain', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']] };
    creationStoreState.records.set('request-1', uncertain);
    const write = deferred<void>();
    const writing = deferred<void>();
    creationStoreMock.storeProductCreationRequest.mockImplementationOnce(async stored => {
      writing.resolve();
      await write.promise;
      creationStoreState.records.set('request-1', stored);
    });
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    await act(async () => { await hook.result.current.addImages([new File(['data'], 'ordinary.png', { type: 'image/png' })]); });
    const ordinaryImages = hook.result.current.images;
    expect(ordinaryImages).toEqual([{ media_type: 'image/png', data: 'ordinary-image' }]);
    act(() => hook.result.current.selectFreshProjectRecovery(uncertain as never));
    await act(async () => { await writing.promise; });
    if (order === 'after') await act(async () => { write.resolve(); await write.promise; for (let i = 0; i < 8; i++) await Promise.resolve(); });
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.navigate).not.toHaveBeenCalled();
    expect(hook.result.current.draft).toBe('Ordinary draft');
    expect(hook.result.current.images).toEqual(ordinaryImages);
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary draft');
    if (order === 'before') await act(async () => { write.resolve(); await write.promise; for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(creationStoreState.activeRequestId).toBeNull();
    expect(creationStoreState.records.get('request-1')).toMatchObject({ kind: 'managed-accepted', productConversationId: 'product-1' });
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    const winner = reloaded.result.current.freshProjectRecoveries.find(item => item.kind === 'managed-accepted');
    expect(winner).toBeDefined();
    expect(reloaded.result.current.draft).toBe('Ordinary draft');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary draft');
    expect(reloaded.navigate).not.toHaveBeenCalled();
    act(() => reloaded.result.current.selectFreshProjectRecovery(winner!));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledWith('request-1', expect.any(AbortSignal));
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(reloaded.navigate).not.toHaveBeenCalled();
  });

  it('blocks Back only while published cleanup is in flight and releases it on failure', async () => {
    const request = { request_id: 'request-1', cwd: '/checkout', objective: 'Saved', model: 'model-1' };
    const accepted = { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], productConversationId: 'product-1' };
    creationStoreState.records.set('request-1', accepted);
    const clearing = deferred<void>();
    const started = deferred<void>();
    creationStoreMock.clearProductCreationRequest.mockImplementationOnce(async () => { started.resolve(); await clearing.promise; });
    apiMock.getProductConversationCreation.mockResolvedValue(published);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    act(() => hook.result.current.selectFreshProjectRecovery(accepted as never));
    await act(async () => { await started.promise; });
    expect(hook.result.current.savedSubmissionReady).toBe(false);
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    expect(hook.navigate).not.toHaveBeenCalled();
    await act(async () => { clearing.reject(new Error('storage unavailable')); try { await clearing.promise; } catch { /* expected */ } });
    expect(hook.result.current.savedSubmissionReady).toBe(true);
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.savedSubmissionReadOnly).toBe(false);
    expect(hook.navigate).not.toHaveBeenCalled();
  });

  it('leaves an uncertain saved request without deleting it and ignores a late observation after reopening', async () => {
    localStorage.setItem('phoenix-new-conversation-draft', 'Ordinary draft');
    const request = { request_id: 'saved', cwd: '/checkout', objective: 'Saved objective', model: 'model-1' };
    const uncertain = { version: 3, kind: 'uncertain', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']] };
    creationStoreState.records.set('saved', uncertain);
    const late = deferred<ProductConversationCreationObservation>();
    apiMock.getProductConversationCreation.mockReturnValueOnce(late.promise).mockReturnValue(new Promise(() => {}));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    act(() => hook.result.current.selectFreshProjectRecovery(uncertain as never));
    await act(async () => { await Promise.resolve(); });
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.draft).toBe('Ordinary draft');
    expect(creationStoreState.records.get('saved')).toEqual(uncertain);
    expect(creationStoreMock.clearProductCreationRequest).not.toHaveBeenCalled();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.freshProjectRecoveries).toContainEqual(uncertain);
    act(() => hook.result.current.selectFreshProjectRecovery(uncertain as never));
    await act(async () => { late.resolve({ ...published, request_id: 'saved' }); await late.promise; });
    expect(hook.navigate).not.toHaveBeenCalled();
    expect(creationStoreState.records.get('saved')).toEqual(uncertain);
    expect(hook.result.current.draft).toBe('Ordinary draft');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('does not let another recovery or edit replace an open saved submission', async () => {
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Original', model: 'model-1' };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    const other = { version: 3, kind: 'recovery-ready', request: { ...request, request_id: 'other', objective: 'Other' }, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'other-successor' };
    const hook = mountCreation();
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    act(() => { hook.result.current.selectFreshProjectRecovery(ready as never); });
    act(() => { hook.result.current.setDraft('Edited objective'); });
    act(() => { hook.result.current.selectFreshProjectRecovery(other as never); });
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(readManagedRecoveryDraft()).toBeNull();
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it.each(['managed_worktree', 'use_this_checkout'] as const)('settles a paused %s request before requiring a fresh Project choice', async (workspace) => {
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Keep this objective', model: 'model-1', effort: 'high' as const, images: [{ media_type: 'image/png', data: 'encoded-image' }], workspace };
    const paused = { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing' };
    creationStoreState.activeRequestId = 'original';
    creationStoreState.records.set('original', paused);
    apiMock.settlePausedProject.mockResolvedValue({ kind: 'successor', request_id: 'original', successor_request_id: 'successor' });
    const hook = mountCreation();
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    await act(async () => { await hook.result.current.settlePausedCreation(); });
    expect(apiMock.settlePausedProject).toHaveBeenCalledWith(request, 'project-1', paused.expectedRoots);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(hook.result.current.recoverySelectionRequired).toBe(true);
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(creationStoreState.records.has('original')).toBe(false);
    expect(creationStoreState.activeRequestId).toBe('successor');
    expect(recoveryDraft.readManagedRecoveryDraft()).toBeNull();
    expect(sessionStorage.getItem('phoenix-managed-recovery-draft')).toBeNull();
    expect(creationStoreState.records.get('successor')).toMatchObject({ kind: 'recovery-ready', request, successorRequestId: 'successor' });
  });

  it('blocks unrelated Start over while a recovery-ready submission is open until Back', async () => {
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Saved objective', model: 'model-1' };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    seedStoredCreation('successor', ready);
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    const other = { cwd: '/other', objective: 'Other objective', model: 'model-1', effort: null, images: [], llm_language: null };
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.savedRequest).toEqual(request);
    act(() => hook.result.current.startOverFromCreation('other', other));
    expect(apiMock.creationRecoveryDestination).not.toHaveBeenCalled();
    expect(creationStoreState.activeRequestId).toBe('successor');
    expect(readManagedRecoveryDraft()).toBeNull();
    expect(hook.result.current.savedRequest).toEqual(request);
    act(() => hook.result.current.backFromSavedSubmission());
    act(() => hook.result.current.startOverFromCreation('other', other));
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(apiMock.creationRecoveryDestination).toHaveBeenCalledWith('other');
    expect(hook.result.current.draft).toBe('Other objective');
    expect(readManagedRecoveryDraft()).toEqual({ requestId: 'other', text: 'Other objective' });
    expect(creationStoreState.records.get('successor')).toEqual(ready);
  });

  it('restores a settled recovery from its successor after reload without resending', async () => {
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Preserved', model: 'model-1', images: [{ media_type: 'image/png', data: 'image' }] };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.records.set('successor', ready);
    creationStoreState.activeRequestId = 'successor';
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(hook.result.current.images).toEqual([]);
    expect(hook.result.current.recoverySelectionRequired).toBe(true);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('does not allow a saved objective to be erased before submission', async () => {
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Original', model: 'model-1', images: [{ media_type: 'image/png', data: 'aW1hZ2U=' }] };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.records.set('successor', ready);
    creationStoreState.activeRequestId = 'successor';
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => {
      hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/checkout', checkout_two: '/second', shared_folder: '/shared' });
      hook.result.current.setDraft('   ');
    });
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(hook.result.current.images).toEqual([]);
    expect(creationStoreMock.bindFreshProjectIntent).not.toHaveBeenCalled();
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(creationStoreState.records.get('successor')).toEqual(ready);
  });

  it('submits the saved objective without changing its whitespace', async () => {
    const request = { request_id: 'original', cwd: '/checkout', objective: '  Saved objective  ', model: 'model-1' };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.records.set('successor', ready);
    creationStoreState.activeRequestId = 'successor';
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => hook.result.current.selectManagedProject({ id: 'project-1', name: 'Project', checkout_one: '/checkout', checkout_two: null, shared_folder: null }));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(creationStoreMock.bindFreshProjectIntent).toHaveBeenCalledWith('successor', expect.objectContaining({ request: expect.objectContaining({ objective: request.objective }) }));
  });

  it.each(['managed_worktree', 'use_this_checkout'] as const)('submits immutable saved fields despite changed composer settings in %s mode', async workspace => {
    localStorage.setItem('phoenix-new-conversation-draft', 'Ordinary draft');
    const request = { request_id: 'original', cwd: '/old', objective: '  Saved  ', model: 'saved-model', effort: 'high' as const,
      access_plan: 'saved-plan', llm_language: 'saved-language', workspace: 'use_this_checkout' as const,
      images: [{ media_type: 'image/png', data: 'saved-image' }] };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'old-project', expectedRoots: [['git_checkout', '/old']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.records.set('successor', ready);
    creationStoreState.activeRequestId = 'successor';
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    act(() => {
      hook.result.current.setSelectedModel('other-model');
      hook.result.current.setSelectedEffort('low');
      hook.result.current.setSelectedLlmLanguage('other-language');
      hook.result.current.selectManagedProject({ id: 'new-project', name: 'Project', checkout_one: '/new', checkout_two: '/second', shared_folder: '/shared' });
      hook.result.current.setWorkspace(workspace);
    });
    await act(async () => { await hook.result.current.handleSend(); });
    const expected: CreateProductConversationRequest = { ...request, request_id: 'successor', cwd: '/new' };
    if (workspace === 'use_this_checkout') expected.workspace = workspace;
    else delete expected.workspace;
    const roots = [['git_checkout', '/new'], ['git_checkout', '/second'], ['directory', '/shared']];
    expect(creationStoreMock.bindFreshProjectIntent).toHaveBeenCalledWith('successor', expect.objectContaining({ request: expected, managedProjectId: 'new-project', expectedRoots: roots }));
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expected, 'new-project', roots);
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary draft');
  });

  it('keeps an unrelated real Start over edit while selecting and submitting a saved request', async () => {
    const request = { request_id: 'original', cwd: '/old', objective: 'Saved objective', model: 'model-1' };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'old-project', expectedRoots: [['git_checkout', '/old']], guidance: 'Missing', successorRequestId: 'successor' };
    creationStoreState.records.set('successor', ready);
    recoveryDraft.writeRecoveryDraft('Unrelated real edit', 'other-request');
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.freshProjectRecoveries).toContainEqual(ready);
    act(() => hook.result.current.selectFreshProjectRecovery(hook.result.current.freshProjectRecoveries[0]!));
    act(() => hook.result.current.selectManagedProject({ id: 'project-1', name: 'Project', checkout_one: '/new', checkout_two: null, shared_folder: null }));
    act(() => hook.result.current.selectManagedProject(null));
    expect(hook.result.current.canSend).toBe(false);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.recoverySelectionRequired).toBe(true);
    expect(readManagedRecoveryDraft()).toEqual({ requestId: 'other-request', text: 'Unrelated real edit' });
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.freshProjectRecoveries).toContainEqual(ready);
    act(() => hook.result.current.selectFreshProjectRecovery(hook.result.current.freshProjectRecoveries[0]!));
    act(() => hook.result.current.selectManagedProject({ id: 'project-1', name: 'Project', checkout_one: '/new', checkout_two: null, shared_folder: null }));
    apiMock.createProductConversation.mockResolvedValueOnce({ request_id: 'successor', product_conversation_id: 'product-1' });
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expect.objectContaining({ request_id: 'successor', objective: 'Saved objective' }), 'project-1', expect.any(Array));
    expect(readManagedRecoveryDraft()).toEqual({ requestId: 'other-request', text: 'Unrelated real edit' });
  });

  it('keeps the paused request active when saving settlement recovery fails', async () => {
    const request = { request_id: 'original', cwd: '/checkout', objective: 'Preserved', model: 'model-1' };
    const paused = { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], guidance: 'Missing' };
    creationStoreState.activeRequestId = 'original';
    creationStoreState.records.set('original', paused);
    creationStoreMock.saveFreshProjectRecovery.mockRejectedValueOnce(new Error('transaction aborted'));
    const observation = deferred<never>();
    apiMock.getProductConversationCreation.mockReturnValue(observation.promise);
    apiMock.settlePausedProject.mockResolvedValue({ kind: 'successor', request_id: 'original', successor_request_id: 'successor' });
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    await act(async () => { await hook.result.current.settlePausedCreation(); });
    expect(creationStoreState.records.get('original')).toEqual(paused);
    expect(hook.result.current.missingRootRecovery).toEqual(paused);
    expect(hook.result.current.error).toContain('transaction aborted');
    await act(async () => { observation.reject(new Error('observer unavailable')); await observation.promise.catch(() => {}); });
    expect(hook.result.current.error).toContain('transaction aborted');
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('preserves a genuine Start over marker and its editable text', async () => {
    recoveryDraft.writeRecoveryDraft('Start over objective', 'request-1');
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(readManagedRecoveryDraft()).toEqual({ requestId: 'request-1', text: 'Start over objective' });
    expect(hook.result.current.draft).toBe('Start over objective');
    expect(apiMock.getProductConversationCreation).not.toHaveBeenCalled();
  });

  it('routes publication to the winner without changing the ordinary draft', async () => {
    localStorage.setItem('phoenix-new-conversation-draft', 'Ordinary draft');
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted',
      request: { request_id: 'request-1', cwd: '/checkout', objective: 'Saved objective', model: 'model-1' },
      managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], productConversationId: 'product-1' });
    apiMock.getProductConversationCreation.mockResolvedValue(published);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 16; i++) await Promise.resolve(); });
    expect(hook.navigate).toHaveBeenCalledWith(published.canonical_route);
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary draft');
    expect(readManagedRecoveryDraft()).toBeNull();
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('settles submit on acceptance, observes pending/retry serially, and navigates only on exact publication', async () => {
    const publication = deferred<ProductConversationCreationObservation>();
    apiMock.getProductConversationCreation.mockResolvedValueOnce(pending).mockReturnValueOnce(publication.promise);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });

    expect(hook.navigate).not.toHaveBeenCalled();
    expect(hook.result.current.creationObservation).toEqual(pending);
    expect(hook.result.current.draft).toBe('Create the original objective');
    expect(hook.result.current.creating).toBe(true);
    expect(hook.result.current.canSend).toBe(false);
    expect(storedCreation()).toEqual({ version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });

    act(() => {
      hook.result.current.setCwd('/another-repo');
      hook.result.current.setDraft('Changed after acceptance');
    });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);

    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
    expect(hook.navigate).not.toHaveBeenCalled();

    await act(async () => { publication.resolve(published); await publication.promise; });
    expect(hook.navigate).toHaveBeenCalledExactlyOnceWith('/c/canonical-product-1');
    expect(hook.result.current.draft).toBe('');
    expect(storedCreation()).toBeNull();
    expect(apiMock.getProductConversationCreation.mock.calls.every(([id]) => id === 'request-1')).toBe(true);
  });

  it.each([failed, cancelled])('surfaces $kind without navigation, replay, or allocating another identity', async (terminal) => {
    apiMock.getProductConversationCreation.mockResolvedValue(terminal);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });

    expect(hook.result.current.creating).toBe(false);
    expect(hook.result.current.canSend).toBe(false);
    expect(hook.result.current.error).toBe(terminal.error ?? 'Conversation creation cancelled.');
    expect(hook.result.current.creationObservation).toEqual(terminal);
    expect(hook.result.current.draft).toBe('Create the original objective');
    await act(async () => {
      await hook.result.current.handleSend();
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(hook.navigate).not.toHaveBeenCalled();
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(1);
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
    expect(storedCreation()).not.toBeNull();
  });

  it.each(['accepted', 'uncertain'] as const)('keeps %s historical publication terminal until explicit local forget', async (source) => {
    if (source === 'uncertain') apiMock.createProductConversation.mockRejectedValueOnce(new TypeError('Lost response'));
    apiMock.getProductConversationCreation.mockResolvedValue(historical);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.creationObservation).toEqual(historical);
    expect(hook.result.current.creating).toBe(false);
    expect(hook.result.current.canSend).toBe(false);
    expect(hook.navigate).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(1);
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(storedCreation()).not.toBeNull();
    act(() => hook.result.current.forgetCreationObservation('request-1'));
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    expect(storedCreation()).toBeNull();
    expect(hook.result.current.canSend).toBe(true);
    expect(hook.navigate).not.toHaveBeenCalled();
  });

  it('resumes the persisted exact request after reload without another POST', async () => {
    const firstRead = deferred<ProductConversationCreationObservation>();
    const resumedRead = deferred<ProductConversationCreationObservation>();
    apiMock.getProductConversationCreation.mockReturnValueOnce(firstRead.promise).mockReturnValueOnce(resumedRead.promise);
    const original = mountCreation();
    await prepareCreation(original);
    await act(async () => { await original.result.current.handleSend(); });
    const originalSignal = apiMock.getProductConversationCreation.mock.calls[0]?.[1];
    original.unmount();
    expect(originalSignal?.aborted).toBe(true);

    const resumed = mountCreation();
    await act(async () => {
      firstRead.resolve(published);
      await firstRead.promise;
    });
    expect(original.navigate).not.toHaveBeenCalled();
    expect(resumed.navigate).not.toHaveBeenCalled();
    expect(resumed.result.current.canSend).toBe(false);
    await act(async () => { resumedRead.resolve(published); await resumedRead.promise; });
    expect(resumed.navigate).toHaveBeenCalledExactlyOnceWith('/c/canonical-product-1');
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(apiMock.getProductConversationCreation).toHaveBeenNthCalledWith(2, 'request-1', expect.any(AbortSignal));
    expect(storedCreation()).toBeNull();
  });

  it('persists the exact uncertain intent before POST, then binds accepted identity on 202', async () => {
    const acceptance = deferred<CreateProductConversationResponse>();
    let storedAtPost: unknown;
    apiMock.createProductConversation.mockImplementationOnce(() => {
      storedAtPost = storedCreation();
      return acceptance.promise;
    });
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    const hook = mountCreation();
    await prepareCreation(hook);
    let submit!: Promise<void>;
    await act(async () => {
      submit = hook.result.current.handleSend();
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(storedAtPost).toEqual({
      version: 3, kind: 'uncertain', request: apiMock.createProductConversation.mock.calls[0]![0],
    });
    expect(storedCreation()).toEqual({
      version: 3, kind: 'uncertain', request: apiMock.createProductConversation.mock.calls[0]![0],
    });
    expect(creationStoreState.activeRequestId).toBe('request-1');
    expect(apiMock.getProductConversationCreation).not.toHaveBeenCalled();
    await act(async () => {
      acceptance.resolve({ request_id: 'request-1', product_conversation_id: 'product-1' });
      await submit;
    });
    expect(storedCreation()).toEqual({
      version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1',
    });
  });

  it('does not POST a persisted intent after its creation page unmounts', async () => {
    generateUUIDMock.mockReset().mockReturnValueOnce('request-1').mockReturnValue('request-2');
    const persistence = deferred<void>();
    creationStoreMock.storeProductCreationRequest.mockImplementationOnce(async (stored: { request: { request_id: string } }) => {
      await persistence.promise;
      creationStoreState.records.set(stored.request.request_id, stored);
    });
    const original = mountCreation();
    await prepareCreation(original);
    let abandoned!: Promise<void>;
    act(() => { abandoned = original.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    original.unmount();

    const replacement = mountCreation();
    await prepareCreation(replacement);
    await act(async () => {
      persistence.resolve();
      await abandoned;
    });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(creationStoreState.records.has('request-1')).toBe(false);
    expect(creationStoreState.activeRequestId).toBeNull();

    apiMock.createProductConversation.mockResolvedValueOnce({
      request_id: 'request-2', product_conversation_id: 'product-2',
    });
    await act(async () => { await replacement.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    expect(apiMock.createProductConversation.mock.calls[0]![0].request_id).toBe('request-2');
  });

  it('recovers the complete uncertain intent after unmount before acceptance, ignoring late old callbacks', async () => {
    const acceptance = deferred<CreateProductConversationResponse>();
    apiMock.createProductConversation.mockReturnValueOnce(acceptance.promise);
    const original = mountCreation();
    await prepareCreation(original);
    let submit!: Promise<void>;
    await act(async () => {
      submit = original.result.current.handleSend();
      await Promise.resolve();
      await Promise.resolve();
    });
    const storedRequest = apiMock.createProductConversation.mock.calls[0]![0];
    original.unmount();
    expect(storedCreation()).toEqual({ version: 3, kind: 'uncertain', request: storedRequest });
    apiMock.getProductConversationCreation.mockRejectedValueOnce(new ApiResponseError('Not yet found', 404)).mockResolvedValue(pending);
    const resumed = mountCreation();
    await act(async () => {
      acceptance.resolve({ request_id: 'request-1', product_conversation_id: 'product-1' });
      await submit;
    });
    expect(original.navigate).not.toHaveBeenCalled();
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(2);
    expect(apiMock.createProductConversation).toHaveBeenNthCalledWith(2, storedRequest);
    expect(resumed.result.current.creationObservation).toEqual(pending);
    expect(resumed.result.current.canSend).toBe(false);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it('replays a reloaded uncertain request with images, effort and pinned language instead of current composer settings', async () => {
    const storedRequest: CreateProductConversationRequest = {
      request_id: 'request-1', cwd: '/original', objective: 'Original objective', model: 'original-model',
      effort: 'high', llm_language: 'adhd', images: [{ data: 'aW1hZ2U=', media_type: 'image/png' }],
    };
    seedStoredCreation('request-1', { version: 3, kind: 'uncertain', request: storedRequest });
    apiMock.getProductConversationCreation.mockRejectedValueOnce(new ApiResponseError('Not yet found', 404)).mockResolvedValue(pending);
    const hook = mountCreation();
    await act(async () => {});
    expect(hook.result.current.selectedLlmLanguage).toBe('adhd');
    expect(apiMock.createProductConversation).toHaveBeenCalledExactlyOnceWith(storedRequest);
    expect(hook.result.current.creationObservation).toEqual(pending);
    expect(generateUUIDMock).not.toHaveBeenCalled();
  });

  it.each([500, 503])('keeps HTTP %s after commit ambiguous and observes publication without a new POST', async (status) => {
    const committed = deferred<ProductConversationCreationObservation>();
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Response failed after commit', status));
    apiMock.getProductConversationCreation.mockReturnValueOnce(committed.promise);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.canSend).toBe(false);
    expect(hook.result.current.creating).toBe(true);
    expect(storedCreation()?.['kind']).toBe('uncertain');
    await act(async () => { committed.resolve(published); await committed.promise; });
    expect(hook.navigate).toHaveBeenCalledExactlyOnceWith('/c/canonical-product-1');
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
    expect(storedCreation()).toBeNull();
  });

  it('keeps a replay 500 ambiguous, observing the same request until its committed row is found', async () => {
    apiMock.createProductConversation.mockRejectedValueOnce(new TypeError('Lost response'))
      .mockRejectedValueOnce(new ApiResponseError('Replay response failed', 500));
    apiMock.getProductConversationCreation.mockRejectedValueOnce(new ApiResponseError('Not yet found', 404))
      .mockResolvedValue(pending);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(2);
    expect(apiMock.createProductConversation.mock.calls[1]![0]).toEqual(apiMock.createProductConversation.mock.calls[0]![0]);
    expect(hook.result.current.canSend).toBe(false);
    expect(storedCreation()?.['kind']).toBe('uncertain');
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(hook.result.current.creationObservation).toEqual(pending);
    expect(storedCreation()?.['kind']).toBe('accepted');
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it.each([408, 425, 429])('keeps a transient replay %i bound to the original request', async (status) => {
    apiMock.createProductConversation.mockRejectedValueOnce(new TypeError('Lost response'))
      .mockRejectedValueOnce(new ApiResponseError('Replay remains ambiguous', status));
    apiMock.getProductConversationCreation.mockRejectedValueOnce(new ApiResponseError('Not yet found', 404))
      .mockResolvedValue(published);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(2);
    expect(apiMock.createProductConversation.mock.calls[1]![0]).toEqual(apiMock.createProductConversation.mock.calls[0]![0]);
    expect(hook.result.current.canSend).toBe(false);
    expect(storedCreation()?.['kind']).toBe('uncertain');
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(hook.navigate).toHaveBeenCalledExactlyOnceWith('/c/canonical-product-1');
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it('retries exact release after a recovery-storage delete abort', async () => {
    seedStoredCreation('request-1', {
      version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1',
    });
    creationStoreMock.clearProductCreationRequest.mockRejectedValueOnce(new Error('IndexedDB abort'));
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Removed', 404));
    const hook = mountCreation();
    await prepareCreation(hook);
    expect(hook.result.current.creating).toBe(true);
    expect(hook.result.current.canSend).toBe(false);
    expect(hook.result.current.error).toContain('exact request remains active');
    expect(storedCreation()).not.toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(storedCreation()).toBeNull();
    expect(hook.result.current.creating).toBe(false);
    expect(hook.result.current.canSend).toBe(true);
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
  });

  it.each(['initial', 'replay'])('releases and rotates a conflicting %s POST identity instead of looping on 409', async (phase) => {
    generateUUIDMock.mockReturnValueOnce('request-1').mockReturnValue('request-2');
    if (phase === 'replay') {
      apiMock.createProductConversation.mockRejectedValueOnce(new TypeError('Lost response'));
      apiMock.getProductConversationCreation.mockRejectedValueOnce(new ApiResponseError('Not yet found', 404));
    }
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Intent conflict', 409))
      .mockResolvedValue({ request_id: 'request-2', product_conversation_id: 'product-2' });
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.canSend).toBe(true);
    expect(hook.result.current.error).toContain('new request ID');
    expect(storedCreation()).toBeNull();
    const callsBefore = apiMock.createProductConversation.mock.calls.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(callsBefore);
    apiMock.getProductConversationCreation.mockResolvedValue({ ...pending, request_id: 'request-2', product_conversation_id: 'product-2' });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls.at(-1)![0]).toEqual({
      ...apiMock.createProductConversation.mock.calls[0]![0], request_id: 'request-2',
    });
    expect(hook.result.current.creationObservation?.request_id).toBe('request-2');
    expect(generateUUIDMock).toHaveBeenCalledTimes(2);
  });

  it('does not POST when uncertain intent cannot be persisted for reload recovery', async () => {
    const hook = mountCreation();
    await prepareCreation(hook);
    creationStoreMock.storeProductCreationRequest.mockRejectedValueOnce(new Error('Recovery storage unavailable'));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(hook.result.current.canSend).toBe(true);
    expect(hook.result.current.error).toContain('Recovery storage unavailable');
  });

  it('persists an attachment larger than localStorage before submitting it', async () => {
    const hook = mountCreation();
    await prepareCreation(hook);
    const image = { data: 'a'.repeat(5_500_000), media_type: 'image/png' };
    act(() => hook.result.current.startOverFromCreation('unused-request', {
      cwd: '/repo', objective: 'Create with image', model: 'model-1', effort: null,
      images: [image], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(creationStoreMock.storeProductCreationRequest).toHaveBeenCalledWith(expect.objectContaining({
      kind: 'uncertain', request: expect.objectContaining({ images: [image] }),
    }));
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
  });

  it('clears only its exact request when another flow owns the recovery pointer', async () => {
    const publication = deferred<ProductConversationCreationObservation>();
    apiMock.getProductConversationCreation.mockReturnValueOnce(publication.promise);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    seedStoredCreation('request-2', {
      version: 3, kind: 'accepted', requestId: 'request-2', productConversationId: 'product-2',
    });
    await act(async () => { publication.resolve(published); await publication.promise; });
    expect(creationStoreMock.clearProductCreationRequest).toHaveBeenCalledWith('request-1');
    expect(creationStoreState.activeRequestId).toBe('request-2');
    expect(storedCreation()?.['productConversationId']).toBe('product-2');
  });

  it('retries observation errors without re-submitting or overlapping reads', async () => {
    apiMock.getProductConversationCreation.mockRejectedValueOnce(new Error('network unavailable')).mockResolvedValueOnce(published);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.error).toContain('checking again');
    expect(hook.navigate).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(hook.navigate).toHaveBeenCalledExactlyOnceWith('/c/canonical-product-1');
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
  });

  it('observes a delivery retry on the same request without a creation replay', async () => {
    apiMock.getProductConversationCreation
      .mockResolvedValueOnce(failed)
      .mockResolvedValueOnce(published);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.navigate).not.toHaveBeenCalled();
    await act(async () => { hook.result.current.resumeCreationObservation('request-1'); });
    expect(hook.navigate).toHaveBeenCalledExactlyOnceWith('/c/canonical-product-1');
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it.each([
    { scope: 'legacy intent', requestId: 'legacy-request' },
    { requestId: 'legacy-request', productConversationId: 'legacy-product' },
    { version: 0, requestId: 'legacy-request', productConversationId: 'legacy-product' },
    { version: 1, requestId: 'legacy-request', productConversationId: null },
    { version: 1, requestId: '', productConversationId: 'legacy-product' },
    { version: 1, requestId: 'legacy-request', productConversationId: '' },
    { version: 3, kind: 'accepted', requestId: '', productConversationId: 'product' },
    { version: 3, kind: 'uncertain', request: { request_id: 'request-1' } },
    { version: 3, kind: 'uncertain', request: { request_id: 'request-1', cwd: '/repo', objective: 'objective', model: 'model', images: [{}] } },
  ])('rejects and removes unversioned or invalid pending storage: %j', async (stored) => {
    seedStoredCreation('request-1', stored);
    creationStoreMock.readProductCreationRequest.mockResolvedValueOnce(null);
    const hook = mountCreation();
    await prepareCreation(hook);
    expect(storedCreation()).toBeNull();
    expect(hook.result.current.creating).toBe(false);
    expect(hook.result.current.canSend).toBe(true);
    expect(apiMock.getProductConversationCreation).not.toHaveBeenCalled();
  });

  it('removes malformed pending storage', async () => {
    seedStoredCreation('request-1', '{not JSON');
    creationStoreMock.readProductCreationRequest.mockResolvedValueOnce(null);
    const hook = mountCreation();
    await prepareCreation(hook);
    expect(storedCreation()).toBeNull();
    expect(apiMock.getProductConversationCreation).not.toHaveBeenCalled();
  });

  it.each([400, 403, 422])('releases HTTP %s as a definite rejection and permits same-ID resubmission', async (status) => {
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Admission failed', status));
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.error).toBe('Admission failed');
    expect(hook.result.current.canSend).toBe(true);
    expect(hook.result.current.creating).toBe(false);
    expect(storedCreation()).toBeNull();
    expect(apiMock.getProductConversationCreation).not.toHaveBeenCalled();
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls[1]?.[0]).toEqual(apiMock.createProductConversation.mock.calls[0]?.[0]);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it('replays only the immutable original POST when an uncertain exact GET races acceptance and returns 404', async () => {
    const read = deferred<ProductConversationCreationObservation>();
    const replay = deferred<CreateProductConversationResponse>();
    apiMock.createProductConversation.mockRejectedValueOnce(new TypeError('Failed to fetch')).mockReturnValueOnce(replay.promise);
    apiMock.getProductConversationCreation.mockReturnValueOnce(read.promise).mockResolvedValue(pending);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    const originalRequest = apiMock.createProductConversation.mock.calls[0]![0];
    expect(storedCreation()).toEqual({ version: 3, kind: 'uncertain', request: originalRequest });
    act(() => {
      hook.result.current.setDraft('Changed draft must not be replayed');
      hook.result.current.setCwd('/changed');
    });
    await act(async () => { read.reject(new ApiResponseError('Not found', 404)); await read.promise.catch(() => {}); });
    expect(apiMock.createProductConversation).toHaveBeenNthCalledWith(2, originalRequest);
    expect(hook.result.current.creating).toBe(true);
    expect(hook.result.current.canSend).toBe(false);
    await act(async () => {
      await hook.result.current.handleSend();
      await vi.advanceTimersByTimeAsync(10000);
    });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(2);
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(1);
    await act(async () => { replay.resolve({ request_id: 'request-1', product_conversation_id: 'product-1' }); await replay.promise; });
    expect(storedCreation()).toEqual({
      version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1',
    });
    expect(hook.result.current.creationObservation).toEqual(pending);
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it('releases accepted identity and storage on authoritative exact deletion 404', async () => {
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(hook.result.current.error).toContain('removed from the server');
    expect(hook.result.current.canSend).toBe(true);
    expect(hook.result.current.creating).toBe(false);
    expect(storedCreation()).toBeNull();
    expect(hook.result.current.creationObservation).toBeNull();
    const checksAtRelease = apiMock.getProductConversationCreation.mock.calls.length;
    expect(checksAtRelease).toBeGreaterThanOrEqual(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(10000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(checksAtRelease);
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(1);
    expect(hook.navigate).not.toHaveBeenCalled();
  });

  it('binds the product ID after uncertain acceptance is confirmed and fences later results', async () => {
    apiMock.createProductConversation.mockRejectedValueOnce(new TypeError('Failed to fetch'));
    apiMock.getProductConversationCreation.mockResolvedValueOnce(pending)
      .mockResolvedValueOnce({ ...published, product_conversation_id: 'wrong-product' })
      .mockRejectedValueOnce(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(storedCreation()).toEqual({
      version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1',
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(hook.result.current.error).toContain('did not match');
    expect(hook.navigate).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(4000); });
    expect(hook.result.current.canSend).toBe(true);
    expect(hook.result.current.error).toContain('removed from the server');
  });

  it.each([pending, failed, cancelled, published, historical])('fences a mismatched product ID on $kind', async (observation) => {
    apiMock.getProductConversationCreation.mockResolvedValue({ ...observation, product_conversation_id: 'wrong-product' });
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.creationObservation).toBeNull();
    expect(hook.result.current.creating).toBe(true);
    expect(hook.result.current.error).toContain('did not match');
    expect(hook.navigate).not.toHaveBeenCalled();
    expect(storedCreation()?.['productConversationId']).toBe('product-1');
  });

  it('does not let start over for another row clear the active request or mutate its intent', async () => {
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    const storage = storedCreation();
    act(() => hook.result.current.startOverFromCreation('unrelated-request', {
      cwd: '/other', objective: 'Other objective', model: 'other-model', effort: null, images: [], llm_language: null,
    }));
    expect(storedCreation()).toBe(storage);
    expect(hook.result.current.creating).toBe(true);
    expect(hook.result.current.draft).toBe('Create the original objective');
    expect(hook.result.current.cwd).toBe('/repo');
    expect(generateUUIDMock).toHaveBeenCalledTimes(1);
  });

  it.each([failed, cancelled])('keeps ordinary $kind Start over unchanged', async (terminal) => {
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.getProductConversationCreation.mockResolvedValue(terminal);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); });
    expect(hook.result.current.creationObservation?.kind).toBe(terminal.kind);
    act(() => hook.result.current.invalidateManagedProject());
    act(() => hook.result.current.startOverFromCreation('request-1', {
      cwd: '/repo', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    expect(storedCreation()).toBeNull();
    expect(hook.result.current.draft).toBe('Retry objective');
    expect(hook.result.current.recoverySelectionRequired).toBe(false);
    expect(hook.result.current.canSend).toBe(true);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expect.objectContaining({ objective: 'Retry objective' }));
  });

  it.each([failed, cancelled])('requires Project selection after reloading a managed $kind creation', async (terminal) => {
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(terminal);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    act(() => hook.result.current.startOverFromCreation('request-1', {
      cwd: '/original-checkout', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null, workspace: 'use_this_checkout',
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Retry objective');
    expect(hook.result.current.workspace).toBe('managed_worktree');
    expect(hook.result.current.recoverySelectionRequired).toBe(true);
    expect(hook.result.current.canSend).toBe(false);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => {
      await apiMock.getEnv.mock.results.at(-1)?.value;
      await apiMock.listRecentManagementRootSuggestions.mock.results.at(-1)?.value;
      reloaded.result.current.setDirStatus('exists');
      for (let i = 0; i < 6; i++) await Promise.resolve();
    });
    expect(reloaded.result.current.draft).toBe('Retry objective');
    expect(reloaded.result.current.recoverySelectionRequired).toBe(true);
    expect(reloaded.result.current.canSend).toBe(false);
    act(() => reloaded.result.current.selectManagedProject(null));
    expect(reloaded.result.current.recoverySelectionRequired).toBe(true);
    await act(async () => { await reloaded.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(readManagedRecoveryDraft()?.requestId).toBe('request-1');
    // An unrelated tab's publication cannot clear the recovered draft association.
    clearNewConversationDraft();
    expect(readManagedRecoveryDraft()?.requestId).toBe('request-1');
    act(() => reloaded.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: '/second', shared_folder: '/shared' }));
    await act(async () => { await reloaded.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expect.objectContaining({ cwd: '/selected-checkout', objective: 'Retry objective' }), 'selected-project', [['git_checkout', '/selected-checkout'], ['git_checkout', '/second'], ['directory', '/shared']]);
  });

  it('submits the captured single-checkout recipe without dummy roots', async () => {
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'single', name: 'Single', checkout_one: '/repo', checkout_two: null, shared_folder: null }));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expect.objectContaining({ cwd: '/repo' }), 'single', [['git_checkout', '/repo']]);
  });

  it.each([
    { checkout_two: '/second', shared_folder: null },
    { checkout_two: null, shared_folder: '/shared' },
  ])('does not submit an incomplete Project recipe', async (optionalRoots) => {
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'partial', name: 'Partial', checkout_one: '/repo', ...optionalRoots }));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    expect(hook.result.current.error).toContain('recipe is incomplete');
  });

  it('pauses a missing-root request across reload and explicitly retries the same intent', async () => {
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Git checkout 1 is unavailable', 400, 'managed_root_unavailable'));
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: '/second', shared_folder: '/shared' }));
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Create the original objective');
    await act(async () => { await hook.result.current.handleSend(); });
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBeNull();
    expect(storedCreation()).toMatchObject({ kind: 'paused', managedProjectId: 'selected-project', request: { request_id: 'request-1', objective: 'Create the original objective' } });
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => { await apiMock.getEnv.mock.results.at(-1)?.value; await Promise.resolve(); });
    expect(reloaded.result.current.missingRootRecovery?.request.request_id).toBe('request-1');
    expect(reloaded.result.current.savedRequest?.objective).toBe('Create the original objective');
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    expect(reloaded.result.current.canSend).toBe(false);
    apiMock.createProductConversation.mockResolvedValueOnce({ request_id: 'request-1', product_conversation_id: 'product-1' });
    await act(async () => { await reloaded.result.current.retryMissingRoot(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledTimes(2);
    expect(apiMock.createProductConversation.mock.calls[1]?.[0]).toEqual(apiMock.createProductConversation.mock.calls[0]?.[0]);
  });

  it('does not offer a consumed fresh Project submission after rejection and Back without reload', async () => {
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Restore checkout', 400, 'managed_root_unavailable'));
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: null, shared_folder: null }));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.savedRequest?.objective).toBe('Create the original objective');
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.images).toEqual([]);
    expect(hook.result.current.canSend).toBe(false);
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
  });

  it('does not retain consumed Start over images after rejection and Back', async () => {
    recoveryDraft.writeRecoveryDraft('Start over text', 'old');
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Restore checkout', 400, 'managed_root_unavailable'));
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    await act(async () => { await hook.result.current.addImages([new File(['data'], 'image.png', { type: 'image/png' })]); });
    act(() => hook.result.current.selectManagedProject({ id: 'new', name: 'New', checkout_one: '/new', checkout_two: null, shared_folder: null }));
    expect(hook.result.current.images).toHaveLength(1);
    await act(async () => { await hook.result.current.handleSend(); });
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.images).toEqual([]);
    expect(hook.result.current.canSend).toBe(false);
  });

  it('restores the ordinary destination and workspace after choosing a recovery Project and Back', async () => {
    localStorage.setItem('phoenix-last-cwd', '/ordinary');
    localStorage.setItem('phoenix-new-conversation-draft', 'An unrelated draft');
    const request = { request_id: 'original', cwd: '/old', objective: 'Saved', model: 'model-1' };
    const ready = { version: 3, kind: 'recovery-ready', request, managedProjectId: 'old', expectedRoots: [['git_checkout', '/old']], guidance: 'Missing', successorRequestId: 'successor' };
    seedStoredCreation('successor', ready);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => {
      hook.result.current.selectManagedProject({ id: 'new', name: 'New', checkout_one: '/new', checkout_two: null, shared_folder: null });
      hook.result.current.setWorkspace('use_this_checkout');
    });
    expect(hook.result.current.cwd).toBe('/new');
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.cwd).toBe('/ordinary');
    expect(hook.result.current.workspace).toBe('managed_worktree');
    expect(hook.result.current.hasManagedProject).toBe(false);
    expect(hook.result.current.draft).toBe('An unrelated draft');
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expect.objectContaining({ cwd: '/ordinary', objective: 'An unrelated draft' }));
    expect(apiMock.createProductConversation.mock.calls.at(-1)?.[0]).not.toHaveProperty('workspace');
  });

  it('clears submitted text and images while preserving an image added during persistence', async () => {
    const persistence = deferred<void>();
    creationStoreMock.storeProductCreationRequest.mockImplementationOnce(async (stored: { request: { request_id: string } }) => {
      await persistence.promise;
      creationStoreState.records.set(stored.request.request_id, stored);
    });
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Restore checkout', 400, 'managed_root_unavailable'));
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    const hook = mountCreation();
    await prepareCreation(hook);
    vi.mocked(processImageFiles).mockResolvedValueOnce([{ media_type: 'image/png', data: 'original' }]);
    await act(async () => { await hook.result.current.addImages([new File(['a'], 'a.png', { type: 'image/png' })]); });
    act(() => hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: null, shared_folder: null }));
    let submit!: Promise<void>;
    act(() => { submit = hook.result.current.handleSend(); });
    vi.mocked(processImageFiles).mockResolvedValueOnce([{ media_type: 'image/png', data: 'later' }]);
    await act(async () => { await hook.result.current.addImages([new File(['b'], 'b.png', { type: 'image/png' })]); });
    await act(async () => { persistence.resolve(); await submit; });
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.draft).toBe('');
    expect(hook.result.current.images).toEqual([{ media_type: 'image/png', data: 'later' }]);
  });

  it('preserves another tab’s intervening draft when a fresh Project request becomes durable and publishes', async () => {
    const persistence = deferred<void>();
    creationStoreMock.storeProductCreationRequest.mockImplementationOnce(async (stored: { request: { request_id: string } }) => {
      await persistence.promise;
      creationStoreState.records.set(stored.request.request_id, stored);
    });
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: '/second', shared_folder: '/shared' }));
    let submit!: Promise<void>;
    act(() => { submit = hook.result.current.handleSend(); });
    localStorage.setItem('phoenix-new-conversation-draft', 'Another tab draft');
    await act(async () => { persistence.resolve(); await submit; });
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Another tab draft');
    apiMock.getProductConversationCreation.mockResolvedValue(published);
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(hook.navigate).toHaveBeenCalledWith('/c/canonical-product-1');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Another tab draft');
  });

  it('retries the exact supplied Project request and captured roots after a 404', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1', workspace: 'use_this_checkout' as const };
    const expectedRoots: [string, string][] = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Rejected', 400));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledWith('request-1', expect.any(AbortSignal));
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    await act(async () => { await hook.result.current.retryMissingRoot(); });
    expect(storedCreation()).toMatchObject({ kind: 'paused', request, managedProjectId: 'project-1', expectedRoots });
    expect(hook.result.current.canSend).toBe(false);
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(request, 'project-1', expectedRoots);
  });

  it('retains the durable original request if saving missing-root guidance fails', async () => {
    creationStoreMock.storeProductCreationRequest
      .mockImplementationOnce(async (stored: { request?: { request_id: string } }) => {
        creationStoreState.records.set(stored.request!.request_id, stored);
      })
      .mockRejectedValueOnce(new Error('disk unavailable'));
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Restore first', 400, 'managed_root_unavailable'));
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'project-1', name: 'Project', checkout_one: '/repo', checkout_two: '/two', shared_folder: '/shared' }));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(storedCreation()).toMatchObject({ kind: 'paused', managedProjectId: 'project-1', request: { request_id: 'request-1' } });
    expect(hook.result.current.canSend).toBe(false);
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); });
    expect(reloaded.result.current.missingRootRecovery?.request.request_id).toBe('request-1');
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
  });

  it('ignores a paused observation 404 that arrives after explicit retry acceptance', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    const oldGet = deferred<ProductConversationCreationObservation>();
    apiMock.getProductConversationCreation.mockReturnValueOnce(oldGet.promise).mockResolvedValue(pending);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    await act(async () => {
      await hook.result.current.retryMissingRoot();
      oldGet.reject(new ApiResponseError('Not found', 404));
      await Promise.resolve();
    });
    expect(storedCreation()).toMatchObject({ kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots, productConversationId: 'product-1' });
    expect(creationStoreMock.clearProductCreationRequest).not.toHaveBeenCalled();
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
  });

  it('keeps polling after a stale paused 404 while the explicit retry is still pending', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    const oldGet = deferred<ProductConversationCreationObservation>();
    const retry = deferred<{ request_id: string; product_conversation_id: string }>();
    apiMock.getProductConversationCreation.mockReturnValueOnce(oldGet.promise).mockResolvedValue(published);
    apiMock.createProductConversation.mockReturnValueOnce(retry.promise);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    let retryResult: Promise<void> | undefined;
    await act(async () => {
      retryResult = hook.result.current.retryMissingRoot();
      await Promise.resolve();
      oldGet.reject(new ApiResponseError('Not found', 404));
      await Promise.resolve();
    });
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
    expect(hook.navigate).toHaveBeenCalledWith('/c/canonical-product-1');
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    await act(async () => { retry.resolve({ request_id: 'request-1', product_conversation_id: 'product-1' }); await retryResult; });
    expect(storedCreation()).toBeNull();
  });

  it('retries publication cleanup when clearing the stored request fails', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    creationStoreMock.clearProductCreationRequest.mockRejectedValueOnce(new Error('disk unavailable'));
    apiMock.getProductConversationCreation.mockResolvedValue(published);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.error).toContain('Unable to clear the published creation');
    expect(storedCreation()).toMatchObject({ kind: 'managed-accepted', request });
    expect(hook.navigate).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
    expect(hook.navigate).toHaveBeenCalledWith('/c/canonical-product-1');
    expect(storedCreation()).toBeNull();
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('does not resend a managed uncertain request when recovery storage fails and reload sees 404', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'uncertain', request, managedProjectId: 'project-1', expectedRoots });
    creationStoreMock.storeProductCreationRequest.mockRejectedValueOnce(new Error('disk unavailable'));
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 10; i++) await Promise.resolve(); });
    expect(storedCreation()).toMatchObject({ kind: 'uncertain', request });
    hook.unmount();
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toMatchObject({ kind: 'paused', request, expectedRoots });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('continues observing a paused request when saving a discovered acceptance fails', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    creationStoreMock.storeProductCreationRequest.mockRejectedValueOnce(new Error('disk unavailable'));
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toMatchObject({ kind: 'paused', request });
    expect(hook.result.current.error).toContain('disk unavailable');
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(storedCreation()).toMatchObject({ kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots, productConversationId: 'product-1' });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('keeps an accepted managed request and its captured roots across 404 and reload', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    const accepted = { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots, productConversationId: 'product-1' };
    seedStoredCreation('request-1', accepted);
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toEqual(accepted);
    hook.unmount();
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(storedCreation()).toEqual(accepted);
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(3);
    expect(creationStoreMock.clearProductCreationRequest).not.toHaveBeenCalled();
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('keeps a paused Project objective out of the shared standalone draft across reload and publication', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Private Project objective', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    localStorage.setItem('phoenix-new-conversation-draft', 'Unrelated draft');
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Unrelated draft');
    expect(hook.result.current.savedRequest).toEqual(request);
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Unrelated draft');
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(reloaded.result.current.draft).toBe('Unrelated draft');
    expect(reloaded.result.current.savedRequest).toEqual(request);
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Unrelated draft');
    apiMock.getProductConversationCreation.mockResolvedValue(published);
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(reloaded.navigate).toHaveBeenCalledWith('/c/canonical-product-1');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Unrelated draft');
  });

  it('releases only an acknowledged exact managed deletion after reload and a subsequent 404', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots, productConversationId: 'product-1' });
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    await act(async () => { hook.result.current.acknowledgeCreationDeletion('another-request'); });
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:another-request')).toBe('1');
    await act(async () => { hook.result.current.acknowledgeCreationDeletion('request-1'); });
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:request-1')).toBe('1');
    hook.unmount();
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const reloaded = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toBeNull();
    expect(reloaded.result.current.activeCreationRequestId).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:request-1')).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:another-request')).toBe('1');
  });

  it('honors an exact legacy deletion receipt on 404 and retries an aborted local release', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/first']], productConversationId: 'product-1' });
    localStorage.setItem('phoenix-new-conversation-draft', 'Unrelated draft');
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'request-1');
    sessionStorage.setItem('phoenix-creation-deletion-ack:other', '1');
    creationStoreMock.clearProductCreationRequest.mockRejectedValueOnce(new Error('IndexedDB abort'));
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).not.toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack')).toBe('request-1');
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:request-1')).toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(storedCreation()).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack')).toBeNull();
    expect(hook.result.current.activeCreationRequestId).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:request-1')).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:other')).toBe('1');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Unrelated draft');
  });

  it.each([
    { status: 404, receipt: null },
    { status: 404, receipt: 'other' },
    { status: 403, receipt: 'request-1' },
  ])('does not release managed creation on HTTP $status with legacy receipt $receipt', async ({ status, receipt }) => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/first']], productConversationId: 'product-1' });
    if (receipt) sessionStorage.setItem('phoenix-creation-deletion-ack', receipt);
    sessionStorage.setItem('phoenix-creation-deletion-ack:other', '1');
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Unavailable', status));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).not.toBeNull();
    expect(hook.result.current.activeCreationRequestId).toBe('request-1');
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack')).toBe(receipt);
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:other')).toBe('1');
    expect(creationStoreMock.clearProductCreationRequest).not.toHaveBeenCalled();
  });

  it('preserves an unrelated legacy receipt when a per-request receipt releases the active request', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/first']], productConversationId: 'product-1' });
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'other');
    sessionStorage.setItem('phoenix-creation-deletion-ack:request-1', '1');
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack')).toBe('other');
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:request-1')).toBeNull();
  });

  it('does not resubmit an ordinary uncertain request with an exact legacy receipt and 404', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'uncertain', request });
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'request-1');
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack')).toBeNull();
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('retries a temporary receipt read failure without resubmitting', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'uncertain', request });
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'request-1');
    const original = sessionStorage;
    let fail = true;
    vi.stubGlobal('sessionStorage', {
      getItem: (key: string) => {
        if (fail && key === 'phoenix-creation-deletion-ack') throw new Error('storage unavailable');
        return original.getItem(key);
      },
      setItem: original.setItem.bind(original), removeItem: original.removeItem.bind(original),
    });
    try {
      apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
      const hook = mountCreation();
      await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
      expect(storedCreation()).not.toBeNull();
      expect(original.getItem('phoenix-creation-deletion-ack')).toBe('request-1');
      expect(hook.result.current.error).toContain('checking again');
      expect(apiMock.createProductConversation).not.toHaveBeenCalled();
      fail = false;
      await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
      expect(storedCreation()).toBeNull();
      expect(original.getItem('phoenix-creation-deletion-ack')).toBeNull();
      expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    } finally { vi.unstubAllGlobals(); }
  });

  it('tolerates receipt cleanup failure after release without resubmitting', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'uncertain', request });
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'request-1');
    const original = sessionStorage;
    vi.stubGlobal('sessionStorage', {
      getItem: original.getItem.bind(original), setItem: original.setItem.bind(original),
      removeItem: (key: string) => {
        if (key === 'phoenix-creation-deletion-ack') throw new Error('storage unavailable');
        original.removeItem(key);
      },
    });
    try {
      apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
      const hook = mountCreation();
      await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
      expect(storedCreation()).toBeNull();
      expect(hook.result.current.activeCreationRequestId).toBeNull();
      expect(original.getItem('phoenix-creation-deletion-ack')).toBe('request-1');
      expect(apiMock.createProductConversation).not.toHaveBeenCalled();
    } finally { vi.unstubAllGlobals(); }
  });

  it('does not erase a legacy receipt replaced while release is pending', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/first']], productConversationId: 'product-1' });
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'request-1');
    const cleanup = deferred<void>();
    const started = deferred<void>();
    creationStoreMock.clearProductCreationRequest.mockImplementationOnce(async (id: string) => {
      started.resolve();
      await cleanup.promise;
      creationStoreState.records.delete(id);
      if (creationStoreState.activeRequestId === id) creationStoreState.activeRequestId = null;
    });
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(creationStoreMock.clearProductCreationRequest).toHaveBeenCalledWith('request-1');
    await started.promise;
    sessionStorage.setItem('phoenix-creation-deletion-ack', 'other');
    await act(async () => { cleanup.resolve(); await cleanup.promise; });
    expect(storedCreation()).toBeNull();
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack')).toBe('other');
  });

  it('honors deletion of an inactive listed recovery without touching the open request', async () => {
    const open: Extract<FreshProjectRecovery, { kind: 'managed-accepted' }> = { version: 3, kind: 'managed-accepted', request: { request_id: 'open', cwd: '/open', objective: 'Open', model: 'model-1' }, managedProjectId: 'open-project', productConversationId: 'open-product' };
    const deleted: Extract<FreshProjectRecovery, { kind: 'managed-accepted' }> = { ...open, request: { ...open.request, request_id: 'deleted' } };
    seedStoredCreation('open', open);
    creationStoreState.records.set('deleted', deleted);
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => hook.result.current.acknowledgeCreationDeletion('deleted'));
    expect(creationStoreState.records.get('open')).toEqual(open);
    act(() => hook.result.current.backFromSavedSubmission());
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    await act(async () => {
      hook.result.current.selectFreshProjectRecovery(deleted);
      for (let i = 0; i < 12; i++) await Promise.resolve();
    });
    expect(creationStoreState.records.has('deleted')).toBe(false);
    expect(creationStoreState.records.get('open')).toEqual(open);
  });

  it('honors a deferred delete acknowledgement after Back without deleting another recovery', async () => {
    const accepted: Extract<FreshProjectRecovery, { kind: 'managed-accepted' }> = { version: 3, kind: 'managed-accepted', request: { request_id: 'request-1', cwd: '/checkout', objective: 'Saved', model: 'model-1' }, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/checkout']], productConversationId: 'product-1' };
    const other = { ...accepted, request: { ...accepted.request, request_id: 'other' } };
    seedStoredCreation('request-1', accepted);
    creationStoreState.records.set('other', other);
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    const deletion = deferred<void>();
    const completion = deletion.promise.then(() => hook.result.current.acknowledgeCreationDeletion('request-1'));
    act(() => hook.result.current.backFromSavedSubmission());
    await act(async () => { deletion.resolve(); await completion; for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(creationStoreState.records.get('other')).toEqual(other);
    expect(sessionStorage.getItem('phoenix-creation-deletion-ack:request-1')).toBe('1');
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    await act(async () => {
      hook.result.current.selectFreshProjectRecovery(accepted);
      for (let i = 0; i < 12; i++) await Promise.resolve();
    });
    expect(creationStoreState.records.has('request-1')).toBe(false);
    expect(creationStoreState.records.get('other')).toEqual(other);
    expect(hook.result.current.activeCreationRequestId).toBeNull();
  });

  it('leaves the saved view after explicitly forgetting a managed accepted request', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Saved objective', model: 'model-1' };
    seedStoredCreation('request-1', { version: 3, kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots: [['git_checkout', '/first']], productConversationId: 'product-1' });
    apiMock.getProductConversationCreation.mockResolvedValue({ ...failed, allowed_actions: [] });
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    act(() => hook.result.current.forgetCreationObservation('request-1'));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.savedSubmissionReadOnly).toBe(false);
    expect(hook.result.current.savedRequest).toBeNull();
    act(() => hook.result.current.setDraft('New ordinary draft'));
    expect(hook.result.current.draft).toBe('New ordinary draft');
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it('observes a concurrent acceptance after reload of a paused request', async () => {
    const request = { request_id: 'request-1', cwd: '/first', objective: 'Original', model: 'model-1' };
    const expectedRoots = [['git_checkout', '/first'], ['git_checkout', '/second'], ['directory', '/shared']];
    seedStoredCreation('request-1', { version: 3, kind: 'paused', request, managedProjectId: 'project-1', expectedRoots, guidance: 'Restore first' });
    apiMock.getProductConversationCreation.mockResolvedValue(pending);
    mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(storedCreation()).toMatchObject({ kind: 'managed-accepted', request, managedProjectId: 'project-1', expectedRoots, productConversationId: 'product-1' });
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it.each([400, 409])('retains a managed recovery after HTTP %s rejection and reload', async (status) => {
    vi.mocked(generateUUID).mockReturnValue('request-2');
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(failed);
    const guidance = 'Project checkout 1 and shared folder have the same final folder name after following links. Edit the Project to use distinct final folder names, including after following links.';
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError(guidance, status));
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    act(() => hook.result.current.startOverFromCreation('request-1', {
      cwd: '/original-checkout', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    act(() => {
      hook.result.current.setDraft('Edited recovery objective');
      hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: '/second', shared_folder: '/shared' });
    });
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    await act(async () => { await hook.result.current.handleSend(); });
    expect(storedCreation()).toMatchObject({ kind: 'paused', request: { request_id: 'request-2', objective: 'Edited recovery objective' } });
    expect(hook.result.current.savedRequest?.objective).toBe('Edited recovery objective');
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    expect(hook.result.current.draft).toBe('Create the original objective');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Create the original objective');
    if (status === 400) expect(hook.result.current.error).toBe(guidance);
    expect(hook.result.current.recoverySelectionRequired).toBe(true);
    expect(readManagedRecoveryDraft()).toBeNull();
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => { await apiMock.getEnv.mock.results.at(-1)?.value; });
    expect(reloaded.result.current.savedRequest?.objective).toBe('Edited recovery objective');
    expect(reloaded.result.current.savedSubmissionReadOnly).toBe(true);
    expect(reloaded.result.current.draft).not.toBe('Edited recovery objective');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).not.toBe('Edited recovery objective');
    expect(reloaded.result.current.recoverySelectionRequired).toBe(true);
    expect(reloaded.result.current.canSend).toBe(false);
  });

  it('keeps a rejected managed request actionable through 404 and repeated pause write failures', async () => {
    apiMock.getProductConversationCreation.mockRejectedValue(new ApiResponseError('Not found', 404));
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Admission failed', 400));
    creationStoreMock.storeProductCreationRequest
      .mockImplementationOnce(async (stored: { request: { request_id: string } }) => {
        creationStoreState.records.set(stored.request.request_id, stored);
      })
      .mockRejectedValue(new Error('storage unavailable'));
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'project-1', name: 'Project', checkout_one: '/checkout', checkout_two: null, shared_folder: null }));
    await act(async () => { await hook.result.current.handleSend(); for (let i = 0; i < 12; i++) await Promise.resolve(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalled();
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    expect(storedCreation()).toMatchObject({ kind: 'paused', request: { objective: 'Create the original objective' } });
    expect(hook.result.current.error).toContain('Unable to preserve the rejected Project request');
    expect(hook.result.current.creating).toBe(false);
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.activeCreationRequestId).toBeNull();
    expect(creationStoreState.records.get('request-1')).toMatchObject({ kind: 'paused' });
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
  });

  it.each(['back', 'delayed winner'] as const)('keeps an ambiguous managed request actionable after repeated 404 pause failures: %s', async (action) => {
    const winner = deferred<ProductConversationCreationObservation>();
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Response lost', 503));
    apiMock.getProductConversationCreation
      .mockRejectedValueOnce(new ApiResponseError('Not found', 404))
      .mockRejectedValueOnce(new ApiResponseError('Not found', 404))
      .mockReturnValue(winner.promise);
    creationStoreMock.storeProductCreationRequest
      .mockImplementationOnce(async (stored: { request: { request_id: string } }) => {
        creationStoreState.records.set(stored.request.request_id, stored);
      })
      .mockRejectedValue(new Error('storage unavailable'));
    const hook = mountCreation();
    await prepareCreation(hook);
    act(() => hook.result.current.selectManagedProject({ id: 'project-1', name: 'Project', checkout_one: '/checkout', checkout_two: null, shared_folder: null }));
    await act(async () => { await hook.result.current.handleSend(); for (let i = 0; i < 12; i++) await Promise.resolve(); });
    await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
    expect(apiMock.getProductConversationCreation).toHaveBeenCalledTimes(2);
    expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    expect(storedCreation()).toMatchObject({ kind: 'paused' });
    expect(hook.result.current.creating).toBe(false);
    expect(hook.result.current.savedSubmissionReadOnly).toBe(true);
    expect(hook.result.current.error).not.toContain('rejected');
    expect(hook.result.current.error).toContain('Creation acceptance is uncertain');
    if (action === 'back') {
      act(() => hook.result.current.backFromSavedSubmission());
      expect(hook.result.current.activeCreationRequestId).toBeNull();
      expect(creationStoreState.records.get('request-1')).toMatchObject({ kind: 'paused' });
      await act(async () => { winner.resolve(pending); await winner.promise; });
      expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    } else {
      creationStoreMock.storeProductCreationRequest.mockImplementation(async (stored: { request: { request_id: string } }) => {
        creationStoreState.records.set(stored.request.request_id, stored);
      });
      await act(async () => { await vi.advanceTimersByTimeAsync(2000); });
      await act(async () => { winner.resolve(pending); await winner.promise; });
      expect(hook.result.current.creationObservation).toEqual(pending);
      expect(creationStoreState.records.get('request-1')).toMatchObject({ kind: 'managed-accepted' });
      expect(apiMock.createProductConversation).toHaveBeenCalledOnce();
    }
  });

  it('keeps the ordinary directory and draft across managed Start over, rejection, Back and reload', async () => {
    localStorage.setItem('phoenix-last-cwd', '/ordinary');
    localStorage.setItem('phoenix-new-conversation-draft', 'Unrelated draft');
    vi.mocked(generateUUID).mockReturnValue('request-2');
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(failed);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => hook.result.current.startOverFromCreation('request-1', {
      cwd: '/old-checkout', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => hook.result.current.selectManagedProject({ id: 'new', name: 'New', checkout_one: '/new', checkout_two: null, shared_folder: null }));
    apiMock.createProductConversation.mockRejectedValueOnce(new ApiResponseError('Rejected', 400));
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    await act(async () => { await hook.result.current.handleSend(); });
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.draft).toBe('Unrelated draft');
    expect(hook.result.current.cwd).toBe('/ordinary');
    hook.unmount();
    const reloaded = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(reloaded.result.current.cwd).toBe('/ordinary');
    expect(reloaded.result.current.draft).toBe('Unrelated draft');
    expect(reloaded.result.current.workspace).toBe('managed_worktree');
    await act(async () => { reloaded.result.current.setDirStatus('exists'); await reloaded.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenLastCalledWith(expect.objectContaining({ cwd: '/ordinary', objective: 'Unrelated draft' }));
    expect(apiMock.createProductConversation.mock.calls.at(-1)?.[0]).not.toHaveProperty('workspace');
  });

  it('clears an invalidated recovery Project on Back so the ordinary draft can send', async () => {
    localStorage.setItem('phoenix-last-cwd', '/ordinary');
    localStorage.setItem('phoenix-new-conversation-draft', 'Unrelated draft');
    const ready = { version: 3, kind: 'recovery-ready', request: { request_id: 'original', cwd: '/old', objective: 'Saved', model: 'model-1' }, managedProjectId: 'old', expectedRoots: [['git_checkout', '/old']], guidance: 'Missing', successorRequestId: 'successor' };
    seedStoredCreation('successor', ready);
    const hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    act(() => {
      hook.result.current.selectManagedProject({ id: 'new', name: 'New', checkout_one: '/new', checkout_two: null, shared_folder: null });
      hook.result.current.setWorkspace('use_this_checkout');
      hook.result.current.invalidateManagedProject();
      hook.result.current.setDirStatus('exists');
    });
    act(() => hook.result.current.backFromSavedSubmission());
    expect(hook.result.current.canSend).toBe(true);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenCalledWith(expect.objectContaining({ cwd: '/ordinary', objective: 'Unrelated draft' }));
    expect(apiMock.createProductConversation.mock.calls.at(-1)?.[0]).not.toHaveProperty('workspace');
  });

  it('retries initial failed cleanup without mixing ordinary attachments with the recovery', async () => {
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(failed);
    let hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.addImages([new File(['ordinary'], 'ordinary.png', { type: 'image/png' })]); });
    const original = { cwd: '/old', objective: 'Original', model: 'model-1', effort: null, images: [{ media_type: 'image/png', data: 'original-image' }], llm_language: null };
    creationStoreMock.clearProductCreationRequest.mockRejectedValueOnce(new Error('storage failed'));
    act(() => hook.result.current.startOverFromCreation('request-1', original));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.error).toContain('Start over was not applied');
    act(() => hook.result.current.setDraft('Ordinary edited after failure'));
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary edited after failure');
    expect(readManagedRecoveryDraft()).toBeNull();
    hook.unmount();
    hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Ordinary edited after failure');
    act(() => hook.result.current.startOverFromCreation('request-1', original));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Original');
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary edited after failure');
    expect(hook.result.current.images).toEqual(original.images);
    expect(hook.result.current.recoverySelectionRequired).toBe(true);
  });

  it('does not publish a recovery draft if the page reloads during deferred cleanup', async () => {
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(failed);
    const cleanup = deferred<void>();
    creationStoreMock.clearProductCreationRequest.mockImplementationOnce(async (requestId: string) => {
      await cleanup.promise;
      creationStoreState.records.delete(requestId);
      if (creationStoreState.activeRequestId === requestId) creationStoreState.activeRequestId = null;
    });
    let hook = mountCreation();
    await prepareCreation(hook);
    const original = { cwd: '/old', objective: 'Original', model: 'model-1', effort: null, images: [{ media_type: 'image/png', data: 'original-image' }], llm_language: null };
    act(() => hook.result.current.startOverFromCreation('request-1', original));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    act(() => hook.result.current.setDraft('Ordinary while clearing'));
    expect(readManagedRecoveryDraft()).toBeNull();
    hook.unmount();
    await act(async () => { cleanup.resolve(); await cleanup.promise; });
    expect(creationStoreState.records.has('request-1')).toBe(false);
    expect(readManagedRecoveryDraft()).toBeNull();
    hook = mountCreation();
    await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Ordinary while clearing');
    act(() => hook.result.current.startOverFromCreation('request-1', original));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.draft).toBe('Original');
    expect(hook.result.current.images).toEqual(original.images);
    expect(localStorage.getItem('phoenix-new-conversation-draft')).toBe('Ordinary while clearing');
  });

  it.each([false, true])('does not clobber an active recovery draft on repeat (reload=%s)', async reload => {
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(failed);
    let hook = mountCreation();
    await prepareCreation(hook);
    const original = { cwd: '/old', objective: 'Original', model: 'model-1', effort: null, images: [{ media_type: 'image/png', data: 'original-image' }], llm_language: null };
    act(() => hook.result.current.startOverFromCreation('request-1', original));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    act(() => hook.result.current.setDraft('Edited'));
    if (reload) { hook.unmount(); hook = mountCreation(); await act(async () => { for (let i = 0; i < 12; i++) await Promise.resolve(); }); }
    else act(() => hook.result.current.removeImage(0));
    vi.mocked(processImageFiles).mockResolvedValueOnce([{ media_type: 'image/png', data: 'replacement' }]);
    await act(async () => { await hook.result.current.addImages([new File(['new'], 'new.png', { type: 'image/png' })]); });
    act(() => { hook.result.current.setSelectedModel('other-model'); hook.result.current.setSelectedEffort('low'); hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected', checkout_two: null, shared_folder: null }); hook.result.current.setWorkspace('use_this_checkout'); });
    act(() => hook.result.current.startOverFromCreation('request-1', original));
    await act(async () => { for (let i = 0; i < 8; i++) await Promise.resolve(); });
    expect(hook.result.current.error).toContain('already being edited');
    expect(hook.result.current.draft).toBe('Edited');
    expect(hook.result.current.images).toEqual([{ media_type: 'image/png', data: 'replacement' }]);
    expect(hook.result.current.selectedModel).toBe('other-model');
    expect(hook.result.current.selectedEffort).toBe('low');
    expect(hook.result.current.cwd).toBe('/selected');
    expect(hook.result.current.workspace).toBe('use_this_checkout');
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it.each(['failed', 'cancelled'] as const)('permits another managed Start over after retry %s and reload', async (kind) => {
    vi.mocked(generateUUID).mockReturnValue('request-2');
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.creationRecoveryDestination.mockResolvedValue('managed');
    apiMock.getProductConversationCreation.mockResolvedValue(failed);
    apiMock.createProductConversation.mockResolvedValue({ request_id: 'request-2', product_conversation_id: 'product-1' });
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    act(() => hook.result.current.startOverFromCreation('request-1', {
      cwd: '/original-checkout', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    act(() => hook.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: '/second', shared_folder: '/shared' }));
    apiMock.getProductConversationCreation.mockResolvedValue({ ...(kind === 'failed' ? failed : cancelled), request_id: 'request-2' });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(readManagedRecoveryDraft()).toBeNull();
    expect(storedCreation()).toMatchObject({ kind: 'managed-accepted', request: { request_id: 'request-2' }, managedProjectId: 'selected-project', productConversationId: 'product-1' });
    hook.unmount();
    const reloaded = mountCreation();
    await prepareCreation(reloaded);
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    vi.mocked(generateUUID).mockReturnValue('request-3');
    act(() => reloaded.result.current.startOverFromCreation('request-2', {
      cwd: '/selected-checkout', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    expect(readManagedRecoveryDraft()).toEqual({ requestId: 'request-2', text: 'Retry objective' });
    expect(reloaded.result.current.savedSubmissionReadOnly).toBe(false);
    expect(reloaded.result.current.draft).toBe('Retry objective');
    expect(reloaded.result.current.recoverySelectionRequired).toBe(true);
    vi.mocked(generateUUID).mockReturnValue('request-3');
    act(() => {
      reloaded.result.current.setDraft('Changed retry objective');
      reloaded.result.current.selectManagedProject({ id: 'selected-project', name: 'Project', checkout_one: '/selected-checkout', checkout_two: '/second', shared_folder: '/shared' });
    });
    expect(readManagedRecoveryDraft()?.text).toBe('Changed retry objective');
    apiMock.createProductConversation.mockResolvedValueOnce({ request_id: 'request-3', product_conversation_id: 'product-3' });
    apiMock.getProductConversationCreation.mockReturnValue(new Promise(() => {}));
    await act(async () => { await reloaded.result.current.handleSend(); });
    expect(apiMock.createProductConversation).toHaveBeenLastCalledWith(expect.objectContaining({ request_id: 'request-3', objective: 'Changed retry objective' }), 'selected-project', expect.any(Array));
    expect(reloaded.result.current.error ?? '').not.toContain('Another Project recovery draft');
  });

  it.each(['unsupported_project', 'error'] as const)('retains original recovery when destination is %s', async (destination) => {
    seedStoredCreation('request-1', { version: 3, kind: 'accepted', requestId: 'request-1', productConversationId: 'product-1' });
    apiMock.getProductConversationCreation.mockResolvedValue(cancelled);
    if (destination === 'error') apiMock.creationRecoveryDestination.mockRejectedValue(new Error('offline'));
    else apiMock.creationRecoveryDestination.mockResolvedValue(destination);
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await Promise.resolve(); await Promise.resolve(); });
    act(() => hook.result.current.startOverFromCreation('request-1', {
      cwd: '/repo', objective: 'Retry objective', model: 'model-1', effort: null, images: [], llm_language: null,
    }));
    await act(async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); });
    expect(storedCreation()).not.toBeNull();
    expect(hook.result.current.error).toContain('Start over was not applied');
    expect(apiMock.createProductConversation).not.toHaveBeenCalled();
  });

  it.each(['failed', 'cancelled'] as const)('allows explicitly forgetting an actionless %s terminal result and starting anew', async (kind) => {
    const terminal: ProductConversationCreationObservation = kind === 'failed'
      ? { ...failed, allowed_actions: [] } : { ...cancelled, allowed_actions: [] };
    apiMock.getProductConversationCreation.mockResolvedValue(terminal);
    generateUUIDMock.mockReturnValueOnce('request-1').mockReturnValue('request-2');
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.result.current.canSend).toBe(false);
    act(() => hook.result.current.forgetCreationObservation('request-1'));
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(hook.result.current.canSend).toBe(true);
    expect(storedCreation()).toBeNull();
    expect(hook.result.current.creationObservation).toBeNull();
    expect(hook.result.current.error).toContain('server record has not been deleted');
    apiMock.createProductConversation.mockResolvedValue({ request_id: 'request-2', product_conversation_id: 'product-2' });
    apiMock.getProductConversationCreation.mockResolvedValue({ ...pending, request_id: 'request-2', product_conversation_id: 'product-2' });
    await act(async () => { await hook.result.current.handleSend(); });
    expect(apiMock.createProductConversation.mock.calls.at(-1)![0].request_id).toBe('request-2');
  });

  it('does not navigate on a status response for another request', async () => {
    apiMock.getProductConversationCreation.mockResolvedValue({ ...published, request_id: 'unrelated-request' });
    const hook = mountCreation();
    await prepareCreation(hook);
    await act(async () => { await hook.result.current.handleSend(); });
    expect(hook.navigate).not.toHaveBeenCalled();
    expect(hook.result.current.error).toContain('did not match');
    expect(hook.result.current.creating).toBe(true);
  });
});
