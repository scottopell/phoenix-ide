import { api } from '../api';
import { productConversationStream, type ProductConversationListLifecycle, type ProductConversationStreamHandlers } from './productConversationStream';

interface Connection {
  lifecycle: ProductConversationListLifecycle;
  handlers: ProductConversationStreamHandlers;
  open: boolean;
}

const connections = new Set<Connection>();

function send(connection: Connection): Promise<void> {
  // Never answers synchronously, as the real stream never does.
  return Promise.resolve()
    .then(() => api.listProductConversations(undefined, connection.lifecycle))
    .then((list) => { if (connection.open) connection.handlers.onList({ sequence_id: 0, list }); })
    .catch((error: unknown) => {
      if (!connection.open) return;
      connection.open = false;
      connections.delete(connection);
      connection.handlers.onError(error instanceof Error ? error.message : 'Failed to refresh conversations');
    });
}

/**
 * Test and Ladle double for the list stream: each connection sends the list
 * that `api.listProductConversations` (as the fixture or test mocks it)
 * answers, as its first event. Returns a restore.
 */
export function serveProductConversationStreamFromListRead(): () => void {
  const original = productConversationStream.open;
  productConversationStream.open = (lifecycle, handlers) => {
    const connection: Connection = { lifecycle, handlers, open: true };
    connections.add(connection);
    void send(connection);
    return () => {
      connection.open = false;
      connections.delete(connection);
    };
  };
  return () => {
    connections.clear();
    productConversationStream.open = original;
  };
}

/** Sends every open connection the list read answers now, as the server does after a change. */
export async function sendListAgain(): Promise<void> {
  await Promise.all([...connections].map(send));
}
