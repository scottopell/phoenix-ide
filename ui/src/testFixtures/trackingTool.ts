// Payloads mirroring the server's serde output for the `tracking` tool
// (`phoenix-db/src/coordinator_tracking.rs`). Evidence in `read` results is a
// list of `[ordinal, evidence]` tuples.

import type { Message } from '../api';

export const ITEM_ID = '3f9a1c2e-7b44-4d0e-9a51-0c6d2e8f1a10';
export const OTHER_ID = '9b2e5d70-1c3a-4f86-8e21-5a7d4c0b6e33';

export const trackingInput = (request: Record<string, unknown>) => ({ request });

export function readDetail(overrides: {
  id?: string;
  title?: string;
  kind?: 'requested_work' | 'bookmark';
  revision?: number;
  reviewRequired?: boolean;
  disposition?: { state: 'tracking' } | { state: 'resolved' | 'dismissed'; reason: string };
} = {}): Record<string, unknown> {
  const reviewRequired = overrides.reviewRequired ?? false;
  return {
    registry_revision: 12,
    item: {
      id: overrides.id ?? ITEM_ID,
      kind: overrides.kind ?? 'requested_work',
      title: overrides.title ?? 'Ship the tracking card',
      note: 'Historical note body',
      disposition: overrides.disposition ?? { state: 'tracking' },
      revision: overrides.revision ?? 4,
      resumption: reviewRequired
        ? { state: 'review_required', historical_note: 'Resume with the old plan', latest_evidence_ordinal: 3, reviewed_evidence_ordinal: 1 }
        : { state: 'reviewed', resumption: 'Next: open the PR', reviewed_evidence_ordinal: 3 },
      created_at_us: 1,
      updated_at_us: 2,
      reviewed_at_us: null,
    },
    references: [
      { kind: 'pull_request', repository: 'scottopell/phoenix-ide', pr_number: 1550 },
      { kind: 'conversation', instance_id: 'inst-1', product_id: 'prod-1' },
    ],
    evidence: [[2, { instance_id: 'inst-1', transcript_id: 'tr-1', message_id: 'msg-9', quotation: 'please make tracking readable' }]],
    next_evidence_ordinal: null,
    evidence_is_historical: false,
    page_source_availability: 'local_sources_present',
    retirement_history: [],
    next_retirement_revision: null,
    omitted_retirement_count: 0,
    recorded_by_ember: { instance_id: 'inst-1', transcript_id: 'tr-1', assistant_message_id: 'am-1', tool_use_id: 'tu-1', source_available: true },
    recorded_by_scanner: null,
    page_scanner_evidence_provenance: [
      { evidence_ordinal: 2, origin_kind: 'user_typed', source_role: 'user', source_generation: 1, utf8_start: 0, utf8_end: 29 },
    ],
  };
}

export const receipt = (outcome: 'applied' | 'replayed' | 'unchanged' = 'applied', id = ITEM_ID) => ({
  outcome,
  item_id: id,
  item_revision: 5,
  registry_revision: 13,
});

export const listPage = (hasMore = false) => ({
  registry_revision: 13,
  active_count: 5,
  review_required_count: 2,
  items: [
    { id: ITEM_ID, kind: 'requested_work', title: 'Ship the tracking card', title_truncated: false, disposition: 'tracking', revision: 4, review_required: true, latest_evidence_ordinal: 3 },
    { id: OTHER_ID, kind: 'bookmark', title: 'Ask about retention', title_truncated: false, disposition: 'tracking', revision: 1, review_required: false, latest_evidence_ordinal: 0 },
  ],
  has_more: hasMore,
  next_cursor: null,
  omitted_count: 0,
});

export const coverage = (blocker: string | null = null) => ({
  captured_at_us: 1,
  summary: {
    enrolled_members: 4,
    pending_live_members: blocker ? 1 : 0,
    pending_historical_members: blocker ? 2 : 0,
    generation_stale_members: 0,
    blocker,
    next_resume_at_us: null,
  },
  members: [],
  has_more: false,
  next_member: null,
  omitted_members: 0,
});

export const REVISION_CONFLICT = 'Serialization error: Tracking: revision conflict; read the item again';

export function agentWith(messageId: string, blocks: unknown[], sequenceId = 1): Message {
  return {
    message_id: messageId,
    sequence_id: sequenceId,
    conversation_id: 'c1',
    message_type: 'agent',
    event_presentation: null,
    content: blocks,
    created_at: '2026-10-12T00:00:00Z',
  } as unknown as Message;
}

export function resultMessage(toolUseId: string, body: unknown, opts: { isError?: boolean } = {}): Message {
  const text = typeof body === 'string' ? body : JSON.stringify(body);
  return {
    message_id: `r-${toolUseId}`,
    sequence_id: 2,
    conversation_id: 'c1',
    message_type: 'tool',
    event_presentation: null,
    content: { tool_use_id: toolUseId, content: opts.isError ? undefined : text, error: opts.isError ? text : undefined, is_error: opts.isError ?? false },
  } as unknown as Message;
}
