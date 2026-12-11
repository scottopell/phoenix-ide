import { bashLaunchOutcomes, bashLaunchReleaseUnknown } from './testFixtures/bashLaunchOutcomes';
import { BashErrorResponseSchema, BashResponseSchema } from './sseSchemas';
/**
 * SSE wire-format validation tests (task 02674).
 *
 * Exercises `parseEvent` end-to-end: a MessageEvent-shaped input is fed through
 * each schema and we verify that:
 *  - well-formed payloads produce an `ok: true` result with an inferred type
 *    that matches the schema
 *  - malformed payloads (missing required field, wrong type) are rejected,
 *    no reducer action is dispatched, and the sse_error channel receives a
 *    structured violation in prod mode
 *
 * Dev-mode (`import.meta.env.DEV === true`) is the default when vitest runs;
 * each test that exercises the failure path stubs it back to `false` so the
 * "throw on violation" branch doesn't nuke the vitest worker.
 */
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import type { Dispatch } from 'react';
import { parseEvent } from './hooks/useConnection';
import type { SSEAction } from './conversation/atom';
import type { MessageType } from './generated/MessageType';
import { InputOriginSchema, MESSAGE_TYPE_OPTIONS, ProductConversationsSnapshotSchema, QueuedSteeringMessageSchema } from './sseSchemas';
import {
  SseInitDataSchema,
  SseSubAgentActivityDataSchema,
  SseMessageDataSchema,
  SseMessageUpdatedDataSchema,
  SseStateChangeDataSchema,
  SseTokenDataSchema,
  SseLlmFirstByteDataSchema,
  SseLlmAttemptDataSchema,
  SseConversationUpdateDataSchema,
  SseAgentDoneDataSchema,
  SseConversationBecameTerminalDataSchema,
  SseErrorDataSchema,
  ChainQaAnswerResetSchema,
  ChainQaTokenSchema,
  ChainQaCompletedSchema,
  ChainQaFailedSchema,
} from './sseSchemas';
import * as v from 'valibot';

describe('BashErrorResponseSchema', () => {
  it('accepts launch-release-unknown with its retained handle', () => {
    expect(v.safeParse(BashErrorResponseSchema, bashLaunchReleaseUnknown).success).toBe(true);
  });
});

function makeEvent(data: unknown): Event {
  // parseEvent casts Event -> MessageEvent and reads `.data`. happy-dom ships
  // a MessageEvent constructor, but we don't need the real one — a plain
  // object-with-a-data-property is equivalent for the code path we care
  // about, and avoids coupling tests to the DOM type.
  const payload = typeof data === 'string' ? data : JSON.stringify(data);
  return { data: payload } as unknown as Event;
}

function mockDispatch(): { dispatch: Dispatch<SSEAction>; actions: SSEAction[] } {
  const actions: SSEAction[] = [];
  const dispatch: Dispatch<SSEAction> = (action) => {
    actions.push(action);
  };
  return { dispatch, actions };
}

/** Run a schema-violation test without triggering the dev-mode throw. */
function inProdMode<T>(fn: () => T): T {
  // DEV is a readonly property on import.meta.env at the type level but a
  // plain mutable field in the vitest runtime; cast once through the
  // mutable-record type so we can flip it for this block.
  const env = import.meta.env as unknown as Record<string, unknown>;
  const original = env['DEV'];
  env['DEV'] = false;
  try {
    return fn();
  } finally {
    env['DEV'] = original;
  }
}

describe('parseEvent', () => {
  let consoleErrorSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
  });

  afterEach(() => {
    consoleErrorSpy.mockRestore();
  });

  describe('JSON parse failures', () => {
    it('dispatches ParseError in prod for non-JSON input', () => {
      const { dispatch, actions } = mockDispatch();
      inProdMode(() => {
        const res = parseEvent(
          SseMessageDataSchema,
          makeEvent('{not: json'),
          'message',
          dispatch,
        );
        expect(res.ok).toBe(false);
      });
      expect(actions).toHaveLength(1);
      expect(actions[0]).toEqual({
        type: 'sse_error',
        error: { type: 'ParseError', raw: '{not: json' },
      });
    });

    it('throws in dev for non-JSON input (loud contract drift)', () => {
      const { dispatch } = mockDispatch();
      expect(() =>
        parseEvent(SseMessageDataSchema, makeEvent('{bad'), 'message', dispatch),
      ).toThrow(/malformed JSON/);
    });
  });

  describe('init schema', () => {
    // Fields the Rust side always sets (presentation_mode,
    // context_window_size, project_name, and transcript_coverage) are
    // required here too. The generated TS type in
    // `./generated/sse` is the source of truth; the schema
    // `satisfies v.GenericSchema<unknown, WireInitData>` would fail to
    // compile if these were still marked optional.
    const validInit = {
      sequence_id: 0,
      transcript_generation: 1,
        transcript_coverage: 'complete',
      conversation: { id: 'conv-1' },
      messages: [],
      steering_messages: [],
      agent_working: false,
      last_sequence_id: 0,
      stream_incarnation: 'test-stream',
      presentation_mode: 'idle',
      context_window_size: 0,
      project_name: null,
      pending_anchor_sequence_id: 0,
      opening: null, pending_events: [],
      pending_truncated: false,
    };

    it('accepts a minimal valid init payload', () => {
      const { dispatch, actions } = mockDispatch();
      const res = parseEvent(
        SseInitDataSchema,
        makeEvent(validInit),
        'init',
        dispatch,
      );
      expect(res.ok).toBe(true);
      if (res.ok) {
        expect(res.data.conversation.id).toBe('conv-1');
        expect(res.data.last_sequence_id).toBe(0);
        expect(res.data.sequence_id).toBe(0);
      }
      expect(actions).toHaveLength(0);
    });

    it('decodes the sub-agent activity snapshot, defaulting to none when absent', () => {
      const { dispatch } = mockDispatch();
      const absent = parseEvent(SseInitDataSchema, makeEvent(validInit), 'init', dispatch);
      expect(absent.ok && absent.data.sub_agent_activity).toEqual([]);
      const activity = {
        agent_id: 'run-1', child_id: 'child-1', state: 'tool_executing', tool: 'bash',
        state_updated_at: '2026-06-01T12:00:00Z',
        retry: { attempt: 2, max_attempts: 3, reason: 'server_error', retry_at: '2026-06-01T12:00:03Z' },
        reconnect: { deadline_at: '2026-06-01T12:10:00Z' },
      };
      const present = parseEvent(SseInitDataSchema, makeEvent({ ...validInit, sub_agent_activity: [activity] }), 'init', dispatch);
      expect(present.ok && present.data.sub_agent_activity).toEqual([activity]);
    });

    it('rejects a sub_agent_activity event with an unknown retry reason', () => {
      inProdMode(() => {
        const { dispatch } = mockDispatch();
        const res = parseEvent(
          SseSubAgentActivityDataSchema,
          makeEvent({
            sequence_id: 4,
            activity: {
              agent_id: 'run-1', child_id: 'child-1', state: 'llm_requesting', tool: null,
              state_updated_at: '2026-06-01T12:00:00Z',
              retry: { attempt: 2, max_attempts: 3, reason: 'cosmic_rays', retry_at: '2026-06-01T12:00:03Z' },
              reconnect: null,
            },
          }),
          'sub_agent_activity',
          dispatch,
        );
        expect(res.ok).toBe(false);
      });
    });

    it('rejects a sub_agent_activity whose state is not a state kind', () => {
      inProdMode(() => {
        for (const state of [{ type: 'llm_requesting' }, 'awaiting_llm']) {
          const { dispatch } = mockDispatch();
          const res = parseEvent(
            SseSubAgentActivityDataSchema,
            makeEvent({
              sequence_id: 4,
              activity: {
                agent_id: 'run-1', child_id: 'child-1', state, tool: null,
                state_updated_at: '2026-06-01T12:00:00Z', retry: null, reconnect: null,
              },
            }),
            'sub_agent_activity',
            dispatch,
          );
          expect(res.ok).toBe(false);
        }
      });
    });

    it('tolerates extra top-level wire fields (forward compat)', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseInitDataSchema,
        makeEvent({
          ...validInit,
          conversation: { id: 'conv-1', next_gen_field: 'hello' },
          some_new_server_feature: 123,
        }),
        'init',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects init with missing last_sequence_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseInitDataSchema,
          makeEvent({
            sequence_id: 0,
            transcript_generation: 1,
            conversation: { id: 'conv-1' },
            messages: [],
            agent_working: false,
            // last_sequence_id missing
          }),
          'init',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
        expect(actions[0]!.type).toBe('sse_error');
      });
    });

    it('rejects init with missing sequence_id (task 02675 contract)', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseInitDataSchema,
          makeEvent({
            // sequence_id missing — task 02675 requires every event to carry one
            conversation: { id: 'conv-1' },
            messages: [],
            agent_working: false,
            last_sequence_id: 0,
          }),
          'init',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects init with non-number last_sequence_id (the sequence-id corruption case)', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseInitDataSchema,
          makeEvent({
            sequence_id: 0,
            transcript_generation: 1,
            conversation: { id: 'conv-1' },
            messages: [],
            agent_working: false,
            last_sequence_id: '101', // string, the bug the task calls out
          }),
          'init',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  it('retains both accepted-opening authority and event presentation in one live message', () => {
    const {dispatch} = mockDispatch();
    const presentation = {status: 'unavailable', event_id: 'event-merge', reason: 'redacted'};
    const payload = {sequence_id: 5, opening: {status: 'none'}, message: {
      message_id: 'event-message', sequence_id: 5, conversation_id: 'conv-1', message_type: 'user',
      content: {text: 'event'}, origin: {kind: 'subscription_event', event_id: 'event-merge'}, created_at: '2024-01-01T00:00:00Z',
      event_presentation: presentation,
    }};
    const parsed = parseEvent(SseMessageDataSchema, makeEvent(payload), 'message', dispatch);
    expect(parsed.ok).toBe(true);
    if (parsed.ok) {
      expect(parsed.data.opening).toEqual({status: 'none'});
      expect(parsed.data.message.event_presentation).toEqual(presentation);
    }
  });

  describe('message schema', () => {
    const goodMsg = {
      event_presentation: null,
      message_id: 'msg-1',
      sequence_id: 5,
      conversation_id: 'conv-1',
      message_type: 'agent',
      content: { text: 'hello' },
      origin: { kind: 'unknown_historical' },
      created_at: '2024-01-01T00:00:00Z',
    };

    it('accepts a valid message payload', () => {
      const { dispatch, actions } = mockDispatch();
      const res = parseEvent(
        SseMessageDataSchema,
        makeEvent({ opening: null, sequence_id: 5, message: goodMsg }),
        'message',
        dispatch,
      );
      expect(res.ok).toBe(true);
      expect(actions).toHaveLength(0);
    });

    it('requires origin even for historical messages rather than assuming user input', () => {
      const { origin: _origin, ...withoutOrigin } = goodMsg;
      expect(_origin).toEqual({ kind: 'unknown_historical' });
      inProdMode(() => {
        const { dispatch } = mockDispatch();
        expect(parseEvent(SseMessageDataSchema, makeEvent({ opening: null, sequence_id: 5, message: withoutOrigin }), 'message', dispatch).ok).toBe(false);
      });
    });

    it('validates both internal source identities', () => {
      const source = { kind: 'internal_conversation', source_call: null, product_conversation_id: 'product-1', transcript_id: 'row-1' };
      expect(v.parse(InputOriginSchema, source)).toEqual(source);
      expect(v.safeParse(InputOriginSchema, { kind: 'internal_conversation', source_call: null, product_conversation_id: 'product-1' }).success).toBe(false);
      expect(v.safeParse(InputOriginSchema, { kind: 'human' }).success).toBe(false);
    });

    it('validates remote provenance without weakening required source fields', () => {
      const remoteOrigins = [
        { kind: 'remote_api', instance_id: 'peer-1' },
        {
          kind: 'remote_conversation', instance_id: 'peer-1', product_conversation_id: 'product-1',
          transcript_id: 'row-1', source_call: { message_id: 'message-1', tool_use_id: 'call-1' },
        },
        {
          kind: 'remote_coordinator', instance_id: 'peer-2', product_conversation_id: 'coordinator-product',
          transcript_id: 'coordinator-row', source_call: null,
        },
      ];
      for (const origin of remoteOrigins) {
        expect(v.parse(InputOriginSchema, origin)).toEqual(origin);
        const { dispatch } = mockDispatch();
        expect(parseEvent(
          SseMessageDataSchema,
          makeEvent({ opening: null, sequence_id: 5, message: { ...goodMsg, origin } }),
          'message',
          dispatch,
        ).ok).toBe(true);
      }
      expect(v.safeParse(InputOriginSchema, { kind: 'remote_api' }).success).toBe(false);
      expect(v.safeParse(InputOriginSchema, {
        kind: 'remote_conversation', instance_id: 'peer-1',
        product_conversation_id: 'product-1', transcript_id: 'row-1',
      }).success).toBe(false);
    });

    it('rejects a message whose sequence_id arrives as a string', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseMessageDataSchema,
          makeEvent({
            opening: null, sequence_id: 5,
            message: { ...goodMsg, sequence_id: '5' },
          }),
          'message',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
        expect(actions[0]!.type).toBe('sse_error');
      });
    });

    it('rejects a message envelope missing the top-level sequence_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseMessageDataSchema,
          makeEvent({ message: goodMsg }), // envelope sequence_id missing
          'message',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects a message with an unknown message_type', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseMessageDataSchema,
          makeEvent({
            opening: null, sequence_id: 5,
            message: { ...goodMsg, message_type: 'wizard' },
          }),
          'message',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects a message missing required message_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const rest: Record<string, unknown> = { ...goodMsg };
        delete rest['message_id'];
        const res = parseEvent(
          SseMessageDataSchema,
          makeEvent({ opening: null, sequence_id: 5, message: rest }),
          'message',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  it('requires provenance on authoritative queued steering projections', () => {
    const queued = { message_id: 'steer-1', text: 'hello', images: [], files: [], origin: {
      kind: 'internal_conversation', source_call: null, product_conversation_id: 'product-1', transcript_id: 'row-1',
    } };
    expect(v.parse(QueuedSteeringMessageSchema, queued).origin).toEqual(queued.origin);
    const { origin: _origin, ...withoutOrigin } = queued;
    expect(_origin.kind).toBe('internal_conversation');
    expect(v.safeParse(QueuedSteeringMessageSchema, withoutOrigin).success).toBe(false);
    const remoteQueued = {
      ...queued,
      origin: {
        kind: 'remote_coordinator', instance_id: 'peer-1', product_conversation_id: 'product-2',
        transcript_id: 'row-2', source_call: null,
      },
    };
    expect(v.parse(QueuedSteeringMessageSchema, remoteQueued).origin).toEqual(remoteQueued.origin);
  });

  describe('message_updated schema', () => {
    it('accepts display_data-only update with null content', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseMessageUpdatedDataSchema,
        makeEvent({
          opening: null, sequence_id: 7,
          message_id: 'msg-1',
          transcript_generation: 3,
          display_data: { type: 'subagent_summary' },
          content: null,
        }),
        'message_updated',
        dispatch,
      );
      expect(res.ok).toBe(true);
      if (res.ok) expect(res.data.transcript_generation).toBe(3);
    });

    it('accepts update with duration_ms present', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseMessageUpdatedDataSchema,
        makeEvent({
          opening: null, sequence_id: 8,
          message_id: 'msg-tool',
          transcript_generation: 4,
          display_data: null,
          content: null,
          duration_ms: 1234,
        }),
        'message_updated',
        dispatch,
      );
      expect(res.ok).toBe(true);
      if (res.ok) expect(res.data.duration_ms).toBe(1234);
    });

    it('accepts update with duration_ms absent (non-tool paths)', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseMessageUpdatedDataSchema,
        makeEvent({
          opening: null, sequence_id: 9,
          message_id: 'msg-subagent',
          transcript_generation: 5,
          display_data: { type: 'subagent_summary' },
          content: null,
        }),
        'message_updated',
        dispatch,
      );
      expect(res.ok).toBe(true);
      if (res.ok) expect(res.data.duration_ms).toBeUndefined();
    });

    it('rejects update missing message_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseMessageUpdatedDataSchema,
          makeEvent({ sequence_id: 7, transcript_generation: 1, display_data: { type: 'x' } }),
          'message_updated',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects update missing sequence_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseMessageUpdatedDataSchema,
          makeEvent({ message_id: 'msg-1', transcript_generation: 1, display_data: { type: 'x' } }),
          'message_updated',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects update missing transcript_generation', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseMessageUpdatedDataSchema,
          makeEvent({ opening: null, sequence_id: 7, message_id: 'msg-1', display_data: { type: 'x' } }),
          'message_updated',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  describe('state_change schema', () => {
    it('accepts any opaque state payload (parseConversationState handles the union)', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseStateChangeDataSchema,
        makeEvent({
          sequence_id: 12,
          state: { type: 'awaiting_llm' },
          presentation_mode: 'working',
          state_updated_at: '2026-05-28T00:00:00.000Z',
        }),
        'state_change',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('accepts the typed prompt-rejection recovery policy', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseStateChangeDataSchema,
        makeEvent({
          sequence_id: 13,
          state: {
            type: 'error',
            message: 'invalid_prompt: rejected',
            error_kind: 'prompt_rejected',
          },
          presentation_mode: 'error',
          state_updated_at: '2026-08-21T00:00:00.000Z',
          error: {
            kind: 'prompt_rejected',
            can_auto_retry: false,
            can_user_resume: true,
          },
        }),
        'state_change',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects state_change missing the state envelope key', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseStateChangeDataSchema,
          makeEvent({ sequence_id: 12, presentation_mode: 'working' }),
          'state_change',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects state_change missing sequence_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseStateChangeDataSchema,
          makeEvent({ state: { type: 'awaiting_llm' } }),
          'state_change',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  describe('llm_first_byte schema', () => {
    it('accepts a valid llm_first_byte payload', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseLlmFirstByteDataSchema,
        makeEvent({ sequence_id: 7, request_id: 'req-abc' }),
        'llm_first_byte',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects llm_first_byte missing request_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseLlmFirstByteDataSchema,
          makeEvent({ sequence_id: 7 }),
          'llm_first_byte',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  describe('llm_attempt schema', () => {
    it('accepts a valid llm_attempt payload with resets_at', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseLlmAttemptDataSchema,
        makeEvent({
          sequence_id: 9,
          attempt: 2,
          max_attempts: 3,
          reason: 'rate_limit',
          backing_off_ms: 1500,
          resets_at: '2026-05-28T00:00:00.000Z',
        }),
        'llm_attempt',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('accepts the generated server_overloaded reason', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseLlmAttemptDataSchema,
        makeEvent({
          sequence_id: 10,
          attempt: 2,
          max_attempts: 5,
          reason: 'server_overloaded',
          backing_off_ms: 2000,
        }),
        'llm_attempt',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('accepts a valid llm_attempt payload omitting optional resets_at', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseLlmAttemptDataSchema,
        makeEvent({
          sequence_id: 9,
          attempt: 1,
          max_attempts: 3,
          reason: 'network',
          backing_off_ms: 500,
        }),
        'llm_attempt',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects llm_attempt with an unknown reason (picklist drift guard)', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseLlmAttemptDataSchema,
          makeEvent({
            sequence_id: 9,
            attempt: 1,
            max_attempts: 3,
            reason: 'quota_exceeded',
            backing_off_ms: 500,
          }),
          'llm_attempt',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  describe('token schema', () => {
    it('accepts a valid token payload', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseTokenDataSchema,
        makeEvent({ sequence_id: 3, text: 'Hello', request_id: 'req-1' }),
        'token',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects a token whose text is not a string (was previously silently dropped)', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseTokenDataSchema,
          makeEvent({ sequence_id: 3, text: 42 }),
          'token',
          dispatch,
        );
        expect(res.ok).toBe(false);
        // Contrast with the old code path: this no longer silently returns.
        expect(actions).toHaveLength(1);
        expect(actions[0]!.type).toBe('sse_error');
      });
    });

    it('rejects a token missing sequence_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseTokenDataSchema,
          makeEvent({ text: 'hello' }),
          'token',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  describe('conversation_update schema', () => {
    it('accepts a partial conversation object', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseConversationUpdateDataSchema,
        makeEvent({ sequence_id: 9, conversation: { branch_name: 'task-123' } }),
        'conversation_update',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects a conversation_update where conversation is not an object', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseConversationUpdateDataSchema,
          makeEvent({ sequence_id: 9, conversation: 'scalar' }),
          'conversation_update',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });

  describe('agent_done / conversation_became_terminal schemas', () => {
    it('accepts envelope with sequence_id for agent_done', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseAgentDoneDataSchema,
        makeEvent({ sequence_id: 15 }),
        'agent_done',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects agent_done missing sequence_id', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseAgentDoneDataSchema,
          makeEvent({}),
          'agent_done',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('accepts envelope with sequence_id for conversation_became_terminal', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseConversationBecameTerminalDataSchema,
        makeEvent({ sequence_id: 42 }),
        'conversation_became_terminal',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('tolerates extra fields (forward compat)', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseConversationBecameTerminalDataSchema,
        makeEvent({ sequence_id: 42, future_field: 'ok' }),
        'conversation_became_terminal',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });
  });

  describe('error schema', () => {
    // Task 02677 tightened this schema: the Rust `SseWireEvent::Error`
    // variant always emits `sequence_id`, `message`, and `error` — see
    // `src/api/wire.rs`. The generated TS type requires all three, and
    // the schema's `satisfies` annotation enforces alignment.
    it('accepts a backend error payload with all required fields', () => {
      const { dispatch } = mockDispatch();
      const res = parseEvent(
        SseErrorDataSchema,
        makeEvent({
          opening: null, sequence_id: 8,
          message: 'rate limited',
          error: { title: 'Rate limited', detail: 'retry', kind: 'retryable' },
        }),
        'error',
        dispatch,
      );
      expect(res.ok).toBe(true);
    });

    it('rejects a backend error payload without sequence_id', () => {
      // Contract check: errors now carry sequence_id like every other event
      // (task 02675 + 02677). Drops to sse_error in prod.
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseErrorDataSchema,
          makeEvent({ message: 'rate limited', error: {} }),
          'error',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });

    it('rejects an error payload missing message', () => {
      inProdMode(() => {
        const { dispatch, actions } = mockDispatch();
        const res = parseEvent(
          SseErrorDataSchema,
          makeEvent({ error: { kind: 'retryable' } }),
          'error',
          dispatch,
        );
        expect(res.ok).toBe(false);
        expect(actions).toHaveLength(1);
      });
    });
  });
});

describe('message_type picklist tripwire', () => {
  // 02677's `satisfies v.GenericSchema<unknown, WireMessageData>` catches a
  // schema that is narrower than the generated wire type at compile time, but
  // not a hand-authored picklist whose narrowness is the intent. If a new
  // `MessageType` variant lands on the Rust side and the picklist in
  // sseSchemas.ts isn't updated, the only symptom is a runtime parse
  // violation the first time a conversation carrying the new type reaches a
  // client.
  //
  // This test closes that gap by asserting the exported
  // `MESSAGE_TYPE_OPTIONS` list matches the generated `MessageType` union
  // exactly. The direction works because a type-level object keyed by
  // `MessageType` forces TSC to enumerate every variant: if a new variant is
  // added to the generated type, the `expected` map will fail to compile
  // until it's added here too. Conversely, if `MESSAGE_TYPE_OPTIONS` grows
  // extras that aren't in `MessageType`, the runtime comparison fails.

  it('MESSAGE_TYPE_OPTIONS matches the generated MessageType union', () => {
    // Compile-time exhaustiveness: this mapping must list every variant of
    // `MessageType`. Adding a new variant to the generated union without
    // extending this map is a TypeScript error here.
    const expected: Record<MessageType, true> = {
      user: true,
      agent: true,
      tool: true,
      system: true,
      skill: true,
      error: true,
      continuation: true,
    };

    const expectedSet = new Set(Object.keys(expected));
    const actualSet = new Set<string>(MESSAGE_TYPE_OPTIONS);

    expect(actualSet).toEqual(expectedSet);
  });
});

// ---------------------------------------------------------------------------
// Phoenix Chains v1: chain Q&A SSE schemas (REQ-CHN-004 / 005).
//
// These exercise the runtime validators added in Phase 4 — distinct from
// the conversation-scoped events because chain broadcasters carry a
// per-question demux discriminator (`chain_qa_id`) instead of the
// per-conversation `sequence_id`.
// ---------------------------------------------------------------------------

describe('chain Q&A SSE schemas', () => {
  it('requires a question id for an answer reset', () => {
    expect(v.safeParse(ChainQaAnswerResetSchema, { chain_qa_id: 'qa-1' }).success).toBe(true);
    expect(v.safeParse(ChainQaAnswerResetSchema, {}).success).toBe(false);
  });
  it('accepts a well-formed chain_qa_token payload', () => {
    const result = v.safeParse(ChainQaTokenSchema, {
      chain_qa_id: 'qa-1',
      delta: 'hello',
    });
    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.output.chain_qa_id).toBe('qa-1');
      expect(result.output.delta).toBe('hello');
    }
  });

  it('rejects chain_qa_token missing chain_qa_id', () => {
    const result = v.safeParse(ChainQaTokenSchema, { delta: 'hello' });
    expect(result.success).toBe(false);
  });

  it('accepts a well-formed chain_qa_completed payload', () => {
    const result = v.safeParse(ChainQaCompletedSchema, {
      chain_qa_id: 'qa-2',
      full_answer: 'the answer',
    });
    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.output.full_answer).toBe('the answer');
    }
  });

  it('accepts chain_qa_failed with null partial_answer', () => {
    const result = v.safeParse(ChainQaFailedSchema, {
      chain_qa_id: 'qa-3',
      error: 'boom',
      partial_answer: null,
    });
    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.output.partial_answer).toBeNull();
    }
  });

  it('accepts chain_qa_failed with a string partial_answer', () => {
    const result = v.safeParse(ChainQaFailedSchema, {
      chain_qa_id: 'qa-4',
      error: 'oops',
      partial_answer: 'partial',
    });
    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.output.partial_answer).toBe('partial');
    }
  });

  it('rejects chain_qa_failed without partial_answer key', () => {
    // partial_answer is `Option<String>` Rust-side which serializes as
    // `null` when None (the wire is explicit, not absent). The schema
    // requires the key to be present so a missing key surfaces as a
    // validation error rather than silently coercing to null.
    const result = v.safeParse(ChainQaFailedSchema, {
      chain_qa_id: 'qa-5',
      error: 'no partial key',
    });
    expect(result.success).toBe(false);
  });
});

it.each(bashLaunchOutcomes)('validates no-handle launch outcome $status / $launch_error', (response) => {
  expect(v.parse(BashResponseSchema, response)).toEqual(response);
  expect(response).not.toHaveProperty('handle');
  expect(response).not.toHaveProperty('pid');
  const missingCaptureFact: Record<string, unknown> = { ...response };
  delete missingCaptureFact['output_complete'];
  expect(v.safeParse(BashResponseSchema, missingCaptureFact).success).toBe(false);
  for (const descendants of ['verified', 'absent', 'running', 'Unverified', '', null]) {
    expect(v.safeParse(BashResponseSchema, { ...response, descendants }).success).toBe(false);
  }
});


describe('capacity classification wire values', () => {
  it.each(['context_capacity_conflict', 'planned_context_pressure'])('accepts the classified %s failure', (kind) => {
    expect(v.safeParse(SseStateChangeDataSchema, { sequence_id: 1, state: { type: 'recoverable_continuation_failure', message: 'Capacity stopped', error_kind: kind, operation_id: 'op', attempt: 1 }, presentation_mode: 'error', state_updated_at: '2026-10-25T00:00:00Z', error: { kind, can_auto_retry: false, can_user_resume: false } }).success).toBe(true);
  });
});

describe('question_resolution on the wire', () => {
  const event = (question_resolution: unknown) => ({
    opening: null, sequence_id: 1,
    message: {
      message_id: 'm', conversation_id: 'c', sequence_id: 1, message_type: 'user', origin: { kind: 'user_api' }, event_presentation: null,
      question_resolution, content: { text: 'yes' }, display_data: null, usage_data: null, created_at: '2026-11-29T08:53:20.123Z',
    },
  });

  it.each([null, { ask_message_id: 'a', outcome: 'answered' }, { ask_message_id: 'a', outcome: 'dismissed' }])('accepts %j', (value) => {
    expect(v.parse(SseMessageDataSchema, event(value)).message.question_resolution).toEqual(value);
  });

  it.each([{ ask_message_id: 'a', outcome: 'pending' }, { outcome: 'answered' }, { ask_message_id: 1, outcome: 'answered' }, 'answered'])('rejects %j', (value) => {
    expect(v.safeParse(SseMessageDataSchema, event(value)).success).toBe(false);
  });
});

describe('product_conversations_snapshot', () => {
  const snapshot = (overrides: Record<string, unknown> = {}) => ({
    sequence_id: 3,
    list: {
      product_conversations: [{ product_conversation_id: 'p1' }],
      coordinator: { product_conversation_id: 'c1', read_state: { state: 'unread', reason: 'new_activity' } },
      history_count: 2,
      ...overrides,
    },
  });

  it('accepts the list with its sequence', () => {
    const parsed = v.parse(ProductConversationsSnapshotSchema, snapshot());
    expect(parsed.sequence_id).toBe(3);
    expect(parsed.list.history_count).toBe(2);
    expect(v.parse(ProductConversationsSnapshotSchema, snapshot({ coordinator: null })).list.coordinator).toBeNull();
  });

  it.each([
    ['a missing sequence', { list: snapshot().list }],
    ['a string sequence', { ...snapshot(), sequence_id: '3' }],
    ['a non-object row', snapshot({ product_conversations: ['p1'] })],
    ['an unknown read state', snapshot({ coordinator: { product_conversation_id: 'c1', read_state: { state: 'seen' } } })],
    ['a missing history count', { sequence_id: 3, list: { product_conversations: [], coordinator: null } }],
  ])('rejects %s', (_label, value) => {
    expect(v.safeParse(ProductConversationsSnapshotSchema, value).success).toBe(false);
  });
});
