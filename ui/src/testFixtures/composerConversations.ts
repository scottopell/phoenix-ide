import type { ProductConversationListRow } from '../api';

export const RELEASE_CONVERSATION_ID = 'bf172730-a14f-4ff3-8594-4238467862fb';

export function composerConversation(id: string, title: string): ProductConversationListRow {
  return {
    product_conversation_id: id,
    canonical_route: `/c/${id}`,
    canonical_root: { transcript_row_id: `root-${id}`, slug: null, title },
    latest_transcript_row_id: `continued-${id}`,
    lifecycle: { state: 'open', close_action: { availability: 'available' } },
    updated_at: '2026-01-01T00:00:00Z',
    presentation: { kind: 'state', display_name: title, presentation_mode: 'idle' },
    read_state: { state: 'read' },
    cached_pr: null,
    monitored: false,
    question_with_coordinator_since: null,
    attention: null,
    work_in_flight: false,
  };
}
