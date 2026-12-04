import { describe, expect, it } from 'vitest';
import { COMPACT_STATE_LABEL_MAX_CHARS, formatGitShaForDisplay, getCompactStateDescription, getStateDescription, parseConversationState, isAgentWorking } from './utils';
import { isTerminalConversationState } from './api';
import type { ConvStateKind } from './generated/ConvStateKind';

describe('formatGitShaForDisplay', () => {
  it('shows a 12-character prefix for a full commit SHA', () => {
    expect(formatGitShaForDisplay('0123456789abcdef0123456789abcdef01234567'))
      .toBe('0123456789ab');
  });

  it('preserves the dirty marker after abbreviating the commit SHA', () => {
    expect(formatGitShaForDisplay('0123456789abcdef0123456789abcdef01234567-dirty'))
      .toBe('0123456789ab-dirty');
  });

  it.each(['unknown', 'abc123', 'abc123-dirty', 'unknown-build-identity', 'ABCDEF0123456789ABCDEF0123456789ABCDEF01'])(
    'leaves the fallback value %s intact',
    (gitSha) => {
      expect(formatGitShaForDisplay(gitSha)).toBe(gitSha);
    },
  );
});

describe('tool activity descriptions', () => {
  it.each([
    ['bash', 0, 'bash (pending)'],
    ['bash', 2, '3 tools pending'],
    ['', 0, 'tool (pending)'],
    ['', 1, '2 tools pending'],
  ])('preserves the tool name %s with %i queued calls', (name, count, expected) => {
    const tool = { id: 'active', name, input: {} };
    expect(getStateDescription({
      type: 'tool_executing', current_tool: tool, remaining_tools: Array.from({ length: count }, () => tool),
    })).toBe(expected);
  });

  it('keeps cancellation independent of the tool name', () => {
    expect(getStateDescription({ type: 'cancelling_tool', tool_use_id: 'active', skipped_tools: [] }))
      .toBe('cancelling...');
  });
});

describe('parseConversationState', () => {
  it('keeps an absent continuation summary distinct from an empty one', () => {
    expect(parseConversationState({ type: 'context_exhausted' })).toEqual({ type: 'context_exhausted' });
    expect('summary' in parseConversationState({ type: 'context_exhausted' })).toBe(false);
    expect(parseConversationState({ type: 'context_exhausted', summary: '' })).toEqual({ type: 'context_exhausted', summary: '' });
  });
});

describe('every state the server sends', () => {
  // Keyed by the generated type: a state added in Rust fails to compile here.
  const sent: Record<ConvStateKind, Record<string, unknown>> = {
    idle: {}, terminal: {}, completed: { result: 'done' },
    failed: { error: 'could not finish', error_kind: 'sub_agent_error' },
    llm_requesting: { attempt: 1 }, awaiting_continuation: { request: { operation_id: 'op', attempt: 1 } },
    server_overload_retrying: { attempt: 1, max_attempts: 5, target: 'ordinary', retry_at: null },
    seeded_llm_requesting: { seed_message_id: 'seed', attempt: 1 },
    tool_executing: { current_tool: { id: 't' }, remaining_tools: [], completed_results: [] },
    cancelling_tool: { tool_use_id: 't', skipped_tools: [], completed_results: [] },
    awaiting_sub_agents: { pending: [], completed_results: [] }, cancelling_sub_agents: { pending: [] },
    error: { message: 'm', error_kind: 'server_error' },
    recoverable_continuation_failure: {
      failure: { message: 'm', error_kind: 'server_error', request: { operation_id: 'op', attempt: 1 } },
    },
    awaiting_recovery: { message: 'm', recovery_kind: 'credential', resume: { type: 'conversation_turn' } },
    awaiting_task_approval: { task_file: 'f', title: 't', priority: 'p1', plan: 'p' },
    awaiting_user_response: { questions: [] }, context_exhausted: { summary: 's' },
    handed_off: { successor_conv_id: 'next' }, provisioning: { job_id: 'j', prompt: null },
    creation_failed: { job_id: 'j', error: 'e' }, creation_cancelled: { job_id: 'j' },
  };

  it.each(Object.entries(sent))('decodes %s', (type, fields) => {
    const state = parseConversationState({ type, ...fields });
    expect(state.type).toBe(type);
    expect(getStateDescription(state)).not.toBe('');
    expect(getCompactStateDescription(state).length).toBeLessThanOrEqual(COMPACT_STATE_LABEL_MAX_CHARS);
  });

  it('treats an ended sub-agent as ended, and keeps why it failed', () => {
    for (const type of ['completed', 'failed'] as const) {
      const state = parseConversationState({ type, ...sent[type] });
      expect(isAgentWorking(state)).toBe(false);
      expect(isTerminalConversationState(state)).toBe(true);
    }
    expect(parseConversationState({ type: 'failed', ...sent.failed })).toEqual({ type: 'failed', message: 'could not finish' });
  });
});
