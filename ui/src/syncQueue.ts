// Sync queue for handling offline operations

import { api, ConflictError } from './api';
import { cacheDB, type PendingOperation } from './cache';
import { notifyArchiveCloseConflict } from './notifications';

const RETIRED_OPERATIONS = new Set(['unarchive', 'unarchive_chain', 'delete', 'delete_chain']);

export class SyncQueue {
  async processOperation(op: PendingOperation): Promise<void> {
    switch (op.type) {
      case 'send_message': {
        if (!op.payload.localId) {
          throw new Error('send_message requires localId');
        }
        if (!op.payload.text && (op.payload.files || []).length === 0 && (op.payload.images || []).length === 0) {
          throw new Error('send_message requires text or attachments');
        }
        try {
          await api.sendMessage(
            op.conversationId,
            op.payload.text || '',
            op.payload.images || [],
            op.payload.files || [],
            op.payload.localId,
            op.payload.expansionPolicy,
          );
        } catch (error) {
          if (!(error instanceof ConflictError && error.detail.error_type === 'target_unavailable')) throw error;
        }
        break;
      }
      case 'archive':
        try {
          await api.archiveConversation(op.conversationId);
        } catch (error) {
          if (!notifyArchiveCloseConflict(op.conversationId, error)) throw error;
        }
        break;
      
      case 'rename':
        if (!op.payload.name) {
          throw new Error('rename requires name');
        }
        await api.renameProductConversation(
          op.conversationId,
          op.payload.name,
        );
        break;

      case 'archive_chain':
        try {
          await api.archiveChain(op.conversationId);
        } catch (error) {
          if (!notifyArchiveCloseConflict(op.conversationId, error)) throw error;
        }
        break;

      default: {
        // Ops persisted in IndexedDB by an older UI whose endpoints no longer
        // exist. Drain them as no-ops so the row clears and the queue moves on.
        const legacyType = (op as { type: string }).type;
        if (RETIRED_OPERATIONS.has(legacyType)) {
          console.debug('Draining retired queue op:', legacyType);
          break;
        }
        throw new Error(`Unknown operation type: ${(op as PendingOperation).type}`);
      }
    }
  }
}

export const syncQueue = new SyncQueue();

export async function processAndDeletePendingOperation(op: PendingOperation): Promise<void> {
  await syncQueue.processOperation(op);
  await cacheDB.deletePendingOp(op.id);
}
