import { describe, expect, it } from 'vitest';
import { conversationGroundingContext, gateProjectGrounding } from './groundingContext';
import type { Conversation } from '../../api';

describe('authoritative conversation grounding', () => {
  it('uses explicit serialized attached scope, never routing key as an execution identity', () => {
    const home = { runtime_role: 'coordinator', work_scope_id: 'owned', work_scope_key: 'coordinator' } as Conversation;
    expect(conversationGroundingContext(home)).toEqual({kind: 'coordinator_home', workScopeId: 'owned'});
    expect(conversationGroundingContext({id: 'home', runtime_role: 'coordinator'})).toEqual({kind:'coordinator_home',workScopeId:null});
  });
  it('never treats an unavailable Project as ordinary or mounts it even if live', () => {
    const grounding = conversationGroundingContext({ id: 'member', chat_input_mode: 'unavailable' });
    expect(gateProjectGrounding(grounding, { conversationId: 'member', confirmedLive: true }))
      .toEqual({ kind: 'project_unavailable' });
  });
  it('requires live confirmation for the exact Project member and revokes it when readiness changes', () => {
    const grounding = conversationGroundingContext({ id: 'member', chat_input_mode: 'managed_literal_text' });
    expect(gateProjectGrounding(grounding, { conversationId: 'member', confirmedLive: true }))
      .toEqual({ kind: 'project_member', memberId: 'member' });
    for (const readiness of [
      { conversationId: 'member', confirmedLive: false },
      { conversationId: 'other', confirmedLive: true },
      { conversationId: null, confirmedLive: false },
    ]) {
      expect(gateProjectGrounding(grounding, readiness)).toEqual({ kind: 'project_unavailable' });
      expect(gateProjectGrounding({ kind: 'ordinary' }, readiness)).toEqual({ kind: 'ordinary' });
    }
  });
  it('handles Coordinator route before snapshot and keeps ordinary scope separate', () => {
    expect(conversationGroundingContext(null,true).kind).toBe('coordinator_home');
    expect(conversationGroundingContext({runtime_role:'user'} as Conversation)).toEqual({kind:'ordinary'});
  });
});
