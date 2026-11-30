// Unit tests for buildConversationChapters — the chapter selector that
// classifies which already-built historical render units are skimmable
// "chapters" for the conversation nav strip.
//
// Coverage: prompt inclusion, significant-prose inclusion, short-prose
// exclusion, unitIndex correctness (chapters past non-chapter units keep the
// right index), pending-user handling, and label truncation. unitIndex
// correctness is also checked end-to-end via buildRenderUnits so the chapter
// indices are proven to line up with VirtualTranscript's coordinate space.

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import type { MockInstance } from 'vitest';
import {
  buildConversationChapters,
  chapterKey,
  collectQuestionResolutions,
  isNavigableInput,
  truncateLabel,
} from './conversationChapters';
import { buildRenderUnits, type HistoricalUnit } from './renderUnits';
import { SIGNIFICANCE_THRESHOLD } from '../hooks/useDensity';
import type { ContentBlock, ConversationState, InputOrigin, Message } from '../api';
import type { QueuedMessage } from '../hooks/useMessageQueue';

// A string long enough to clear the significance threshold.
const LONG_PROSE = 'A'.repeat(SIGNIFICANCE_THRESHOLD + 10);
const SHORT_PROSE = 'too short';

// ----- HistoricalUnit factories (operate directly on the selector input) ----

function userUnit(id: string, text: string, seq = 1): HistoricalUnit {
  return {
    kind: 'user',
    key: id,
    message: {
      event_presentation: null,
      message_id: id,
      sequence_id: seq,
      conversation_id: 'c1',
      message_type: 'user',
      content: { text },
      created_at: '',
    },
  };
}

function agentTurnUnit(id: string, blocks: ContentBlock[], seq = 2): HistoricalUnit {
  return {
    kind: 'agent_turn',
    key: id,
    agent: {
      event_presentation: null,
      message_id: id,
      sequence_id: seq,
      conversation_id: 'c1',
      message_type: 'agent',
      content: blocks,
      created_at: '',
    },
    toolResultsByUseId: new Map(),
    isFirstInTurn: true,
  };
}

function skillUnit(id: string): HistoricalUnit {
  return {
    kind: 'skill',
    key: id,
    message: {
      event_presentation: null,
      message_id: id,
      sequence_id: 0,
      conversation_id: 'c1',
      message_type: 'skill',
      content: { text: '' } as Message['content'],
      created_at: '',
    },
  };
}

function systemUnit(id: string): HistoricalUnit {
  return {
    kind: 'system',
    key: id,
    message: {
      event_presentation: null,
      message_id: id,
      sequence_id: 0,
      conversation_id: 'c1',
      message_type: 'system',
      content: { text: 'system notice' } as Message['content'],
      created_at: '',
    },
  };
}

function pendingUserUnit(localId: string, text: string): HistoricalUnit {
  const q: QueuedMessage = {
    localId,
    conversationId: 'conv-1',
    text,
    images: [],
    timestamp: 0,
    status: 'pending',
  };
  return { kind: 'pending_user', key: localId, message: q };
}

describe('truncateLabel', () => {
  it('collapses whitespace to a single line', () => {
    expect(truncateLabel('hello\n  world\t\tfoo')).toBe('hello world foo');
  });

  it('clips long text and appends an ellipsis', () => {
    const out = truncateLabel('x'.repeat(100), 10);
    expect(out.length).toBe(10);
    expect(out.endsWith('…')).toBe(true);
  });

  it('leaves short text untouched', () => {
    expect(truncateLabel('short')).toBe('short');
  });
});

describe('buildConversationChapters', () => {
  it('returns no chapters for empty input', () => {
    expect(buildConversationChapters([])).toEqual([]);
  });

  it('includes every non-empty user prompt as a prompt chapter', () => {
    const units = [userUnit('u1', 'first question', 5), userUnit('u2', 'second', 7)];
    const chapters = buildConversationChapters(units);
    expect(chapters).toEqual([
      { unitIndex: 0, kind: 'prompt', target: { kind: 'persisted', messageId: 'u1', transcriptId: 'c1' }, label: 'first question', sequenceId: 5, origin: { kind: 'unknown_historical' } },
      { unitIndex: 1, kind: 'prompt', target: { kind: 'persisted', messageId: 'u2', transcriptId: 'c1' }, label: 'second', sequenceId: 7, origin: { kind: 'unknown_historical' } },
    ]);
  });

  it('excludes typed watch events without displacing human prompts or transcript indices after reload', () => {
    const human = userUnit('human', 'Conversation event is text I want to discuss');
    if (human.kind === 'user') human.message.origin = { kind: 'user_api' };
    const events = [1, 2, 3].map((n) => {
      const unit = userUnit(`event-${n}`, `Notification ${n}`, n + 1);
      if (unit.kind === 'user') unit.message.origin = { kind: 'subscription_event', event_id: `event-${n}` };
      return unit;
    });
    const reply = agentTurnUnit('reply', [{ type: 'text', text: LONG_PROSE }], 5);
    const next = userUnit('successor:human', 'Next real prompt', 6);
    if (next.kind === 'user') {
      next.message.origin = { kind: 'user_api' };
      next.message.conversation_id = 'successor';
    }
    const units = [human, ...events, reply, next];
    expect(buildConversationChapters(units.slice(0, 4)).map((c) => c.unitIndex)).toEqual([0]);
    expect(buildConversationChapters(units).map((c) => c.unitIndex)).toEqual([0, 4, 5]);
    expect(buildConversationChapters(JSON.parse(JSON.stringify(units)))).toEqual(buildConversationChapters(units));
    expect(units).toHaveLength(6);
    expect(buildConversationChapters(units)[0]?.label).toContain('Conversation event');
  });

  it('skips whitespace-only user prompts', () => {
    const units = [userUnit('u1', '   \n\t  ')];
    expect(buildConversationChapters(units)).toEqual([]);
  });

  it('includes an agent turn whose first text block clears the threshold', () => {
    const units = [
      agentTurnUnit('a1', [{ type: 'text', text: LONG_PROSE }], 9),
    ];
    const chapters = buildConversationChapters(units);
    expect(chapters).toHaveLength(1);
    expect(chapters[0]).toMatchObject({ unitIndex: 0, kind: 'prose', sequenceId: 9 });
  });

  it('excludes an agent turn whose only text is below the threshold', () => {
    const units = [agentTurnUnit('a1', [{ type: 'text', text: SHORT_PROSE }])];
    expect(buildConversationChapters(units)).toEqual([]);
  });

  it('excludes an agent turn with only tool_use blocks (no significant prose)', () => {
    const units = [
      agentTurnUnit('a1', [
        { type: 'tool_use', id: 't1', name: 'bash', input: {} },
      ]),
    ];
    expect(buildConversationChapters(units)).toEqual([]);
  });

  it('picks the first significant text block when a turn has short + long prose', () => {
    const units = [
      agentTurnUnit('a1', [
        { type: 'text', text: SHORT_PROSE },
        { type: 'text', text: LONG_PROSE },
      ]),
    ];
    const chapters = buildConversationChapters(units);
    expect(chapters).toHaveLength(1);
    expect(chapters[0]?.label).toBe(LONG_PROSE);
  });

  it('keeps unitIndex aligned across non-chapter units (skill, system, short prose)', () => {
    // Index: 0 user, 1 skill, 2 system, 3 short-prose agent, 4 long-prose agent,
    //        5 user. Only 0, 4, 5 are chapters; their unitIndex must reflect
    //        their true array position, not their chapter ordinal.
    const units = [
      userUnit('u1', 'q1', 1), // 0 -> chapter
      skillUnit('s1'), // 1 -> not a chapter
      systemUnit('sys1'), // 2 -> not a chapter
      agentTurnUnit('a1', [{ type: 'text', text: SHORT_PROSE }]), // 3 -> not a chapter
      agentTurnUnit('a2', [{ type: 'text', text: LONG_PROSE }], 4), // 4 -> chapter
      userUnit('u2', 'q2', 6), // 5 -> chapter
    ];
    const chapters = buildConversationChapters(units);
    expect(chapters.map((c) => c.unitIndex)).toEqual([0, 4, 5]);
    expect(chapters.map((c) => c.kind)).toEqual(['prompt', 'prose', 'prompt']);
  });

  it('carries channel provenance through persisted and authoritative queued prompts without changing indexes', () => {
    const api = userUnit('api', 'API request', 1);
    if (api.kind !== 'user') throw new Error('expected user');
    api.message.origin = { kind: 'user_api' };
    const slack = userUnit('slack', 'Slack request', 3);
    if (slack.kind !== 'user') throw new Error('expected user');
    slack.message.origin = { kind: 'slack_gateway', request_id: 'req-1' };
    const queued = pendingUserUnit('queued', 'Queued Slack request');
    if (queued.kind !== 'pending_user') throw new Error('expected pending user');
    queued.message.origin = slack.message.origin;
    const chapters = buildConversationChapters([api, agentTurnUnit('reply', [{ type: 'text', text: LONG_PROSE }]), slack, queued]);
    expect(chapters.map(({ unitIndex, sequenceId }) => [unitIndex, sequenceId])).toEqual([[0, 1], [1, 2], [2, 3], [3, undefined]]);
    expect(chapters.map((chapter) => chapter.origin)).toEqual([
      { kind: 'user_api' }, undefined, slack.message.origin, slack.message.origin,
    ]);
  });

  it('includes pending user messages with an undefined sequenceId', () => {
    const units = [pendingUserUnit('local-1', 'queued prompt')];
    const chapters = buildConversationChapters(units);
    expect(chapters).toEqual([
      { unitIndex: 0, kind: 'prompt', target: { kind: 'pending' }, label: 'queued prompt', sequenceId: undefined, origin: { kind: 'user_api' } },
    ]);
  });
});

describe('chapter unitIndex matches buildRenderUnits coordinate space', () => {
  let debugSpy: MockInstance<typeof console.debug>;
  beforeEach(() => {
    debugSpy = vi.spyOn(console, 'debug').mockImplementation(() => {});
  });
  afterEach(() => {
    debugSpy.mockRestore();
  });

  function userMsg(id: string, text: string, seq: number): Message {
    return {
      event_presentation: null,
      message_id: id,
      sequence_id: seq,
      conversation_id: 'c1',
      message_type: 'user',
      content: { text },
      created_at: '',
    };
  }
  function agentMsg(id: string, blocks: ContentBlock[], seq: number): Message {
    return {
      event_presentation: null,
      message_id: id,
      sequence_id: seq,
      conversation_id: 'c1',
      message_type: 'agent',
      content: blocks,
      created_at: '',
    };
  }
  function toolMsg(id: string, toolUseId: string): Message {
    return {
      event_presentation: null,
      message_id: id,
      sequence_id: 0,
      conversation_id: 'c1',
      message_type: 'tool',
      content: { tool_use_id: toolUseId, content: 'ok' },
      created_at: '',
    };
  }

  it('chapter unitIndex indexes into the same historicalUnits VirtualTranscript renders', () => {
    const IDLE: ConversationState = { type: 'idle' };
    // user, agent (long prose + a tool_use), tool-result (folds INTO the agent
    // turn, does NOT add a unit), user. So historicalUnits = [user, agent, user]
    // at indices 0, 1, 2 — the tool message is consumed by the agent turn.
    const messages: Message[] = [
      userMsg('u1', 'first', 1),
      agentMsg('a1', [
        { type: 'text', text: LONG_PROSE },
        { type: 'tool_use', id: 'tu1', name: 'bash', input: {} },
      ], 2),
      toolMsg('t1', 'tu1'),
      userMsg('u2', 'second', 4),
    ];
    const { historicalUnits } = buildRenderUnits({
      messages,
      pendingMessages: [],
      convState: IDLE,
      streamingHandle: null,
    });
    const chapters = buildConversationChapters(historicalUnits);
    expect(chapters.map((c) => c.unitIndex)).toEqual([0, 1, 2]);
    // Each unitIndex resolves to the expected unit kind in the same array.
    for (const c of chapters) {
      const unit = historicalUnits[c.unitIndex];
      expect(unit).toBeDefined();
      if (c.kind === 'prompt') expect(unit?.kind).toBe('user');
      if (c.kind === 'prose') expect(unit?.kind).toBe('agent_turn');
    }
  });
});

describe('continuous history boundaries', () => {
  it('uses the same continuation unit as scrolling, retaining its exact message identity', () => {
    const message: Message = {
      message_id: 'handoff-exact', conversation_id: 'predecessor', sequence_id: 42,
      message_type: 'continuation', content: { summary: 'handoff summary' }, created_at: '', event_presentation: null,
    };
    const chapters = buildConversationChapters([
      userUnit('before', 'Earlier prompt'),
      { kind: 'continuation', key: message.message_id, message },
      userUnit('after', 'Later prompt'),
    ]);
    expect(chapters.map((chapter) => chapter.kind)).toEqual(['prompt', 'boundary', 'prompt']);
    expect(chapters[1]).toMatchObject({ unitIndex: 1, messageId: 'handoff-exact', transcriptId: 'predecessor' });
  });
});

describe('chapter provenance classification', () => {
  const sourceCall = { message_id: 'src-msg', tool_use_id: 'src-tool' };
  // Exhaustive over InputOrigin['kind']: adding a kind without classifying it
  // here is a type error (the Record requires every key).
  const cases: Record<InputOrigin['kind'], { origin: InputOrigin; chapter: boolean }> = {
    user_api: { origin: { kind: 'user_api' }, chapter: true },
    coordinator_question_reply: { origin: { kind: 'coordinator_question_reply' }, chapter: true },
    slack_gateway: { origin: { kind: 'slack_gateway', request_id: 'r1' }, chapter: true },
    remote_api: { origin: { kind: 'remote_api', instance_id: 'i1' }, chapter: true },
    unknown_historical: { origin: { kind: 'unknown_historical' }, chapter: true },
    system_generated: { origin: { kind: 'system_generated' }, chapter: false },
    scheduled_reminder: { origin: { kind: 'scheduled_reminder', reminder_id: 'rem1' }, chapter: false },
    subscription_event: { origin: { kind: 'subscription_event', event_id: 'e1' }, chapter: false },
    sub_agent_task: { origin: { kind: 'sub_agent_task' }, chapter: true },
    internal_conversation: {
      origin: { kind: 'internal_conversation', product_conversation_id: 'pc', transcript_id: 't', source_call: sourceCall },
      chapter: true,
    },
    remote_conversation: {
      origin: { kind: 'remote_conversation', instance_id: 'i1', product_conversation_id: 'pc', transcript_id: 't', source_call: null },
      chapter: true,
    },
    remote_coordinator: {
      origin: { kind: 'remote_coordinator', instance_id: 'i1', product_conversation_id: 'pc', transcript_id: 't', source_call: sourceCall },
      chapter: true,
    },
  };

  for (const [kind, { origin, chapter }] of Object.entries(cases)) {
    it(`${chapter ? 'includes' : 'excludes'} ${kind} inputs, persisted and pending, without shifting later indexes`, () => {
      expect(isNavigableInput(origin)).toBe(chapter);
      const persisted = userUnit(`p-${kind}`, 'Sub-agent results (2 completed): looks like a prompt', 2);
      if (persisted.kind !== 'user') throw new Error('expected user');
      persisted.message.origin = origin;
      const pending = pendingUserUnit(`q-${kind}`, 'Pending input');
      if (pending.kind !== 'pending_user') throw new Error('expected pending user');
      pending.message.origin = origin;
      const human = userUnit('human', 'Real prompt', 9);
      if (human.kind === 'user') human.message.origin = { kind: 'user_api' };
      const chapters = buildConversationChapters([persisted, pending, human]);
      expect(chapters.map((c) => c.unitIndex)).toEqual(chapter ? [0, 1, 2] : [2]);
    });
  }

  it('keeps an internal_conversation opening objective as the first chapter', () => {
    const opening = userUnit('opening', 'Investigate the flaky deploy step', 1);
    if (opening.kind === 'user') {
      opening.message.origin = { kind: 'internal_conversation', product_conversation_id: 'coord', transcript_id: 'coord-row', source_call: sourceCall };
    }
    expect(buildConversationChapters([opening]).map((c) => [c.unitIndex, c.label])).toEqual([[0, 'Investigate the flaky deploy step']]);
  });

  it('keeps a sub-agent opening task as the first chapter while later system inputs stay off the strip', () => {
    const opening = userUnit('opening', 'Audit the migration CHECK rewrites', 1);
    if (opening.kind === 'user') opening.message.origin = { kind: 'sub_agent_task' };
    const later = userUnit('later', 'Sub-agent results (1 completed)', 4);
    if (later.kind === 'user') later.message.origin = { kind: 'system_generated' };
    expect(buildConversationChapters([opening, later]).map((c) => [c.unitIndex, c.label])).toEqual([
      [0, 'Audit the migration CHECK rewrites'],
    ]);
  });

  it('decides by provenance, not text: a user prompt quoting a system-input label stays navigable', () => {
    const quoting = userUnit('quote', 'System input · Ember tracking · 39 active — what is this?', 1);
    if (quoting.kind === 'user') quoting.message.origin = { kind: 'user_api' };
    expect(buildConversationChapters([quoting]).map((c) => c.label)).toEqual([
      'System input · Ember tracking · 39 active — what is this?',
    ]);
  });

  it('excludes saved Ember tracking observations from navigation', async () => {
    const { EMBER_TRACKING_PREFIX } = await import('./emberTrackingObservation');
    const summary = { id: 'w1', kind: 'requested_work', title: 'Historical review', title_truncated: false,
      disposition: 'tracking', revision: 1, review_required: true, latest_evidence_ordinal: 1 };
    const observation = { captured_registry: { registry_revision: 3, active_count: 5, review_required_count: 1,
      items: [summary], has_more: false, next_cursor: null, omitted_count: 0 },
      requested_item_due_for_review: summary, captured_at_us: 1791800000123456, admitted_input_sequence_id: 3 };
    const text = EMBER_TRACKING_PREFIX + JSON.stringify(observation);
    const trusted = userUnit('ember-obs', text, 42);
    if (trusted.kind !== 'user') throw new Error('expected persisted user unit');
    trusted.message.origin = { kind: 'system_generated' };
    trusted.message.content = { text, is_meta: true } as Message['content'];
    expect(buildConversationChapters([trusted])).toEqual([]);
  });
});

describe('ask chapters', () => {
  function message(
    id: string,
    sequence: number,
    type: Message['message_type'],
    content: Message['content'],
    extra: Partial<Message> = {},
  ): Message {
    return {
      message_id: id,
      sequence_id: sequence,
      conversation_id: 'c1',
      message_type: type,
      event_presentation: null,
      content,
      created_at: '',
      ...extra,
    };
  }

  function ask(id: string, sequence: number, toolUseId = 'call', prose?: string): Message[] {
    const blocks: ContentBlock[] = [
      { type: 'tool_use', id: toolUseId, name: 'ask_user_question', input: { questions: [{ question: `Ask ${id}?` }] } },
    ];
    if (prose) blocks.unshift({ type: 'text', text: prose });
    return [
      message(id, sequence, 'agent', blocks),
      message(`${id}-result`, sequence + 1, 'tool', { tool_use_id: toolUseId, content: 'Awaiting', is_error: false }),
    ];
  }

  function answer(id: string, sequence: number, askMessageId: string): Message {
    return message(id, sequence, 'user', { text: `answer ${id}` }, {
      origin: { kind: 'user_api' },
      question_resolution: { ask_message_id: askMessageId, outcome: 'answered' },
    });
  }

  function chaptersOf(messages: Message[], pendingAskMessageId: string | null = null) {
    const { historicalUnits } = buildRenderUnits({
      messages,
      pendingMessages: [],
      convState: { type: 'idle' },
      streamingHandle: null,
    });
    return buildConversationChapters(historicalUnits, {
      resolutions: collectQuestionResolutions(messages),
      pendingAskMessageId,
    });
  }

  const summary = (messages: Message[], pending: string | null = null) =>
    chaptersOf(messages, pending).map((chapter) => [chapter.kind, chapter.kind === 'ask' ? chapter.state : chapter.label]);

  it('marks the ask the newest member waits on as pending', () => {
    expect(summary(ask('a', 1), 'a')).toEqual([['ask', 'pending']]);
  });

  it('keeps an answered ask and its answer as separate chapters', () => {
    expect(summary([...ask('a', 1), answer('reply', 3, 'a')])).toEqual([
      ['ask', 'answered'],
      ['prompt', 'answer reply'],
    ]);
  });

  it('marks a dismissed ask from its hidden marker, with no reply chapter', () => {
    const marker = message('m', 3, 'system', { text: 'marker' }, {
      display_data: { hidden: true },
      question_resolution: { ask_message_id: 'a', outcome: 'dismissed' },
    });
    expect(summary([...ask('a', 1), marker])).toEqual([['ask', 'dismissed']]);
  });

  it('closes an accepted ask with no recorded resolution, whatever follows it', () => {
    const unrelated = message('later', 3, 'user', { text: 'Here are my answers: no' }, { origin: { kind: 'user_api' } });
    expect(summary([...ask('a', 1), unrelated])[0]).toEqual(['ask', 'closed']);
  });

  it('does not show another member\'s wait as this ask pending', () => {
    expect(summary(ask('a', 1), 'b')).toEqual([['ask', 'closed']]);
  });

  it('omits rejected asks and asks sharing a response with another call', () => {
    const rejected = ask('a', 1);
    rejected[1]!.content = { tool_use_id: 'call', content: 'bad', is_error: true };
    const shared = ask('b', 3);
    (shared[0]!.content as ContentBlock[]).push({ type: 'tool_use', id: 'other', name: 'bash', input: {} });
    expect(summary([...rejected, ...shared])).toEqual([]);
  });

  it('keeps an answer as a prompt when its ask is in an unloaded page', () => {
    expect(summary([answer('reply', 3, 'unloaded')])).toEqual([['prompt', 'answer reply']]);
  });

  it('resolves each ask separately when a provider reuses a tool-use id', () => {
    expect(summary([...ask('a', 1), answer('reply', 3, 'a'), ...ask('b', 4)], 'b')).toEqual([
      ['ask', 'answered'],
      ['prompt', 'answer reply'],
      ['ask', 'pending'],
    ]);
  });

  it('gives an ask and the prose in its message distinct keys', () => {
    const chapters = chaptersOf(ask('a', 1, 'call', LONG_PROSE));
    expect(chapters.map((chapter) => chapter.kind)).toEqual(['prose', 'ask']);
    expect(new Set(chapters.map(chapterKey)).size).toBe(2);
    expect(new Set(chapters.map((chapter) => chapter.unitIndex)).size).toBe(1);
  });

  it('finds asks inside a grouped run of tool-only turns', () => {
    const dismissed = message('m', 3, 'system', { text: 'marker' }, { display_data: { hidden: true } });
    expect(summary([...ask('a', 1), dismissed, ...ask('b', 4)], 'b')).toEqual([
      ['ask', 'closed'],
      ['ask', 'pending'],
    ]);
  });

  describe('unlisted input around an ask', () => {
    const skill = (id: string, sequence: number) => message(id, sequence, 'skill', { trigger: '/review' } as unknown as Message['content']);
    const reply = (id: string, sequence: number) => message(id, sequence, 'agent', [{ type: 'text', text: LONG_PROSE }]);
    const flags = (messages: Message[]) => chaptersOf(messages).flatMap((chapter) => chapter.kind === 'prose' ? [chapter.followsUnlistedInput] : []);

    it.each([
      ['a tool-only ask', undefined],
      ['an ask under short text', SHORT_PROSE],
    ] as const)('is still owed to the next reply after %s', (_name, prose) => {
      expect(flags([skill('s', 1), ...ask('a', 2, 'call', prose), reply('later', 4)])).toEqual([true]);
    });

    it('is taken by the first reply only', () => {
      expect(flags([skill('s', 1), reply('first', 2), reply('second', 3)])).toEqual([true, false]);
    });

    it('is taken by prose that shares the ask\'s message', () => {
      expect(flags([skill('s', 1), ...ask('a', 2, 'call', LONG_PROSE), reply('later', 4)])).toEqual([true, false]);
    });
  });

  it('lets a recorded resolution win over a wait that has not caught up', () => {
    expect(summary([...ask('a', 1), answer('reply', 3, 'a')], 'a')[0]).toEqual(['ask', 'answered']);
  });

  it('matches a tool round rejected for calling another tool beside the ask', () => {
    const [agent, result] = ask('a', 1);
    (agent!.content as ContentBlock[]).push({ type: 'tool_use', id: 'other', name: 'bash', input: {} });
    result!.content = { tool_use_id: 'call', content: 'ask_user_question must be the only tool in response', is_error: true };
    expect(summary([agent!, result!])).toEqual([]);
  });
});
