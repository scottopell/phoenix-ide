import { describe, expect, it } from 'vitest';
import type { SubAgentActivityView } from '../conversation/atom';
import { formatSubAgentLiveStatus } from './subAgentLiveStatus';

const T0 = Date.parse('2026-06-01T12:00:00.000Z');

function activity(overrides: Partial<SubAgentActivityView> = {}): SubAgentActivityView {
  return {
    agentId: 'run-1',
    childId: 'child-1',
    state: 'llm_requesting',
    tool: null,
    stateUpdatedAt: T0,
    retry: null,
    reconnect: null,
    ...overrides,
  };
}

describe('formatSubAgentLiveStatus', () => {
  it('counts down to the next attempt while backing off', () => {
    const a = activity({
      retry: { attempt: 2, maxAttempts: 3, reason: 'server_error', retryAt: T0 + 3_000 },
    });
    expect(formatSubAgentLiveStatus(a, T0)).toBe('retry 2/3 server error in 3s');
    expect(formatSubAgentLiveStatus(a, T0 + 2_100)).toBe('retry 2/3 server error in 1s');
  });

  it('shows the in-flight retry attempt and time since it started', () => {
    const a = activity({
      retry: { attempt: 2, maxAttempts: 3, reason: 'server_error', retryAt: T0 },
    });
    expect(formatSubAgentLiveStatus(a, T0)).toBe('attempt 2/3 (server error) · 0s');
    expect(formatSubAgentLiveStatus(a, T0 + 250_000)).toBe('attempt 2/3 (server error) · 4m 10s');
  });

  it('uses the shared retry reason text', () => {
    const a = activity({
      retry: { attempt: 3, maxAttempts: 5, reason: 'server_overloaded', retryAt: T0 + 61_000 },
    });
    expect(formatSubAgentLiveStatus(a, T0)).toBe('retry 3/5 model overloaded in 1m 1s');
  });

  it('shows a bounded countdown while reconnecting to the credential source', () => {
    const a = activity({
      state: 'awaiting_recovery',
      reconnect: { deadlineAt: T0 + 600_000 },
    });
    expect(formatSubAgentLiveStatus(a, T0)).toBe('reconnecting · gives up in 10m');
    expect(formatSubAgentLiveStatus(a, T0 + 590_500)).toBe('reconnecting · gives up in 10s');
    expect(formatSubAgentLiveStatus(a, T0 + 600_000)).toBe('reconnecting · giving up');
  });

  it('shows the compact phase and time in phase without a retry', () => {
    expect(formatSubAgentLiveStatus(activity(), T0 + 42_000)).toBe('model wait · 42s');
    expect(formatSubAgentLiveStatus(activity({ state: 'awaiting_sub_agents' }), T0 + 3_000)).toBe('sub-agents · 3s');
  });

  it('names the running tool while the child executes tools', () => {
    const tool = activity({ state: 'tool_executing', tool: 'bash' });
    expect(formatSubAgentLiveStatus(tool, T0 + 12_000)).toBe('running bash · 12s');
  });

  it('falls back to the compact kind label when no tool is named', () => {
    const tool = activity({ state: 'tool_executing', tool: null });
    expect(formatSubAgentLiveStatus(tool, T0 + 12_000)).toBe('tools pending · 12s');
  });

  it('clamps negative elapsed (client clock behind server) to 0s', () => {
    expect(formatSubAgentLiveStatus(activity(), T0 - 5_000)).toBe('model wait · 0s');
  });

  it('drops the elapsed suffix when the timestamp is unparseable', () => {
    expect(formatSubAgentLiveStatus(activity({ stateUpdatedAt: Number.NaN }), T0)).toBe('model wait');
  });
});
