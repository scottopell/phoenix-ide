import { bashLaunchOutcomes, bashLaunchReleaseUnknown } from '../testFixtures/bashLaunchOutcomes';
import { describe, expect, it } from 'vitest';
import type { Message } from '../api';
import { deriveToolStripItems } from './agentTurnToolStrip';
import { groupTrackingLookups } from './trackingToolSummary';
import {
  agentWith, coverage as coveragePayload, ITEM_ID, readDetail, receipt, resultMessage, REVISION_CONFLICT, trackingInput,
} from '../testFixtures/trackingTool';
import { isSignificantText, SIGNIFICANCE_THRESHOLD } from '../hooks/useDensity';
import { coordinatorManagementCalls, type CoordinatorFixtureCall } from '../fixtures/toolResults/coordinatorManagement';

function agentMessage(content: unknown): Message {
  return {
    event_presentation: null,
    message_id: 'm1',
    message_type: 'agent',
    content,
  } as unknown as Message;
}

function toolResult(toolUseId: string, opts: { isError?: boolean; content?: string } = {}): Message {
  return {
    event_presentation: null,
    message_id: `r-${toolUseId}`,
    message_type: 'tool',
    content: {
      tool_use_id: toolUseId,
      content: opts.content ?? 'ok',
      is_error: opts.isError ?? false,
    },
  } as unknown as Message;
}

describe('deriveToolStripItems', () => {
  it('preserves launch-release-unknown semantics and handle in the compact card', () => {
    const msg = agentMessage([{ type: 'tool_use', id: 'release-unknown', name: 'bash', input: { cmd: 'side-effecting-command' } }]);
    const result = toolResult('release-unknown', { isError: true, content: JSON.stringify(bashLaunchReleaseUnknown) });
    const [item] = deriveToolStripItems(msg, new Map([['release-unknown', result]]));
    expect(item?.finalStatus).toContain('outcome uncertain');
    expect(item?.finalStatus).toContain('do not automatically retry');
    expect(item?.finalStatus).toContain('bash-handle-42');
  });

  it('emits one item per non-think tool_use block, in document order', () => {
    const msg = agentMessage([
      { type: 'text', text: 'hello' },
      { type: 'tool_use', id: 't1', name: 'bash' },
      { type: 'tool_use', id: 't2', name: 'patch' },
      { type: 'tool_use', id: 't3', name: 'bash' },
    ]);
    const items = deriveToolStripItems(msg, new Map());
    expect(items.map((i) => i.name)).toEqual(['bash', 'patch', 'bash']);
    expect(items.map((i) => i.toolId)).toEqual(['t1', 't2', 't3']);
  });

  it('excludes think blocks', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 'k1', name: 'think' },
      { type: 'tool_use', id: 't1', name: 'bash' },
    ]);
    const items = deriveToolStripItems(msg, new Map());
    expect(items).toHaveLength(1);
    expect(items[0]?.name).toBe('bash');
  });

  it('flags sub-agent launches distinctly', () => {
    const msg = agentMessage([{ type: 'tool_use', id: 's1', name: 'spawn_agents' }]);
    const items = deriveToolStripItems(msg, new Map());
    expect(items[0]?.isSubAgent).toBe(true);
  });

  it('reports result presence and error state from the paired result map', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 't1', name: 'bash' },
      { type: 'tool_use', id: 't2', name: 'bash' },
      { type: 'tool_use', id: 't3', name: 'bash' },
    ]);
    const results = new Map<string, Message>([
      ['t1', toolResult('t1')],
      ['t2', toolResult('t2', { isError: true })],
    ]);
    const items = deriveToolStripItems(msg, results);
    expect(items[0]).toMatchObject({ hasResult: true, isError: false });
    expect(items[1]).toMatchObject({ hasResult: true, isError: true });
    expect(items[2]).toMatchObject({ hasResult: false, isError: false });
  });

  it('adds input summaries that distinguish repeated search and read_file tools', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 's1', name: 'search', input: { pattern: 'compact|Tool|tool', path: 'ui/src', include: '*.tsx' } },
      { type: 'tool_use', id: 'r1', name: 'read_file', input: { path: 'ui/src/components/MessageComponents.tsx', offset: 711, limit: 40 } },
      { type: 'tool_use', id: 'r2', name: 'read_file', input: { path: 'ui/src/components/agentTurnToolStrip.ts' } },
    ]);

    const items = deriveToolStripItems(msg, new Map());

    expect(items.map((item) => item.inputSummary)).toEqual([
      'compact|Tool|tool in ui/src (*.tsx)',
      'ui/src/components/MessageComponents.tsx:711-750',
      'ui/src/components/agentTurnToolStrip.ts',
    ]);
  });

  it('adds cheap result summaries for search, read_file, and bash', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 's1', name: 'search', input: { pattern: 'x' } },
      { type: 'tool_use', id: 'r1', name: 'read_file', input: { path: 'README.md' } },
      { type: 'tool_use', id: 'b1', name: 'bash', input: { op: 'run', cmd: './dev.py check' } },
    ]);
    const results = new Map<string, Message>([
      ['s1', toolResult('s1', { content: 'a.ts:1: one\na.ts:2: two\nb.ts:3: three' })],
      ['r1', toolResult('r1', { content: 'line one\nline two' })],
      ['b1', toolResult('b1', { content: JSON.stringify({ status: 'exited', exit_code: 0, lines: [] }) })],
    ]);

    const items = deriveToolStripItems(msg, results);

    expect(items.map((item) => item.resultSummary)).toEqual([
      '3 matches in 2 files',
      '2 lines',
      'exited 0',
    ]);
    expect(items[2]).toMatchObject({
      commandIdentity: './dev.py check',
      finalStatus: 'exit 0',
      outputTail: null,
    });
  });

  it('derives compact bash identity, final status+duration, and bounded output tail from structured results', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 'b1', name: 'bash', input: { op: 'wait', handle: 'b-22', wait_seconds: 5 } },
      { type: 'tool_use', id: 'b2', name: 'bash', input: { op: 'run', cmd: 'pnpm vitest run ui/src/components/MessageComponents.test.tsx' } },
    ]);
    const results = new Map<string, Message>([
      ['b1', toolResult('b1', {
        content: JSON.stringify({
          status: 'exited',
          exit_code: 0,
          duration_ms: 1840,
          lines: [
            { offset: 1, bytes: ' ✓ src/components/MessageComponents.test.tsx (68 tests)' },
            { offset: 2, bytes: ' Test Files  1 passed' },
          ],
        }),
      })],
      ['b2', toolResult('b2', {
        content: JSON.stringify({
          status: 'kill_pending_kernel',
          lines: [
            { offset: 1, bytes: 'first line' },
            { offset: 2, bytes: 'second line with a lot of detail that should still be bounded when summarized into the compact card tail' },
            { offset: 3, bytes: 'third line' },
          ],
        }),
      })],
    ]);

    const items = deriveToolStripItems(msg, results);

    expect(items[0]).toMatchObject({
      commandIdentity: 'wait b-22',
      finalStatus: 'exit 0 · 1.8s',
      outputTail: '✓ src/components/MessageComponents.test.tsx (68 tests) · Test Files 1 passed',
    });
    expect(items[1]?.commandIdentity).toBe('pnpm vitest run ui/src/components/MessageComponents.test.tsx');
    expect(items[1]?.finalStatus).toBe('kill pending');
    expect(items[1]?.outputTail?.length).toBeLessThanOrEqual(140);
    expect(items[1]?.outputTail).toContain('second line');
    expect(items[1]?.outputTail).toContain('third line');
  });

  it('includes partial-line and truncation affordances in compact bash tails', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 'b1', name: 'bash', input: { op: 'wait', handle: 'b-9', wait_seconds: 5 } },
    ]);
    const results = new Map<string, Message>([
      ['b1', toolResult('b1', {
        content: JSON.stringify({
          status: 'still_running',
          waited_ms: 1200,
          truncated_before: true,
          lines: [{ offset: 7, bytes: 'settled line' }],
          partial: 'compiling final chunk',
        }),
      })],
    ]);

    const items = deriveToolStripItems(msg, results);

    expect(items[0]?.outputTail).toContain('… settled line');
    expect(items[0]?.outputTail).toContain('compiling final chunk …');
  });

  it('uses a scalar fallback for unknown tools instead of name-only rendering', () => {
    const msg = agentMessage([
      { type: 'tool_use', id: 'u1', name: 'future_tool', input: { target: 'alpha', nested: { ignored: true } } },
    ]);

    const items = deriveToolStripItems(msg, new Map());

    expect(items[0]).toMatchObject({ name: 'future_tool', inputSummary: 'target: alpha' });
  });

  it('returns empty for a turn with no tool blocks', () => {
    const msg = agentMessage([{ type: 'text', text: 'just prose' }]);
    expect(deriveToolStripItems(msg, new Map())).toEqual([]);
  });
});

describe('isSignificantText', () => {
  it('treats text at or above the threshold as significant', () => {
    expect(isSignificantText('a'.repeat(SIGNIFICANCE_THRESHOLD))).toBe(true);
    expect(isSignificantText('a'.repeat(SIGNIFICANCE_THRESHOLD + 50))).toBe(true);
  });

  it('treats text below the threshold as insignificant', () => {
    expect(isSignificantText('a'.repeat(SIGNIFICANCE_THRESHOLD - 1))).toBe(false);
    expect(isSignificantText('short reply')).toBe(false);
  });

  it('pins the default threshold at 280 characters', () => {
    expect(SIGNIFICANCE_THRESHOLD).toBe(280);
  });
});

it.each(bashLaunchOutcomes)('keeps compact launch uncertainty visible for $status / $launch_error', (response) => {
  const msg = agentMessage([{ type: 'tool_use', id: 'launch', name: 'bash', input: { cmd: response.cmd } }]);
  const [item] = deriveToolStripItems(msg, new Map([
    ['launch', toolResult('launch', { content: JSON.stringify(response), isError: response.status === 'outcome_unknown' })],
  ]));
  expect(item?.finalStatus).toContain('no handle');
  expect(item?.finalStatus).toContain('descendants unverified');
  expect(item?.finalStatus).toContain('output incomplete');
  expect(item?.outputTail).toBe('retained-tail');
  if (response.status === 'outcome_unknown') {
    expect(item?.finalStatus).toContain('do not automatically retry');
    expect(item?.finalStatus).not.toContain('exit ');
  }
});

describe('Coordinator conversation-management compact summaries', () => {
  function itemFor(call: CoordinatorFixtureCall, withResult = true) {
    const msg = agentMessage([{ type: 'tool_use', id: call.id, name: call.name, input: call.input }]);
    const result = { ...toolResult(call.id, { isError: call.isError ?? false, content: call.result }), display_data: call.displayData } as Message;
    return deriveToolStripItems(msg, withResult ? new Map([[call.id, result]]) : new Map())[0]!;
  }

  it('summarizes inspect and decide results instead of leading with an instance UUID', () => {
    const inspect = itemFor(coordinatorManagementCalls.inspectPendingRemote);
    expect(inspect.resultSummary).toBe('Fix login redirect · P1 · pending · tasks/01234-p1-ready--fix-login-redirect.md · on peer 3f2a9c1b');
    expect(inspect.inputSummary).toBe('Inspect plan · conversation 7c1d0e52 · on peer 3f2a9c1b');
    expect(inspect.inputSummary).not.toContain('3f2a9c1b-5d4e');
    const decide = itemFor(coordinatorManagementCalls.decideStale);
    expect(decide.resultSummary).toBe('Approve · Stale · conversation 7c1d0e52');
  });

  it('summarizes a federated send receipt', () => {
    const item = itemFor(coordinatorManagementCalls.sendRemoteQueued);
    expect(item.resultSummary).toMatch(/^Queued → conversation 7c1d0e52 · on staging-box · "Please rebase/);
  });

  it('uses the request-derived summary while the call is in flight', () => {
    const item = itemFor(coordinatorManagementCalls.createAccepted, false);
    expect(item.hasResult).toBe(false);
    expect(item.resultSummary).toBeNull();
    expect(item.inputSummary).toBe('Create · /home/dev/projects/phoenix-ide · Use this checkout');
  });

  it('falls back to the request summary for error and unrecognized results', () => {
    const failed = itemFor(coordinatorManagementCalls.sendRemoteError);
    expect(failed.isError).toBe(true);
    expect(failed.resultSummary).toBeNull();
    expect(failed.inputSummary).toMatch(/^→ @conv:7c1d0e52 · on staging-box/);
    const cleared = itemFor({ ...coordinatorManagementCalls.listRemote, result: '' });
    expect(cleared.resultSummary).toBeNull();
    expect(cleared.inputSummary).toBe('List watches · on staging-box');
  });

  it('covers every conversation-management tool without a raw JSON summary', () => {
    for (const call of Object.values(coordinatorManagementCalls)) {
      const item = itemFor(call);
      expect(`${item.resultSummary ?? item.inputSummary}`, call.id).not.toMatch(/^[{["]/);
      expect(`${item.resultSummary ?? item.inputSummary}`, call.id).not.toContain('3f2a9c1b-5d4e');
    }
  });
});

describe('deriveToolStripItems — tracking', () => {
  const useBlock = (id: string, request: Record<string, unknown>) => ({ type: 'tool_use', id, name: 'tracking', input: trackingInput(request) });

  it('keeps a queued remote send separate between tracking lookups in the same turn', () => {
    const send = coordinatorManagementCalls.sendRemoteQueued;
    const msg = agentMessage([
      useBlock('read', { op: 'read', id: ITEM_ID }),
      useBlock('coverage', { op: 'coverage' }),
      { type: 'tool_use', id: send.id, name: send.name, input: send.input },
      useBlock('again', { op: 'read', id: ITEM_ID }),
    ]);
    const items = deriveToolStripItems(msg, new Map([
      ['read', resultMessage('read', readDetail())],
      ['coverage', resultMessage('coverage', coveragePayload())],
      [send.id, toolResult(send.id, { content: send.result })],
      ['again', resultMessage('again', readDetail())],
    ]));
    const entries = groupTrackingLookups(items, (item) => item.toolId);
    expect(entries.map((entry) => entry.kind)).toEqual(['group', 'item', 'item']);
    expect(items[2]?.resultSummary).toMatch(/^Queued → conversation 7c1d0e52 · on staging-box/);
    expect(items[3]?.inputSummary).toContain('Ship the tracking card');
  });

  it('summarizes in plain language with result-derived titles and no bare uuid', () => {
    const msg = agentWith('m-track', [
      useBlock('t-read', { op: 'read', id: ITEM_ID, after_evidence_ordinal: 0 }),
      useBlock('t-retire', { op: 'retire', id: ITEM_ID, expected_revision: 4, disposition: 'resolved', reason: 'done' }),
      useBlock('t-cov', { op: 'coverage' }),
    ]);
    const results = new Map([
      ['t-read', resultMessage('t-read', readDetail())],
      ['t-retire', resultMessage('t-retire', receipt())],
      ['t-cov', resultMessage('t-cov', coveragePayload())],
    ]);
    const items = deriveToolStripItems(msg, results);
    expect(items.map((i) => i.name)).toEqual(['tracking', 'tracking', 'tracking']);
    expect(items.map((i) => i.inputSummary)).toEqual([
      'Read tracking item · Ship the tracking card · rev 4',
      // title borrowed from the sibling read in the same message
      'Retired tracking item · Ship the tracking card · resolved · applied',
      'Checked tracking coverage · no blockers · all covered',
    ]);
    for (const item of items) expect(item.inputSummary).not.toContain(ITEM_ID);
    expect(items.every((i) => !i.isError && i.hasResult)).toBe(true);
    expect(items.map((i) => i.tracking?.groupable)).toEqual([true, false, true]);
  });

  it('uses caller-supplied title hints (group scope) and the short-id fallback', () => {
    const msg = agentWith('m-retire', [useBlock('t1', { op: 'reopen', id: ITEM_ID, expected_revision: 4, evidence: [] })]);
    const results = new Map([['t1', resultMessage('t1', receipt())]]);
    expect(deriveToolStripItems(msg, results)[0]?.inputSummary).toBe('Reopened tracking item · item 3f9a1c2e · applied');
    const hinted = deriveToolStripItems(msg, results, {}, undefined, new Map([[ITEM_ID, 'Earlier read title']]));
    expect(hinted[0]?.inputSummary).toBe('Reopened tracking item · Earlier read title · applied');
  });

  it('keeps conflicts as errors with a human summary', () => {
    const msg = agentWith('m-conflict', [useBlock('t1', { op: 'update', id: ITEM_ID, expected_revision: 3, kind: 'bookmark', title: 'Title', note: '', resumption: '', reviewed_evidence_ordinal: 0, references: [] })]);
    const [item] = deriveToolStripItems(msg, new Map([['t1', resultMessage('t1', REVISION_CONFLICT, { isError: true })]]));
    expect(item?.isError).toBe(true);
    expect(item?.inputSummary).toBe('Update failed · Title · Revision conflict — reread needed');
    expect(item?.tracking?.groupable).toBe(false);
  });

  it('does not touch other tools and survives a missing result', () => {
    const msg = agentWith('m-mixed', [{ type: 'tool_use', id: 'k', name: 'read_file', input: { path: 'a.md' } }, useBlock('t1', { op: 'read', id: ITEM_ID })]);
    const [other, tracking] = deriveToolStripItems(msg, new Map());
    expect(other?.tracking).toBeUndefined();
    expect(other?.inputSummary).toBe('a.md');
    expect(tracking?.hasResult).toBe(false);
    expect(tracking?.inputSummary).toBe('Reading tracking item · item 3f9a1c2e');
  });
});
