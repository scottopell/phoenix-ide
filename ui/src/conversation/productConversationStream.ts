import * as v from 'valibot';
import { ProductConversationsSnapshotSchema, type ProductConversationsSnapshotData } from '../sseSchemas';

export type ProductConversationListLifecycle = 'open' | 'all';

export interface ProductConversationStreamHandlers {
  /** The whole list: first when the stream opens, then each time it changes. */
  onList: (snapshot: ProductConversationsSnapshotData) => void;
  /** The stream closed or sent something unreadable; it is closed already. */
  onError: (message: string) => void;
}

/**
 * The server's product conversation list stream (REQ-API-035). An object so
 * tests and Ladle fixtures can replace `open`.
 */
export const productConversationStream = {
  open(lifecycle: ProductConversationListLifecycle, handlers: ProductConversationStreamHandlers): () => void {
    const source = new EventSource(`/api/product-conversations/events?lifecycle=${lifecycle}`);
    let closed = false;
    const fail = (message: string) => {
      if (closed) return;
      closed = true;
      source.close();
      handlers.onError(message);
    };
    source.addEventListener('product_conversations_snapshot', (event) => {
      if (closed) return;
      let payload: unknown;
      try {
        payload = JSON.parse((event as MessageEvent<string>).data);
      } catch {
        fail('the server sent an unreadable list');
        return;
      }
      const parsed = v.safeParse(ProductConversationsSnapshotSchema, payload);
      if (!parsed.success) {
        fail('the server sent an unreadable list');
        return;
      }
      handlers.onList(parsed.output);
    });
    // EventSource would reconnect on its own; the list store paces reconnects.
    source.onerror = () => fail('the connection to the server was lost');
    return () => {
      closed = true;
      source.close();
    };
  },
};
