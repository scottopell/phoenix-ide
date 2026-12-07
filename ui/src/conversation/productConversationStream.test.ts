import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { productConversationStream } from './productConversationStream';

class FakeEventSource {
  static last: FakeEventSource | null = null;
  readonly listeners = new Map<string, (event: MessageEvent<string>) => void>();
  onerror: (() => void) | null = null;
  closed = false;
  constructor(readonly url: string) { FakeEventSource.last = this; }
  addEventListener(type: string, listener: (event: MessageEvent<string>) => void): void {
    this.listeners.set(type, listener);
  }
  close(): void { this.closed = true; }
  emit(type: string, data: string): void {
    this.listeners.get(type)?.({ data } as MessageEvent<string>);
  }
}

const list = { product_conversations: [], coordinator: null, history_count: 2 };

describe('productConversationStream.open', () => {
  const original = globalThis.EventSource;
  beforeEach(() => {
    globalThis.EventSource = FakeEventSource as unknown as typeof EventSource;
  });
  afterEach(() => {
    globalThis.EventSource = original;
  });

  it('asks for the lifecycle and hands each list on', () => {
    const onList = vi.fn();
    productConversationStream.open('all', { onList, onError: vi.fn() });
    const source = FakeEventSource.last!;
    expect(source.url).toBe('/api/product-conversations/events?lifecycle=all');
    source.emit('product_conversations_snapshot', JSON.stringify({ sequence_id: 3, list }));
    source.emit('product_conversations_snapshot', JSON.stringify({ sequence_id: 5, list }));
    expect(onList.mock.calls.map(([snapshot]) => snapshot.sequence_id)).toEqual([3, 5]);
  });

  it.each(['not json', JSON.stringify({ sequence_id: '3', list })])('closes and reports an unreadable list: %s', (data) => {
    const onError = vi.fn();
    const onList = vi.fn();
    productConversationStream.open('open', { onList, onError });
    const source = FakeEventSource.last!;
    source.emit('product_conversations_snapshot', data);
    expect(source.closed).toBe(true);
    expect(onError).toHaveBeenCalledWith('the server sent an unreadable list');
    source.emit('product_conversations_snapshot', JSON.stringify({ sequence_id: 4, list }));
    expect(onList).not.toHaveBeenCalled();
  });

  it('closes and reports a lost connection once, leaving reconnects to the caller', () => {
    const onError = vi.fn();
    productConversationStream.open('open', { onList: vi.fn(), onError });
    const source = FakeEventSource.last!;
    source.onerror!();
    source.onerror!();
    expect(source.closed).toBe(true);
    expect(onError).toHaveBeenCalledTimes(1);
  });

  it('sends nothing after it is closed', () => {
    const onList = vi.fn();
    const onError = vi.fn();
    const close = productConversationStream.open('open', { onList, onError });
    const source = FakeEventSource.last!;
    close();
    source.emit('product_conversations_snapshot', JSON.stringify({ sequence_id: 1, list }));
    source.onerror!();
    expect(source.closed).toBe(true);
    expect([onList.mock.calls.length, onError.mock.calls.length]).toEqual([0, 0]);
  });
});
