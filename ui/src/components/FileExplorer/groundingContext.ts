import type { Conversation } from '../../api';

export type GroundingContext =
  | { kind: 'ordinary' }
  | { kind: 'project_member'; memberId: string }
  | { kind: 'project_unavailable' }
  | { kind: 'coordinator_home'; workScopeId: string | null };

export const ORDINARY_GROUNDING: GroundingContext = { kind: 'ordinary' };

export function conversationGroundingContext(
  conversation: Pick<Conversation, 'runtime_role' | 'work_scope_id' | 'chat_input_mode' | 'id'> | null,
  coordinatorRoute = false,
): GroundingContext {
  if (coordinatorRoute || conversation?.runtime_role === 'coordinator') {
    return { kind: 'coordinator_home', workScopeId: conversation?.work_scope_id ?? null };
  }
  if (conversation?.chat_input_mode === 'unavailable') return { kind: 'project_unavailable' };
  if (conversation?.chat_input_mode === 'managed_literal_text') {
    return { kind: 'project_member', memberId: conversation.id };
  }
  return ORDINARY_GROUNDING;
}

export function gateProjectGrounding(
  grounding: GroundingContext,
  readiness: { conversationId: string | null; confirmedLive: boolean },
): GroundingContext {
  if (grounding.kind === 'project_member'
    && (!readiness.confirmedLive || readiness.conversationId !== grounding.memberId)) {
    return { kind: 'project_unavailable' };
  }
  return grounding;
}
