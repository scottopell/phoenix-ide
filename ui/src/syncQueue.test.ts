import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { PendingOperation } from './cache';

const { apiMock, cacheMock } = vi.hoisted(() => ({
  apiMock: {
    sendMessage: vi.fn(),
    archiveConversation: vi.fn(),
    renameProductConversation: vi.fn(),
    archiveChain: vi.fn(),
  },
  cacheMock: { deletePendingOp: vi.fn() },
}));

vi.mock('./api', async () => {
  const actual = await vi.importActual<typeof import('./api')>('./api');
  return { ...actual, api: apiMock };
});

vi.mock('./cache', () => ({ cacheDB: cacheMock }));

import { processAndDeletePendingOperation, syncQueue } from './syncQueue';
import { ConflictError } from './api';

function makeOp(type: string): PendingOperation {
  return {
    id: 'op-1',
    type,
    conversationId: 'conv-1',
    payload: {},
    createdAt: new Date(),
    retryCount: 0,
    status: 'pending',
  } as unknown as PendingOperation;
}

describe('SyncQueue legacy op draining', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  // Archive became a terminal lifecycle transition and the unarchive endpoints
  // were removed, but an offline `unarchive` op may already sit in IndexedDB
  // from before the upgrade. It must drain as a no-op (resolve, hit no API) so
  // the row is deleted and the offline banner clears — not throw forever.
  it('drains a legacy unarchive op without throwing or calling any API', async () => {
    await expect(syncQueue.processOperation(makeOp('unarchive'))).resolves.toBeUndefined();
    expect(apiMock.archiveConversation).not.toHaveBeenCalled();
  });

  it('drains a legacy unarchive_chain op without throwing or calling any API', async () => {
    await expect(syncQueue.processOperation(makeOp('unarchive_chain'))).resolves.toBeUndefined();
    expect(apiMock.archiveChain).not.toHaveBeenCalled();
  });

  it.each(['delete', 'delete_chain'])('drains a retired %s op without calling any API', async (type) => {
    await expect(syncQueue.processOperation(makeOp(type))).resolves.toBeUndefined();
    for (const call of Object.values(apiMock)) expect(call).not.toHaveBeenCalled();
  });

  it('still throws on a genuinely unknown op type so the row is retried, not silently dropped', async () => {
    await expect(syncQueue.processOperation(makeOp('teleport'))).rejects.toThrow(
      /Unknown operation type/,
    );
  });

  it('replays an already-persisted legacy rename through the canonical product operation', async () => {
    const op = makeOp('rename');
    (op as unknown as { payload: { name: string } }).payload = { name: 'Renamed title' };
    await syncQueue.processOperation(op);
    expect(apiMock.renameProductConversation).toHaveBeenCalledWith('conv-1', 'Renamed title');
  });

  it.each([undefined, 'literal_text'] as const)('retains send policy %s during offline replay', async (policy) => {
    const op = makeOp('send_message');
    op.payload = { text: '/skill @file', images: [], files: [], localId: 'msg-1', ...(policy === undefined ? {} : { expansionPolicy: policy }) };
    await syncQueue.processOperation(op);
    expect(apiMock.sendMessage).toHaveBeenCalledWith('conv-1', '/skill @file', [], [], 'msg-1', policy);
  });

  it('processes a current archive op through the api', async () => {
    await syncQueue.processOperation(makeOp('archive'));
    expect(apiMock.archiveConversation).toHaveBeenCalledWith('conv-1');
  });

  it('drains archive replay when durable Close requires manual attention', async () => {
    apiMock.archiveConversation.mockRejectedValueOnce(new ConflictError({
      error: 'Close settlement in progress',
      error_type: 'close_settlement_in_progress',
    }));
    await expect(syncQueue.processOperation(makeOp('archive'))).resolves.toBeUndefined();
  });

  it('drains archive replay when durable Close cancellation wins', async () => {
    apiMock.archiveConversation.mockRejectedValueOnce(new ConflictError({
      error: 'Close was cancelled',
      error_type: 'close_cancelled',
    }));
    await expect(processAndDeletePendingOperation(makeOp('archive'))).resolves.toBeUndefined();
    expect(cacheMock.deletePendingOp).toHaveBeenCalledWith('op-1');
    expect(apiMock.archiveConversation).toHaveBeenCalledTimes(1);
  });

  it('drains lost-response archive replay when another client already closed it', async () => {
    apiMock.archiveConversation.mockRejectedValueOnce(new ConflictError({
      error: 'ProductConversation is already in History',
      error_type: 'close_already_history',
    }));
    await expect(processAndDeletePendingOperation(makeOp('archive'))).resolves.toBeUndefined();
    expect(cacheMock.deletePendingOp).toHaveBeenCalledWith('op-1');
    expect(apiMock.archiveConversation).toHaveBeenCalledTimes(1);
  });

  it('retains archive replay for unrelated conflicts', async () => {
    apiMock.archiveConversation.mockRejectedValueOnce(new ConflictError({
      error: 'unrelated',
      error_type: 'proposal_resolved',
    }));
    await expect(syncQueue.processOperation(makeOp('archive'))).rejects.toThrow();
  });

  it('drains chain archive replay when durable Close owns resolution', async () => {
    apiMock.archiveChain.mockRejectedValueOnce(new ConflictError({
      error: 'Close requires confirmation',
      error_type: 'close_stop_work_confirmation_required',
    }));
    await expect(syncQueue.processOperation(makeOp('archive_chain'))).resolves.toBeUndefined();
  });

  it('retains chain archive replay for unrelated failures', async () => {
    apiMock.archiveChain.mockRejectedValueOnce(new Error('offline'));
    await expect(syncQueue.processOperation(makeOp('archive_chain'))).rejects.toThrow('offline');
  });
});
