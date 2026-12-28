// Tests for the `api.continueConversation` client (REQ-BED-030, task 24696).
//
// The endpoint creates a successor and submits its opening handoff. A second
// call returns the existing continuation without resending the handoff.

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { api, canChangeModelInState, ConflictError, type ConversationState } from './api';
import { canCancelConversationState } from './utils';

describe('question response API identity', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ success: true }),
    }));
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('includes the pending identity in answer and dismiss bodies', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;

    await api.respondToQuestion('conversation', 'request-q2', { Question: 'Answer' });
    await api.dismissQuestion('conversation', 'request-q2');

    expect(fetchMock).toHaveBeenNthCalledWith(
      1,
      '/api/conversations/conversation/respond',
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          request_id: 'request-q2',
          answers: { Question: 'Answer' },
          annotations: undefined,
        }),
      },
    );
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      '/api/conversations/conversation/dismiss-question',
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ request_id: 'request-q2' }),
      },
    );
  });
});

describe('canonical product-conversation naming', () => {
  beforeEach(() => vi.stubGlobal('fetch', vi.fn()));
  afterEach(() => vi.unstubAllGlobals());

  it('uses one PATCH title and POST regenerate flow, returning aggregate rows', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    const row = { product_conversation_id: 'product-1' };
    fetchMock.mockResolvedValue({ ok: true, json: async () => row } as unknown as Response);

    await expect(api.renameProductConversation('conv/id', 'A title')).resolves.toEqual(row);
    await expect(api.regenerateProductConversationName('product-1')).resolves.toEqual(row);

    expect(fetchMock).toHaveBeenNthCalledWith(1, '/api/product-conversations/conv%2Fid/title', {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ title: 'A title' }),
    });
    expect(fetchMock).toHaveBeenNthCalledWith(2, '/api/product-conversations/product-1/regenerate-name', {
      method: 'POST',
    });
  });
});

describe('api.getSystemPrompt', () => {
  it('passes the abort signal to fetch and returns the prompt', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ system_prompt: 'preview' }),
    });
    vi.stubGlobal('fetch', fetchMock);
    try {
      const controller = new AbortController();
      await expect(api.getSystemPrompt('conv-1', controller.signal)).resolves.toBe('preview');
      expect(fetchMock).toHaveBeenCalledWith('/api/conversations/conv-1/system-prompt', { signal: controller.signal });
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe('api.continueConversation', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('POSTs /api/conversations/:id/continue and returns the parsed response', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        conversation_id: 'new-conv-id',
        slug: 'new-conv-slug',
        status: 'accepted',
      }),
    } as unknown as Response);

    const request = { handoff: 'Generated handoff', message_id: 'message-1' };
    const res = await api.continueConversation('parent-id', request);

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversations/parent-id/continue',
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
      },
    );
    expect(res).toEqual({
      conversation_id: 'new-conv-id',
      slug: 'new-conv-slug',
      status: 'accepted',
    });
  });

  it('surfaces already_exists when the parent had a continuation', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        conversation_id: 'existing-id',
        slug: 'existing-slug',
        status: 'already_exists',
      }),
    } as unknown as Response);

    const res = await api.continueConversation('parent-id', { handoff: 'ignored', message_id: 'message-2' });
    expect(res.status).toBe('already_exists');
    expect(res.slug).toBe('existing-slug');
  });

  it('throws ConflictError on 409 so the UI can dispatch on error_type', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: false,
      status: 409,
      json: async () => ({
        error: 'Conversation is not in context-exhausted state (current: Idle); ...',
        error_type: 'parent_not_context_exhausted',
      }),
    } as unknown as Response);

    await expect(api.continueConversation('parent-id', { handoff: 'handoff', message_id: 'message-3' })).rejects.toBeInstanceOf(ConflictError);
  });

  it('throws a generic Error on 404 (parent not found)', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: false,
      status: 404,
      json: async () => ({ error: 'Conversation not found: parent-id' }),
    } as unknown as Response);

    await expect(api.continueConversation('parent-id', { handoff: 'handoff', message_id: 'message-3' })).rejects.toThrow(
      /Conversation not found/,
    );
  });
});

describe('conversation route client', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('reads route by id', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({ id: 'conv-1', slug: 'slug-1' }),
    } as unknown as Response);

    await api.getConversationRoute('conv/1');

    expect(fetchMock).toHaveBeenCalledWith('/api/conversation-reads/route', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ reference: 'conv/1' }),
    });
  });

  it('reads route by slug', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({ id: 'conv-1', slug: 'slug one' }),
    } as unknown as Response);

    await api.getConversationRouteBySlug('slug one');

    expect(fetchMock).toHaveBeenCalledWith('/api/conversation-reads/route/by-slug', {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ reference: 'slug one' }),
    });
  });
});

describe('steering queue client', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('encodes conversation and message ids as URL path segments', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({ ok: true, status: 204 } as Response);

    await api.cancelSteeringMessage('conv/one', 'message?#/two');

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversations/conv%2Fone/steering-queue/message%3F%23%2Ftwo',
      { method: 'DELETE' },
    );
  });
});

describe('conversation message history clients', () => {
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn());
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('reads latest messages with limit query', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        messages: [],
        tombstones: [],
        transcript_generation: null,
        server_message_tail: 42,
      }),
    } as unknown as Response);

    await api.getConversationMessagesLatest('conv/id', 25);

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversation-reads/messages/latest?limit=25',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ reference: 'conv/id' }) }),
    );
  });

  it('throws MessageSliceAlignmentError for typed bad-request latest-message alignment failures', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: false,
      status: 400,
      json: async () => ({
        error: 'Aligned message slice exceeds the server response ceiling of 100 messages',
        error_type: 'message_slice_render_unit_ceiling_exceeded',
      }),
    } as unknown as Response);

    await expect(api.getConversationMessagesLatest('conv/id', 25)).rejects.toMatchObject({
      name: 'MessageSliceAlignmentError',
      message: 'Aligned message slice exceeds the server response ceiling of 100 messages',
    });
  });

  it('does not throw MessageSliceAlignmentError for unrelated latest-message failures', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: false,
      status: 500,
      json: async () => ({
        error: 'database offline',
      }),
    } as unknown as Response);

    await expect(api.getConversationMessagesLatest('conv/id', 25)).rejects.toMatchObject({
      name: 'Error',
      message: 'database offline',
    });
  });

  it('reads messages before a sequence using before_message_sequence', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        messages: [], tombstones: [], transcript_generation: null, server_message_tail: 9,
      }),
    } as unknown as Response);

    await api.getConversationMessagesBefore('conv-1', 77, 10);

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversation-reads/messages?before_message_sequence=77&limit=10',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ reference: 'conv-1' }) }),
    );
  });

  it('reads messages after a sequence using after_message_sequence', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        messages: [], tombstones: [], transcript_generation: null, server_message_tail: 9,
      }),
    } as unknown as Response);

    await api.getConversationMessagesAfter('conv-1', 88, 11);

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversation-reads/messages?after_message_sequence=88&limit=11',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ reference: 'conv-1' }) }),
    );
  });

  it('reads an exact range with explicit start/end_message_sequence params', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        messages: [], missing_sequences: [], tombstones: [], transcript_generation: 3, server_message_tail: 12,
      }),
    } as unknown as Response);

    await api.getConversationMessageRange('conv-1', 5, 12);

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversation-reads/messages/range?start_message_sequence=5&end_message_sequence=12',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ reference: 'conv-1' }) }),
    );
  });

  it('reads messages around a pivot sequence with before/after query params', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({
        before: [], after: [], tombstones: [], transcript_generation: null, server_message_tail: 12,
      }),
    } as unknown as Response);

    await api.getConversationMessagesAround('conv-1', 17, 4, 6);

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/conversation-reads/messages/around/17?before=4&after=6',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ reference: 'conv-1' }) }),
    );
  });

  it('GETs and PUTs ordinary automatic continuation by encoded aggregate reference', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({
        aggregate: { kind: 'ordinary', product_conversation_id: 'pc/1' },
        auto_continue_on_context_exhaustion: true,
        admission: null,
      }),
    } as unknown as Response);

    await api.getProductConversationAutomaticContinuation('pc/1');
    await api.updateProductConversationAutomaticContinuation('pc/1', true);

    expect(fetchMock).toHaveBeenNthCalledWith(
      1,
      '/api/product-conversations/pc%2F1/automatic-continuation',
    );
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      '/api/product-conversations/pc%2F1/automatic-continuation',
      {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ auto_continue_on_context_exhaustion: true }),
      },
    );
  });

  it('GETs and PUTs Global Coordinator automatic continuation', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({
        aggregate: { kind: 'coordinator', product_conversation_id: 'coordinator' },
        auto_continue_on_context_exhaustion: false,
        admission: null,
      }),
    } as unknown as Response);

    await api.getCoordinatorAutomaticContinuation();
    await api.updateCoordinatorAutomaticContinuation(false);

    expect(fetchMock).toHaveBeenNthCalledWith(1, '/api/global/coordinator/automatic-continuation');
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      '/api/global/coordinator/automatic-continuation',
      {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ auto_continue_on_context_exhaustion: false }),
      },
    );
  });

  it('GETs the product conversation list', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({ product_conversations: [] }),
    } as unknown as Response);

    await api.listProductConversations();

    expect(fetchMock).toHaveBeenCalledWith('/api/product-conversations?lifecycle=open');
  });

  it('GETs the product conversation creation recovery list', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({ product_creations: [] }),
    } as unknown as Response);

    await api.listProductConversationCreations();

    expect(fetchMock).toHaveBeenCalledWith('/api/product-conversations/creation');
  });

  it('POSTs cancel product creation', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({ ok: true, status: 200 } as Response);

    await api.cancelProductConversationCreation('req/1');

    expect(fetchMock).toHaveBeenCalledWith('/api/product-conversations/creation/req%2F1/cancel', { method: 'POST' });
  });

  it('POSTs retry product creation delivery', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({ ok: true, status: 200 } as Response);

    await api.retryProductConversationDelivery('req/1');

    expect(fetchMock).toHaveBeenCalledWith('/api/product-conversations/creation/req%2F1/retry-delivery', { method: 'POST' });
  });

  it('DELETEs a product creation', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({ ok: true, status: 200 } as Response);

    await api.deleteProductConversationCreation('req/1');

    expect(fetchMock).toHaveBeenCalledWith('/api/product-conversations/creation/req%2F1', { method: 'DELETE' });
  });

  it('preserves the actionable product creation deletion blocker', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({ ok: false, status: 400, json: async () => ({ error: 'Deletion is blocked; retry after the effect completes.' }) } as Response);

    await expect(api.deleteProductConversationCreation('req/1')).rejects.toMatchObject({
      message: 'Deletion is blocked; retry after the effect completes.', status: 400,
    });
  });

  it('reads a product conversation snapshot with message_limit and before params', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: true,
      status: 200,
      json: async () => ({ latest_opening: { status: 'none' }, segments: [], has_older: false, before: null }),
    } as unknown as Response);

    await api.getProductConversationSnapshot('pc-1', { message_limit: 100, before: 'cursor-1' });

    expect(fetchMock).toHaveBeenCalledWith('/api/product-conversation-reads/snapshot?message_limit=100&before=cursor-1',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ reference: 'pc-1' }) }));
  });

  it('preserves snapshot HTTP status for stale-cursor recovery', async () => {
    const fetchMock = globalThis.fetch as unknown as ReturnType<typeof vi.fn>;
    fetchMock.mockResolvedValueOnce({
      ok: false,
      status: 400,
    } as unknown as Response);

    await expect(api.getProductConversationSnapshot('pc-1', { before: 'stale' }))
      .rejects.toMatchObject({ status: 400 });
  });
});

describe('canCancelConversationState', () => {
  const cases: ReadonlyArray<readonly [ConversationState, boolean]> = [
    [{ type: 'idle' }, false],
    [{ type: 'error', message: 'overloaded', error_kind: 'server_overloaded' }, false],
    [{ type: 'awaiting_llm' }, false],
    [{ type: 'llm_requesting', attempt: 1 }, true],
    [{ type: 'tool_executing', current_tool: { id: 't', name: 'bash', input: {} }, remaining_tools: [] }, true],
    [{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }, true],
    [{ type: 'awaiting_continuation', attempt: 1 }, false],
    [{ type: 'cancelling' }, false],
    [{ type: 'cancelling_tool', tool_use_id: 't', skipped_tools: [] }, false],
    [{ type: 'cancelling_sub_agents', pending: [] }, false],
    [{ type: 'awaiting_task_approval', title: 't', priority: 'p1', plan: 'p' }, true],
    [{ type: 'awaiting_user_response', questions: [] }, false],
    [{ type: 'context_exhausted', summary: 's' }, false],
    [{ type: 'awaiting_recovery', message: 'm', recovery_kind: 'credential', resume: { type: 'conversation_turn' } }, true],
    [{ type: 'terminal' }, false],
    [{ type: 'handed_off', successor_conv_id: 'next' }, false],
    [{ type: 'seeded_llm_requesting', seed_message_id: 'seed', attempt: 1 }, true],
    [{ type: 'provisioning', prompt: 'hello' }, true],
    [{ type: 'creation_failed', message: 'boom', prompt: 'hello' }, false],
  ];

  it.each(cases)('%o -> %s', (state, expected) => {
    expect(canCancelConversationState(state)).toBe(expected);
  });
});

describe('canChangeModelInState (task 02713)', () => {
  // One representative value per ConversationState variant. `cases`
  // is typed so adding a union member without classifying it here is
  // a tsc error (mirrors the Rust exhaustiveness guard).
  const cases: ReadonlyArray<readonly [ConversationState, boolean]> = [
    [{ type: 'idle' }, true],
    [{ type: 'error', message: 'overloaded', error_kind: 'server_overloaded' }, true],
    [{ type: 'awaiting_llm' }, false],
    [{ type: 'llm_requesting', attempt: 1 }, false],
    [{ type: 'tool_executing', current_tool: { id: 't', name: 'bash', input: {} }, remaining_tools: [] }, false],
    [{ type: 'awaiting_sub_agents', pending: [], completed_results: [] }, false],
    [{ type: 'awaiting_continuation', attempt: 1 }, false],
    [{ type: 'cancelling' }, false],
    [{ type: 'cancelling_tool', tool_use_id: 't', skipped_tools: [] }, false],
    [{ type: 'cancelling_sub_agents', pending: [] }, false],
    [{ type: 'awaiting_task_approval', title: 't', priority: 'p1', plan: 'p' }, false],
    [{ type: 'awaiting_user_response', questions: [] }, false],
    [{ type: 'context_exhausted', summary: 's' }, false],
    [{ type: 'awaiting_recovery', message: 'm', recovery_kind: 'credential', resume: { type: 'conversation_turn' } }, false],
    [{ type: 'provisioning', prompt: 'hello' }, false],
    [{ type: 'creation_failed', message: 'boom', prompt: 'hello' }, false],
    [{ type: 'terminal' }, false],
  ];

  it.each(cases)('%o -> %s', (state, expected) => {
    expect(canChangeModelInState(state)).toBe(expected);
  });
});


describe('directory-first resolution query encoding', () => {
  beforeEach(() => vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: true, json: async () => ({ skills: [], items: [] }) })));
  afterEach(() => vi.unstubAllGlobals());

  it('encodes direct resolution for skills and files without reservation fields', async () => {
    await api.listProjectSkills('/repo', { kind: 'direct' });
    await api.searchProjectFiles('/repo', 'src', 20, { kind: 'direct' });

    const urls = vi.mocked(fetch).mock.calls.map(([url]) => new URL(String(url), 'http://phoenix.test'));
    for (const url of urls) {
      expect(url.searchParams.get('kind')).toBe('direct');
      expect(url.searchParams.get('cwd')).toBe('/repo');
      expect(url.searchParams.has('reservation_id')).toBe(false);
      expect(url.searchParams.has('repo_root')).toBe(false);
      expect(url.searchParams.has('exact_checkout_oid')).toBe(false);
      expect(url.searchParams.has('logical_base')).toBe(false);
      expect(url.searchParams.has('freshness')).toBe(false);
    }
  });
});

describe('conversation-view response transport', () => {
  afterEach(() => vi.unstubAllGlobals());
  const open = 'a74e65c7-3bd0-43d5-87ed-1e2b3cfb7200';
  const trace = '1234567890abcdef1234567890abcdef';
  it.each(['ordinary', 'global', 'alias'] as const)('threads finite %s response correlation without changing data', async kind => {
    const payload = { synthetic: 'private transcript body', latest_opening: { status: 'none' } };
    const response = new Response(JSON.stringify(payload), { headers: { traceparent: `00-${trace}-1234567890abcdef-01`, 'content-length': '42' } });
    const send = vi.fn().mockResolvedValue(response);
    vi.stubGlobal('fetch', send);
    const observer = vi.fn();
    const options = { message_limit: 100, open_id: open, onTelemetry: observer };
    const result = kind === 'ordinary' ? await api.getProductConversationHistorySnapshot('product', options)
      : kind === 'global' ? await api.getCoordinatorHistory('root', options)
        : await api.getProductConversationSnapshot('product', options);
    expect(result).toEqual(payload);
    expect(send.mock.calls[0]![0]).toContain(`open_id=${open}`);
    expect(observer).toHaveBeenCalledExactlyOnceWith({ trace_id: trace, size_bucket: '0-10k' });
    expect(JSON.stringify(observer.mock.calls)).not.toContain('private transcript body');
  });
  it('observes finite error metadata before throwing and contains observer failure', async () => {
    const response = new Response('private failure', { status: 404, headers: { traceparent: `00-${trace}-1234567890abcdef-01` } });
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(response));
    const observer = vi.fn();
    await expect(api.getCoordinatorHistory('root', { open_id: open, onTelemetry: observer })).rejects.toMatchObject({ status: 404 });
    expect(observer).toHaveBeenCalledExactlyOnceWith({ trace_id: trace, size_bucket: 'unknown' });
    expect(response.bodyUsed).toBe(false);
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response(JSON.stringify({ latest_opening: { status: 'none' } }))));
    const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
    await expect(api.getProductConversationSnapshot('product', { onTelemetry: () => { throw new Error('private observer'); } })).resolves.toEqual({ latest_opening: { status: 'none' } });
    expect(JSON.stringify(debug.mock.calls)).not.toContain('private observer');
    debug.mockRestore();
  });
  it.each(['ordinary', 'global'] as const)('uses request-only correlation for a %s fresh-tail recovery without initial-open attribution', async route => {
    const send = vi.fn().mockResolvedValue(new Response(JSON.stringify({latest_opening: {status: 'none'}})));
    vi.stubGlobal('fetch', send);
    const observed = vi.fn();
    await (route === 'global' ? api.getCoordinatorHistory : api.getProductConversationHistorySnapshot)('root', {request_id: open, onTelemetry: observed});
    const url = new URL(send.mock.calls[0]![0] as string, 'http://localhost');
    expect(url.searchParams.get('request_id')).toBe(open);
    expect(url.searchParams.has('open_id')).toBe(false);
    expect(url.searchParams.has('before')).toBe(false);
    expect(observed).toHaveBeenCalledTimes(1);
  });
  it('forwards an explicitly owned Global older-page request ID without claiming an initial-open server span', async () => {
    const send = vi.fn().mockResolvedValue(new Response(JSON.stringify({ latest_opening: { status: 'none' } })));
    vi.stubGlobal('fetch', send);
    await api.getCoordinatorHistory('root', { before: 'opaque-cursor', open_id: open, onTelemetry: vi.fn() });
    const url = new URL(send.mock.calls[0]![0] as string, 'http://localhost');
    expect(url.searchParams.get('before')).toBe('opaque-cursor');
    expect(url.searchParams.get('open_id')).toBe(open);
  });
});


describe('explicit handoff review sources', () => {
  afterEach(() => vi.unstubAllGlobals());
  it('threads summary, manual, and candidate sources without inferring authority from text', async () => {
    const fetch = vi.fn().mockResolvedValue({ ok: true, json: async () => ({}) });
    vi.stubGlobal('fetch', fetch);
    for (const source of [{ kind: 'manual' as const }, { kind: 'summary' as const, message_id: 'actual-message' }, { kind: 'candidate' as const, candidate_id: 'reviewed-candidate' }]) {
      await api.reviewHandoff('parent', { handoff: 'Same literal bytes', source, shorten: true });
      expect(JSON.parse(fetch.mock.calls.at(-1)![1].body)).toEqual({ handoff: 'Same literal bytes', source, shorten: true });
      await api.continueConversation('parent', { handoff: 'Same literal bytes', source, message_id: 'opening' });
      expect(JSON.parse(fetch.mock.calls.at(-1)![1].body)).toEqual({ handoff: 'Same literal bytes', source, message_id: 'opening' });
    }
  });
  it('retains typed capacity diagnostics on a 409 review conflict', async () => {
    const detail = { error: 'Too large', error_type: 'continuation_capacity_conflict', capacity: { status: { kind: 'required_overhead' } } };
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue({ ok: false, status: 409, json: async () => detail }));
    await expect(api.reviewHandoff('parent', { handoff: 'Draft', source: { kind: 'manual' } })).rejects.toMatchObject({ detail });
  });
});
