import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { api } from '../api';
import type { Conversation, Message } from '../api';
import { isAgentWorking } from '../utils';
import { useConversationInlineStream } from './useConversationInlineStream';

const sources: FakeEventSource[] = [];
class FakeEventSource extends EventTarget {
  static readonly CLOSED = 2;
  readyState = 1;
  constructor() {
    super();
    sources.push(this);
  }
  close() { this.readyState = 2; }
  emit(type: string, data: unknown) {
    this.dispatchEvent(new MessageEvent(type, { data: JSON.stringify(data) }));
  }
}

const conversation = {
  id: 'child', slug: 'child', model: 'mock', cwd: '/repo', created_at: '', updated_at: '', message_count: 1,
  browser_session_active: false, terminal_uses_tmux: false, work_scope_key: 'child', transcript_generation: 1,
  state: { type: 'llm_requesting', attempt: 1 },
} as unknown as Conversation;
const message = (id: string, sequence: number, type: string, content: unknown) => ({
  event_presentation: null, message_id: id, sequence_id: sequence, conversation_id: 'child', message_type: type,
  origin: { kind: 'system_generated' }, content, created_at: '2026-01-01T00:00:00Z',
}) as unknown as Message;

beforeEach(() => {
  sources.length = 0;
  vi.stubGlobal('EventSource', FakeEventSource);
  vi.spyOn(api, 'getConversation').mockResolvedValue({
    conversation, messages: [message('opening', 5, 'user', { text: 'go' })], context_window_size: 0,
  } as unknown as Awaited<ReturnType<typeof api.getConversation>>);
});
afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

const filler = {
  error: { sequence_id: 6, message: 'could not save', error: {} },
  conversation_update: { sequence_id: 6, conversation: {} },
};

it.each(['error', 'conversation_update'] as const)('applies what follows a sequenced %s event', async (type) => {
  const { result } = renderHook(() => useConversationInlineStream('child', true, true));
  await waitFor(() => expect(sources).toHaveLength(1));
  const source = sources[0]!;
  act(() => {
    source.emit(type, filler[type]);
  });
  expect(result.current.error).toBe(type === 'error' ? 'could not save' : null);
  act(() => {
    source.emit('message', {
      opening: null, sequence_id: 7,
      message: message('receipt', 7, 'tool', { tool_use_id: 'call', content: 'Sub-agent result recorded.', is_error: false }),
    });
    source.emit('state_change', {
      sequence_id: 8, state: { type: 'completed', result: 'done' }, presentation_mode: 'done',
      state_updated_at: '2026-01-01T00:00:01Z',
    });
  });
  const state = result.current;
  expect(state.type).toBe('ready');
  if (state.type !== 'ready') return;
  expect(state.atom.messages.map((row) => row.message_id)).toEqual(['opening', 'receipt']);
  expect(isAgentWorking(state.atom.phase)).toBe(false);
  expect(state.atom.lastAppliedEventSeq).toBe(8);
  expect(state.atom.eventGap ?? null).toBeNull();
});
