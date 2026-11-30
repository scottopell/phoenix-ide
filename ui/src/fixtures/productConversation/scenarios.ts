import type { ChainView, ConversationState, Message, ProductConversationHistorySnapshotView as ProductConversationSnapshotView, CoordinatorConversationSnapshotView } from '../../api';
import type { EnrichedMessage } from '../../generated/EnrichedMessage';
import { productConversationScenarioDefinitions } from './types';
import type { ProductConversationScenario, ProductConversationScenarioId, OrdinaryProductConversationScenario, GlobalProductConversationScenario } from './types';

const now = Date.parse('2026-07-01T12:00:00Z');
const isoAgo = (minutes: number) => new Date(now - minutes * 60_000).toISOString();

type FixtureMessage = EnrichedMessage & Message;

const ALIGNED_PREFIX_TRANSCRIPT_ROW_ID = 'row-aligned-prefix-tail';

function state(type: ConversationState['type']): ConversationState {
  switch (type) {
    case 'idle':
    case 'awaiting_llm':
    case 'terminal':
      return { type };
    case 'error':
      return { type, message: 'Fixture conversation error', error_kind: 'server_error' };
    default:
      return { type } as ConversationState;
  }
}

function textMessage(id: string, sequenceId: number, messageType: 'user' | 'agent' | 'system', text: string, conversationState?: ConversationState): FixtureMessage {
  return {
    event_presentation: null, question_resolution: null,
    message_id: id,
    conversation_id: ALIGNED_PREFIX_TRANSCRIPT_ROW_ID,
    sequence_id: sequenceId,
    message_type: messageType,
    origin: { kind: 'unknown_historical' },
    content: messageType === 'agent' ? [{ type: 'text' as const, text }] : { text },
    display_data: conversationState ? { conversation_state: conversationState } : null,
    usage_data: null,
    created_at: isoAgo(500 - sequenceId),
  };
}

function segment(
  segmentOrdinal: number,
  transcriptRowId: string,
  title: string,
  messages: EnrichedMessage[],
  handoffSummary: string | null,
) {
  return {
    segment_ordinal: segmentOrdinal,
    transcript_row_id: transcriptRowId,
    slug: transcriptRowId,
    title,
    messages: (handoffSummary === null ? messages : [...messages, {
      ...textMessage(`continue-${transcriptRowId}`, Math.max(0, ...messages.map((message) => message.sequence_id)) + 1, 'system', handoffSummary),
      conversation_id: transcriptRowId, message_type: 'continuation' as const, content: { summary: handoffSummary },
    }]).map(message => ({ ...message, conversation_id: transcriptRowId })),

  };
}

function makeSnapshot(overrides: Partial<ProductConversationSnapshotView> = {}): ProductConversationSnapshotView {
  const snapshot: ProductConversationSnapshotView = {
    product_conversation_id: 'pc-product-alpha',
    close: null,
    boundaries: [],
    latest_opening: { status: 'none' },
    canonical_route: '/product-conversations/pc-product-alpha',
    requested_transcript_row_id: 'row-work',
    canonical_root: { transcript_row_id: 'row-root', slug: 'product-alpha-root', title: 'Product Alpha root' },
    ordinary_lifecycle: 'open',
    latest_transcript_row_id: 'row-work',
    writable_transcript_row_id: null,
    updated_at: isoAgo(2),
    presentation: { kind: 'state', display_name: 'Product Alpha', presentation_mode: 'working' },
    work_identity: {
      work_transcript_row_id: 'row-work',
      worktree_path: '/Users/scottopell/dev/phoenix-ide/.phoenix/worktrees/product-alpha',
      branch_name: 'task-40012-retire-chain-product-surface',
      base_branch: 'main',
      task_id: '40012',
      task_title: 'Retire chain product surface',
    },
    source: {
      status: 'present',
      source_product_conversation_id: 'pc-source',
      source_conversation_id: 'conv-source',
      relation: 'approved_task',
      relation_key: 'task-40012',
    },
    chain_qa_compatibility: { root_transcript_row_id: 'chain-root-product-alpha', url: '/chains/chain-root-product-alpha' },
    segments: [
      segment(1, 'row-root', 'Discovery', [
        textMessage('root-1', 1, 'user', 'Summarize the product-surface issue.'),
        textMessage('root-2', 2, 'agent', 'The chain route and product route overlap in a way that confuses ownership.'),
      ], 'Exploration converged on product-conversation routing.'),
      segment(2, 'row-qa', 'Question answering', [
        textMessage('qa-1', 3, 'user', 'What are the invariants we must preserve?'),
        textMessage('qa-2', 4, 'agent', 'We must preserve the transcript ordering, source lineage, and Q&A history.'),
      ], 'The focused Q&A fork captured the invariants before work began.'),
      segment(3, 'row-work', 'Implementation', [
        textMessage('work-1', 5, 'user', 'Proceed with the frontend-only fixture implementation.'),
        textMessage('work-2', 6, 'agent', 'I will add a deterministic ProductConversation Ladle fixture and keep the history read-only.', state('idle')),
      ], null),
    ],
    before: null,
    has_older: false,
    ...overrides,
  };
  snapshot.boundaries = overrides.boundaries ?? snapshot.segments.flatMap((segment, index) => segment.messages.filter(message => message.message_type === 'continuation').map(message => ({
    message_id: message.message_id, represented_successor_opening_message_id: null, predecessor_transcript_row_id: segment.transcript_row_id,
    successor_transcript_row_id: snapshot.segments[index + 1]?.transcript_row_id ?? snapshot.latest_transcript_row_id,
    segment_ordinal: segment.segment_ordinal,
  })));
  return snapshot;
}

export const ALIGNED_PREFIX_BOUNDARY_TOOL_ID = 'aligned-prefix-boundary-tool';
export const ALIGNED_PREFIX_STEERING_TOOL_ID = 'aligned-prefix-steering-tool';
export const ALIGNED_PREFIX_TERMINAL_MARKER = 'TRANSCRIPT_TAIL_TERMINAL_ASSISTANT_VISIBLE';

function toolUseMessage(id: string, sequenceId: number, toolUseId: string, name: string, input: Record<string, unknown>): FixtureMessage {
  return {
    ...textMessage(id, sequenceId, 'agent', ''),
    content: [{ type: 'tool_use' as const, id: toolUseId, name, input }],
    display_data: {},
  };
}

function toolResultMessage(id: string, sequenceId: number, toolUseId: string, content: string): FixtureMessage {
  return {
    ...textMessage(id, sequenceId, 'system', ''),
    message_type: 'tool' as const,
    content: { tool_use_id: toolUseId, content, is_error: false },
    display_data: {},
  };
}

function makeAlignedPrefixScenario() {
  const prefixOwner = toolUseMessage('aligned-prefix-owner', 1, ALIGNED_PREFIX_BOUNDARY_TOOL_ID, 'read_file', { path: 'ui/src/incident-boundary.ts' });
  const snapshotMessages = [
    toolResultMessage('aligned-prefix-result', 2, ALIGNED_PREFIX_BOUNDARY_TOOL_ID, 'boundary owner completed'),
    ...Array.from({ length: 70 }, (_, index) => toolResultMessage(
      `aligned-prefix-window-row-${index + 3}`,
      index + 3,
      `aligned-prefix-window-tool-${index + 3}`,
      `Persisted boundary-window row ${index + 3}`,
    )),
    ...Array.from({ length: 24 }, (_, index) => textMessage(
      `aligned-prefix-history-${index + 73}`,
      index + 73,
      index % 2 === 0 ? 'user' : 'agent',
      `${'Variable-height aggregate transcript evidence. '.repeat((index % 4) + 1)} Sequence ${index + 73}.`,
    )),
    toolUseMessage('aligned-prefix-steering-use', 97, ALIGNED_PREFIX_STEERING_TOOL_ID, 'send_conversation_message', {
      target: '@conv:fixture-target',
      message: 'Continue from the durable checkpoint.',
      message_id: 'fixture-steering-message-id',
    }),
    toolResultMessage(
      'aligned-prefix-steering-result',
      98,
      ALIGNED_PREFIX_STEERING_TOOL_ID,
      JSON.stringify({ outcome: 'queued_as_steering', target: '@conv:fixture-target', message_id: 'fixture-steering-message-id' }),
    ),
    toolUseMessage('aligned-prefix-followup-use', 99, 'aligned-prefix-followup-tool', 'read_file', { path: 'ui/src/final-check.ts' }),
    toolResultMessage('aligned-prefix-followup-result', 100, 'aligned-prefix-followup-tool', 'final check completed'),
    textMessage(
      'aligned-prefix-terminal-assistant',
      101,
      'agent',
      `${ALIGNED_PREFIX_TERMINAL_MARKER}: the durable terminal assistant response is visible.`,
      state('idle'),
    ),
  ];
  const snapshot = makeSnapshot({
    product_conversation_id: 'pc-aligned-prefix-tail',
    canonical_route: '/product-conversations/pc-aligned-prefix-tail',
    requested_transcript_row_id: 'row-aligned-prefix-tail',
    latest_transcript_row_id: 'row-aligned-prefix-tail',
    writable_transcript_row_id: 'row-aligned-prefix-tail',
    canonical_root: { transcript_row_id: 'row-aligned-prefix-tail', slug: 'aligned-prefix-tail', title: 'Aligned prefix tail' },
    presentation: { kind: 'state', display_name: 'Aligned prefix tail', presentation_mode: 'idle' },
    work_identity: null,
    source: null,
    chain_qa_compatibility: null,
    segments: [segment(1, 'row-aligned-prefix-tail', 'Incident-shaped latest row', snapshotMessages, null)],
    before: 'aligned-prefix-older-cursor',
    has_older: true,
  });
  const olderSnapshot = makeSnapshot({
    ...snapshot,
    segments: [segment(1, 'row-aligned-prefix-tail', 'Incident-shaped latest row', [
      textMessage('aligned-prefix-older-reader-anchor', 0, 'user', 'OLDER_READER_ANCHOR_PRESERVED'),
    ], null)],
    before: null,
    has_older: false,
  });
  return { snapshot, olderSnapshot, alignedLatestMessages: [prefixOwner, ...snapshotMessages] };
}

const alignedPrefixScenario = makeAlignedPrefixScenario();

function makeLongSnapshot(): ProductConversationSnapshotView {
  let sequenceId = 1;
  const segments = Array.from({ length: 4 }, (_, segmentIndex) => {
    const messageCount = segmentIndex === 3 ? 26 : 28;
    const messages = Array.from({ length: messageCount }, (_, messageIndex) => {
      const current = sequenceId++;
      const type = current % 2 === 0 ? 'agent' as const : 'user' as const;
      const prefix = segmentIndex === 3 && messageIndex === messageCount - 1
        ? 'Final status summary'
        : `Segment ${segmentIndex + 1} message ${messageIndex + 1}`;
      return textMessage(
        `long-${current}`,
        current,
        type,
        `${prefix}: deterministic fixture transcript content for chronology validation.`,
        current === 110 ? state('idle') : undefined,
      );
    });
    return segment(
      segmentIndex + 1,
      `row-long-${segmentIndex + 1}`,
      `Stage ${segmentIndex + 1}`,
      messages,
      segmentIndex === 0 ? 'Earlier product discussion condensed into a single historical handoff.' : null,
    );
  });

  return makeSnapshot({
    product_conversation_id: 'pc-long-history',
    canonical_route: '/product-conversations/pc-long-history',
    requested_transcript_row_id: 'row-long-4',
    latest_transcript_row_id: 'row-long-4',
    writable_transcript_row_id: 'row-long-4',
    canonical_root: { transcript_row_id: 'row-long-1', slug: 'long-root', title: 'Long history root' },
    presentation: { kind: 'state', display_name: 'Long fixture conversation', presentation_mode: 'idle' },
    work_identity: null,
    source: null,
    chain_qa_compatibility: null,
    segments,
    has_older: true,
    before: 'fixture-older-cursor',
  });
}

function makeChain(rootConvId = 'chain-root-product-alpha'): ChainView {
  return {
    root_conv_id: rootConvId,
    product_conversation_id: 'pc-product-alpha',
    chain_name: null,
    display_name: 'Product Alpha',
    archived: false,
    members: [],
    qa_history: [
      {
        id: 'fixture-recall-completed',
        root_conv_id: rootConvId,
        question: 'Which invariants carried across the whole conversation?',
        answer: 'The lineage kept one chronological transcript, source provenance, and a single ordinary composer on the latest row.',
        model: 'fixture-model',
        status: 'completed',
        chain_members_at_answer: 2,
        chain_messages_at_answer: 4,
        created_at: isoAgo(28),
        completed_at: isoAgo(27),
      },
      {
        id: 'fixture-recall-failed',
        root_conv_id: rootConvId,
        question: 'Did the first visual experiment survive?',
        answer: 'The experiment showed that a full-height diagnostics column',
        model: 'fixture-model',
        status: 'failed',
        chain_members_at_answer: 3,
        chain_messages_at_answer: 6,
        created_at: isoAgo(18),
        completed_at: isoAgo(17),
      },
    ],
    current_member_count: 3,
    current_total_messages: 6,
    work_identity: null,
  };
}

function makeOlderPage(): ProductConversationSnapshotView {
  return makeSnapshot({
    product_conversation_id: 'pc-long-history',
    canonical_route: '/product-conversations/pc-long-history',
    requested_transcript_row_id: 'row-long-4',
    latest_transcript_row_id: 'row-long-4',
    writable_transcript_row_id: 'row-long-4',
    canonical_root: { transcript_row_id: 'row-long-0', slug: 'long-older-root', title: 'Long older root' },
    presentation: { kind: 'state', display_name: 'Long fixture conversation', presentation_mode: 'idle' },
    work_identity: null,
    source: null,
    chain_qa_compatibility: null,
    segments: [
      segment(0, 'row-long-0', 'Earlier discovery', [
        textMessage('long-older-target', 0, 'user', 'Older deep-link target from the real cursor page.'),
        textMessage('long-older-response', 0, 'agent', 'The older segment is merged through the page cursor path.'),
      ], 'A historical handoff boundary survives pagination.'),
    ],
    has_older: false,
    before: null,
  });
}

export function coordinatorSnapshot(snapshot: ProductConversationSnapshotView): CoordinatorConversationSnapshotView {
  return {
    product_conversation_id: snapshot.product_conversation_id,
    canonical_route: `/global/${snapshot.latest_transcript_row_id}`,
    requested_transcript_row_id: snapshot.requested_transcript_row_id,
    canonical_root: snapshot.canonical_root,
    latest_transcript_row_id: snapshot.latest_transcript_row_id,
    writable_transcript_row_id: snapshot.writable_transcript_row_id,
    latest_opening: snapshot.latest_opening,
    updated_at: snapshot.updated_at, segments: snapshot.segments,
    boundaries: snapshot.boundaries, before: snapshot.before, has_older: snapshot.has_older,
  };
}

function lazyHistoryScenario(kind: 'ordinary' | 'coordinator'): ProductConversationScenario {
  const full = makeSnapshot({ product_conversation_id: 'fixture-product-conversation',
    requested_transcript_row_id: 'history-3', latest_transcript_row_id: 'history-3', writable_transcript_row_id: 'history-3',
    canonical_root: { transcript_row_id: 'history-1', slug: 'history-1', title: 'First member' },
    work_identity: null, source: null, chain_qa_compatibility: null,
    segments: [1, 2, 3].map(n => segment(n - 1, `history-${n}`, `Member ${n}`, [
      textMessage(`history-prompt-${n}`, 1, 'user', `Member ${n} request`),
      textMessage(`history-answer-${n}`, 2, 'agent', n === 1
        ? 'Member 1 answer\n\n<details><summary>Historical investigation</summary>\n\nHistorical **outer evidence**. This retained member records the investigation before continuation; opening its disclosure must not reacquire history or change the newest composer.\n\n<details><summary>Nested historical evidence</summary>\n\nPreserved **nested prose marker**.\n\n</details>\n\n</details>'
        : n === 2
          ? 'Member 2 answer\n\n<details><summary>Historical nonnested investigation</summary>\n\nHistorical **outer evidence**. This retained member records the investigation before continuation; opening its disclosure must not reacquire history or change the newest composer. The persisted source and its completed boundary remain independently addressable.\n\nPreserved **historical prose marker**.\n\n- Compare the acquired prefix.\n- Keep newest-member authority.\n\n</details>'
          : `Member ${n} answer`),
    ], n < 3 ? `Preserved summary from member ${n}` : null)),
  });
  const page = (member: number): ProductConversationSnapshotView => ({ ...full,
    segments: full.segments.map(segment => ({ ...segment, messages: segment.segment_ordinal === member - 1 ? segment.messages : [] })),
    before: member > 1 ? `history-before-${member}` : null, has_older: member > 1,
  });
  const common = { ...productConversationScenarioDefinitions.find(def => def.id === `${kind === 'ordinary' ? 'ordinary' : 'global'}-lazy-history`)!, latestConversationState: state('idle') };
  return kind === 'ordinary'
    ? { ...common, kind, snapshot: page(3), olderPages: { 'history-before-3': page(2), 'history-before-2': page(1) } }
    : { ...common, kind, snapshot: coordinatorSnapshot(page(3)), olderPages: { 'history-before-3': coordinatorSnapshot(page(2)), 'history-before-2': coordinatorSnapshot(page(1)) } };
}

export const productConversationScenarios = [
  lazyHistoryScenario('ordinary'),
  lazyHistoryScenario('coordinator'),
  {
    ...productConversationScenarioDefinitions[0],
    snapshot: makeSnapshot(),
    chain: makeChain(),
  },
  {
    ...productConversationScenarioDefinitions[1],
    snapshot: makeSnapshot({
      presentation: { kind: 'state', display_name: 'Product Alpha mobile', presentation_mode: 'idle' },
      latest_transcript_row_id: 'row-mobile-1',
      writable_transcript_row_id: 'row-mobile-1',
      source: null,
      work_identity: null,
      chain_qa_compatibility: { root_transcript_row_id: 'chain-root-product-alpha', url: '/chains/chain-root-product-alpha' },
      segments: [
        segment(1, 'row-mobile-1', 'Mobile root', [
          textMessage('mobile-1', 1, 'user', 'Show how this page stacks on a phone.'),
          textMessage('mobile-2', 2, 'agent', 'The fixture uses the real ProductConversationPage and a read-only history shell.', state('idle')),
        ], 'The desktop investigation narrowed the mobile fixture to a compact transcript shell.'),
      ],
    }),
    chain: makeChain(),
  },
  {
    ...productConversationScenarioDefinitions[2],
    snapshot: makeSnapshot({
      presentation: { kind: 'state', display_name: 'Exhausted aggregate', presentation_mode: 'context_exhausted' },
      latest_transcript_row_id: 'row-exhausted',
      writable_transcript_row_id: 'row-exhausted',
      source: null,
      work_identity: null,
      chain_qa_compatibility: null,
      segments: [
        segment(1, 'row-exhausted', 'Exhausted latest segment', [
          textMessage('exhausted-1', 1, 'user', 'Finish the implementation before context fills.'),
          textMessage('exhausted-2', 2, 'agent', 'The implementation is ready for a fresh context.'),
        ], null),
      ],
    }),
    latestConversationState: {
      type: 'context_exhausted',
      summary: 'Preserve ProductConversation continuation controls and verify the mobile journey.',
    },
    chain: makeChain(),
  },
  {
    ...productConversationScenarioDefinitions[3],
    snapshot: makeSnapshot({
      presentation: { kind: 'state', display_name: 'Compacting aggregate', presentation_mode: 'working' },
      latest_transcript_row_id: 'row-compacting',
      writable_transcript_row_id: 'row-compacting',
      source: null,
      work_identity: null,
      chain_qa_compatibility: null,
      segments: [
        segment(1, 'row-compacting', 'Compacting latest segment', [
          textMessage('compacting-1', 1, 'agent', 'Preparing a fresh-context handoff.'),
        ], null),
      ],
    }),
    latestConversationState: { type: 'awaiting_continuation', attempt: 1 },
    chain: makeChain(),
  },
  {
    ...productConversationScenarioDefinitions[4],
    snapshot: makeSnapshot({
      ordinary_lifecycle: 'history',
      writable_transcript_row_id: null,
      presentation: { kind: 'state', display_name: 'Archived product history', presentation_mode: 'done' },
      work_identity: null,
      source: {
        status: 'deleted',
        source_product_conversation_id: 'pc-deleted',
        source_conversation_id: 'conv-deleted',
        relation: 'approved_task',
        relation_key: 'task-39751',
      },
      chain_qa_compatibility: { root_transcript_row_id: 'chain-root-product-alpha', url: '/chains/chain-root-product-alpha' },
      segments: [
        segment(1, 'row-history-1', 'Historical root', [
          textMessage('history-1', 1, 'user', 'What happened before the handoff?'),
          textMessage('history-2', 2, 'agent', 'A prior worktree produced the approved task and was archived after handoff.'),
        ], 'Historical summary from the predecessor transcript.'),
        segment(2, 'row-history-2', 'Historical continuation', [
          textMessage('history-3', 3, 'user', 'Why is the composer missing?'),
          textMessage('history-4', 4, 'agent', 'History snapshots remain read-only even when Q&A history is visible.', state('terminal')),
        ], null),
      ],
    }),
    chain: makeChain(),
  },
  {
    ...productConversationScenarioDefinitions[5],
  },
  {
    ...productConversationScenarioDefinitions[6],
    initialSnapshotFailures: 1,
    snapshotError: 'Fixture failed to fetch product conversation snapshot',
    snapshot: makeSnapshot({
      presentation: { kind: 'state', display_name: 'Recovered fixture conversation', presentation_mode: 'idle' },
      writable_transcript_row_id: 'row-work',
    }),
  },
  {
    ...productConversationScenarioDefinitions[7],
    snapshot: alignedPrefixScenario.snapshot,
    olderSnapshot: alignedPrefixScenario.olderSnapshot,
    alignedLatestMessages: alignedPrefixScenario.alignedLatestMessages,
    chain: makeChain(),
  },
  {
    ...productConversationScenarioDefinitions[8],
    snapshot: makeLongSnapshot(),
    olderSnapshot: makeOlderPage(),
  },
  {
    ...productConversationScenarioDefinitions[9],
    initialDraft: 'Let’s keep the first version focused.',
    snapshot: makeSnapshot({
      product_conversation_id: 'pc-inline-reactions',
      presentation: { kind: 'state', display_name: 'Conversation recovery review', presentation_mode: 'idle' },
      latest_transcript_row_id: 'reaction-work',
      writable_transcript_row_id: 'reaction-work',
      segments: [
        segment(1, 'reaction-history', 'Earlier exploration', [
          textMessage('reaction-question-older', 1, 'user', 'What should survive an interruption?'),
          textMessage('reaction-answer-older', 2, 'agent', 'Preserve the user’s draft and every completed tool result. Recovery must not duplicate a finalized answer or silently move feedback to a different conversation.'),
        ], 'Keep conversation identity stable and test interrupted work.'),
        segment(2, 'reaction-work', 'Recovery test plan', [
          textMessage('reaction-question', 1, 'user', 'How should we test the conversation recovery flow? Give me a concrete plan to review.'),
          textMessage('reaction-answer', 2, 'agent', [
            'I’d split verification into two layers, with most coverage close to the state machine.',
            '',
            '## 1. Make the important transitions deterministic',
            '',
            'Start with deterministic state patterns: feed the same events into the reducer and assert both the resulting state and the emitted effects. That gives us a repeatable way to check interruption, retry, and recovery without relying on a browser timing window.',
            '',
            'The same input should always produce the same outcome, including when a completion arrives just before cancellation. Keep the accepted result attached to its original conversation and reject a stale completion from a superseded attempt.',
            '',
            '- Recover an interrupted tool without duplicating its completed result.',
            '- Retain the user’s draft while the conversation reconnects.',
            '- Keep feedback on earlier messages attached to the correct source.',
            '',
            '## 2. Exercise a concrete interruption',
            '',
            'Use `recoverConversation` with a fixed event sequence:',
            '',
            '```ts',
            'const events = [toolStarted("read-1"), toolFinished("read-1"), connectionLost()];',
            'const recovered = replay(events);',
            'expect(recovered.results).toHaveLength(1);',
            'expect(recovered.draft).toBe("Please check the recovery path.");',
            '```',
            '',
            '## 3. Check the browser seams',
            '',
            '| Journey | Observable outcome |',
            '| --- | --- |',
            '| Reconnect after a tool finishes | Exactly one result |',
            '| Review an older answer | Feedback appends to the current draft |',
            '| Add a second reaction | Both quotes and reactions remain editable |',
            '',
            'A small set of browser journeys should verify the seams that reducer tests cannot see: restoring the visible transcript, preserving the reading position, and keeping native selection and copying comfortable.',
            '',
            '## 4. Decide what to ship first',
            '',
            'Ship the deterministic coverage and one representative recovery journey together. Keep the mobile keyboard and selection-handle checks explicit; desktop emulation alone cannot establish that native phone selection works.',
          ].join('\n'), state('idle')),
        ], null),
      ],
    }),
  },
  {
    ...productConversationScenarioDefinitions.find(def => def.id === 'input-provenance-continuation')!,
    snapshot: makeSnapshot({
      product_conversation_id: 'pc-input-provenance',
      latest_transcript_row_id: 'row-provenance-continued',
      writable_transcript_row_id: 'row-provenance-continued',
      work_identity: null,
      source: null,
      chain_qa_compatibility: null,
      presentation: { kind: 'state', display_name: 'Input provenance', presentation_mode: 'idle' },
      segments: [
        segment(1, 'row-provenance-first', 'Original transcript', [
          { ...textMessage('api-first', 1, 'user', 'API request in original transcript'), origin: { kind: 'user_api' } },
          textMessage('reply-first', 2, 'agent', 'The first transcript keeps the API channel visible.'),
        ], 'Continue in the next transcript.'),
        segment(2, 'row-provenance-continued', 'Continued transcript', [
          { ...textMessage('internal-continued', 3, 'user', 'Forwarded into continued transcript'),
            origin: { kind: 'internal_conversation', source_call: null, product_conversation_id: 'source-product', transcript_id: 'source-row' } },
          textMessage('reply-continued', 4, 'agent', 'The continued transcript preserves source attribution.', state('idle')),
        ], null),
      ],
    }),
    steeringMessages: [{ message_id: 'queued-source',
      origin: { kind: 'internal_conversation', source_call: null, product_conversation_id: 'source-product', transcript_id: 'source-row' },
      text: 'Queued from source conversation', images: [], files: [] }],
  },
  ...(['source-call-global', 'source-call-ordinary'] as const).map(id => {
    const sourceMessage = { ...textMessage('source-assistant', 3, 'agent', 'Forwarding the requested observation.'),
      content: [{ type: 'text' as const, text: 'Forwarding the requested observation.' }, { type: 'tool_use' as const, id: 'source-send-call', name: 'send_conversation_message', input: { target: '@conv:receiver', message: 'Source jump fixture payload', message_id: 'fixture-send' } }] };
    const history = Array.from({ length: 36 }, (_, i) => textMessage(`source-history-${i}`, i + 5, i % 2 ? 'agent' : 'user', `Historical context ${i}`));
    const source = makeSnapshot({ product_conversation_id: 'source-product', canonical_route: '/product-conversations/source-product', requested_transcript_row_id: 'source-member', latest_transcript_row_id: 'source-successor', writable_transcript_row_id: 'source-successor',
      canonical_root: { transcript_row_id: 'source-member', slug: 'source-member', title: 'Original source member' }, work_identity: null, source: null, chain_qa_compatibility: null,
      segments: [segment(0, 'source-member', 'Original source member', [textMessage('source-request', 1, 'user', 'Send observation'), sourceMessage, ...history], 'Continued after source send'), segment(1, 'source-successor', 'Continued source', [textMessage('successor-request', 60, 'user', 'Continue work')], null)] });
    return { ...productConversationScenarioDefinitions.find(def => def.id === id)!, sourceIsGlobal: id === 'source-call-global', sourceSnapshot: source,
      snapshot: makeSnapshot({ segments: [segment(1, ALIGNED_PREFIX_TRANSCRIPT_ROW_ID, 'Receiver', [{ ...textMessage('received-send', 1, 'user', 'Source jump fixture payload'), origin: { kind: 'internal_conversation' as const, product_conversation_id: 'source-product', transcript_id: 'source-member', source_call: { message_id: 'source-assistant', tool_use_id: 'source-send-call' } } }], null)] }) };
  }),
] as const satisfies readonly ProductConversationScenario[];

export function makeMobileContinuationScenario(kind: 'ordinary' | 'coordinator'): ProductConversationScenario {
  const base = getProductConversationScenario('mobile-open');
  if (!base.snapshot) throw new Error('mobile-open requires snapshot data');
  const id = kind === 'ordinary' ? 'mobile-continuation-ordinary' : 'mobile-continuation-global';
  return kind === 'coordinator'
    ? { ...base, id, title: 'Mobile Global continuation liveness', kind: 'coordinator', initialEntry: `/global/${base.snapshot.latest_transcript_row_id}`, snapshot: coordinatorSnapshot(base.snapshot), continuationJourney: true }
    : { ...base, id, title: 'Mobile ordinary continuation liveness', continuationJourney: true };
}


export function getProductConversationScenario(id: 'global-lazy-history'): GlobalProductConversationScenario;
export function getProductConversationScenario(id: Exclude<ProductConversationScenarioId, 'global-lazy-history'>): OrdinaryProductConversationScenario;
export function getProductConversationScenario(id: ProductConversationScenarioId): ProductConversationScenario;
export function getProductConversationScenario(id: ProductConversationScenarioId): ProductConversationScenario {
  const scenario = productConversationScenarios.find((item) => item.id === id);
  if (!scenario) throw new Error(`Unknown ProductConversation scenario: ${id}`);
  return scenario;
}

export function makeVirtualizedReactionScenario(): OrdinaryProductConversationScenario & { snapshot: ProductConversationSnapshotView } {
  const base = getProductConversationScenario('inline-message-reactions');
  const snapshot = base.snapshot!;
  const subjects = ['interrupted tools', 'draft preservation', 'stale completions', 'retry identity', 'continuation boundaries', 'reconnect timing'];
  const history = Array.from({ length: 36 }, (_, index) => {
    const subject = subjects[index % subjects.length]!;
    return [
      textMessage(`recovery-question-${index}`, index * 2 + 3, 'user', `How would you verify ${subject} in the recovery flow?`),
      textMessage(`recovery-answer-${index}`, index * 2 + 4, 'agent', `### Verifying ${subject}\n\nStart from a saved conversation with a completed tool result and an unfinished user draft. Interrupt the connection at the transition boundary, then replay the accepted events in order.\n\nAssert the recovered state before retrying: the original result remains attached to its conversation, the draft is unchanged, and no duplicate completion is accepted.\n\n- Compare emitted effects with the expected sequence.\n- Repeat with cancellation before and after completion.\n- Check the visible transcript after reconnecting.`),
    ];
  }).flat();
  return { ...base, snapshot: { ...snapshot, segments: snapshot.segments.map((segment, index) => index === 0 ? { ...segment, messages: [...segment.messages, ...history] } : segment) } };
}
