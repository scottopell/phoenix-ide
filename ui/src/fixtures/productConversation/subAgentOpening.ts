import type { EnrichedMessage } from '../../generated/EnrichedMessage';
import { getProductConversationScenario } from './scenarios';
import type { OrdinaryProductConversationScenario } from './types';

export const subAgentOpeningTask = 'Audit migration 193 for CHECK rewrites that could miss a table, then report every origin_kind constraint it touches.';

function message(id: string, sequence: number, type: EnrichedMessage['message_type'], content: EnrichedMessage['content'], origin: EnrichedMessage['origin']): EnrichedMessage {
  return {
    message_id: id, conversation_id: 'sub-agent-child', sequence_id: sequence, message_type: type, origin,
    event_presentation: null, question_resolution: null, content, display_data: null, usage_data: null, created_at: '2026-11-29T08:53:20.123Z',
  };
}

/** A sub-agent child conversation: the parent's opening task is a navigable
 *  prompt; a later system-generated input stays collapsed and off the strip. */
export function makeSubAgentOpeningScenario(): OrdinaryProductConversationScenario {
  const base = { ...getProductConversationScenario('source-call-ordinary') };
  delete base.sourceSnapshot;
  const first = base.snapshot!.segments[0]!;
  const findings = 'The migration rewrites the origin_kind CHECK in messages, steering_messages and durable_turns through one replace on the shared literal tail, and rewrites coordinator_watch_ending_evidence separately because its list is formatted without spaces. '
    + 'No other table stores an origin_kind. The backfill only relabels sequence-1 user rows of conversations registered in sub_agent_runs, so a parent conversation and later child inputs keep system_generated.';
  const messages: EnrichedMessage[] = [
    message('sub-agent-opening', 1, 'user', { text: subAgentOpeningTask }, { kind: 'sub_agent_task' }),
    message('sub-agent-findings', 2, 'agent', [{ type: 'text', text: findings }], { kind: 'unknown_historical' }),
    message('sub-agent-system-input', 3, 'user', { text: 'Sub-agent results (1 completed):\n\nTask: "verify durable_turns"\nResult: durable_turns CHECK rewritten.', is_meta: true }, { kind: 'system_generated' }),
  ];
  return {
    ...base, id: 'sub-agent-opening', title: 'Sub-agent child / opening task stays navigable',
    sourceIsGlobal: false,
    snapshot: {
      ...base.snapshot!, product_conversation_id: 'sub-agent-product', canonical_route: '/product-conversations/sub-agent-product',
      canonical_root: { transcript_row_id: 'sub-agent-child', slug: 'sub-agent-child', title: 'Audit migration 193' },
      requested_transcript_row_id: 'sub-agent-child', latest_transcript_row_id: 'sub-agent-child', writable_transcript_row_id: 'sub-agent-child',
      work_identity: null, source: null, chain_qa_compatibility: null, boundaries: [],
      presentation: { kind: 'state', display_name: 'Sub-agent child', presentation_mode: 'idle' },
      segments: [{ ...first, segment_ordinal: 1, transcript_row_id: 'sub-agent-child', slug: 'sub-agent-child', title: 'Audit migration 193', messages }],
    },
  };
}
