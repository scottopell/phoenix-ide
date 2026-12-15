import { describe, expect, it } from 'vitest';
import { coordinatorManagementCalls as calls, type CoordinatorFixtureCall } from '../fixtures/toolResults/coordinatorManagement';
import {
  formatCoordinatorToolInputDisplay,
  parseCoordinatorToolResult,
  peerLabel,
  safeNavigation,
  summarizeCoordinatorToolInput,
  summarizeCoordinatorToolResult,
} from './coordinatorToolSummary';

function resultSummary(call: CoordinatorFixtureCall): string | null {
  return summarizeCoordinatorToolResult(call.name, call.input, call.result, { isError: call.isError, displayData: call.displayData });
}

const PEER_ID = '3f2a9c1b-5d4e-4f60-8a71-0b9c2d3e4f50';

describe('peerLabel', () => {
  it('prefers a saved name, abbreviates a UUID, and treats local as no peer', () => {
    expect(peerLabel('staging-box')).toEqual({ label: 'staging-box', full: 'staging-box' });
    expect(peerLabel(PEER_ID)).toEqual({ label: 'peer 3f2a9c1b', full: PEER_ID });
    expect(peerLabel('local', PEER_ID)).toBeNull();
    expect(peerLabel(undefined)).toBeNull();
    expect(peerLabel(null)).toBeNull();
    expect(peerLabel(undefined, PEER_ID)?.label).toBe('peer 3f2a9c1b');
  });
});

describe('safeNavigation', () => {
  it.each([
    ['javascript:alert(1)', false],
    ['JaVaScRiPt:alert(1)', false],
    ['data:text/html,<script>alert(1)</script>', false],
    ['//evil.example/c/x', true],
    ['/c/', true],
    ['/settings', true],
    ['https://user:pw@peer.example/c/x', false],
    ['https://peer.example/c/x y', false],
    ['https://peer.example/c/x\n', false],
    ['ftp://peer.example/c/x', false],
    ['', false],
    ['https://', false],
  ])('rejects %j', (value, allowInternal) => {
    expect(safeNavigation(value, allowInternal)).toBeNull();
  });

  it('accepts app-relative conversation paths only when internal links are allowed', () => {
    expect(safeNavigation('/c/abc?source_transcript=abc', true)).toEqual({ kind: 'internal', to: '/c/abc?source_transcript=abc' });
    expect(safeNavigation('/c/abc', false)).toBeNull();
  });

  it('accepts http and https peer URLs', () => {
    expect(safeNavigation('https://peer.example.test:8031/c/abc', false)).toEqual({
      kind: 'external', href: 'https://peer.example.test:8031/c/abc', host: 'peer.example.test:8031',
    });
    expect(safeNavigation('http://10.0.0.5:8031/c/abc', false)?.kind).toBe('external');
  });
});

describe('compact result summaries', () => {
  it.each([
    [calls.inspectPendingRemote, 'Fix login redirect · P1 · pending · tasks/01234-p1-ready--fix-login-redirect.md · on peer 3f2a9c1b'],
    [calls.inspectPendingLocal, 'Tidy config loading · P2 · pending · tasks/01300-p2-ready--tidy-config.md'],
    [calls.inspectNotPending, 'Not waiting on a plan · idle · on staging-box'],
    [calls.inspectWithheld, 'Plan withheld · The plan contains text shaped like a credential. · on staging-box'],
    [calls.decideApproveApplied, 'Approved · Applied · conversation 7c1d0e52'],
    [calls.decideRequestChangesRemote, 'Requested changes · Applied · "Please split the migration into its own task and k…" · conversation 7c1d0e52 · on staging-box'],
    [calls.decideReplayed, 'Rejected · Replayed · conversation 7c1d0e52'],
    [calls.decideStale, 'Approve · Stale · conversation 7c1d0e52'],
    [calls.decideStaleTranscript, 'Approve · Stale · conversation 7c1d0e52'],
    [calls.decideNotPending, 'Approve · Not pending · conversation 7c1d0e52'],
    [calls.decideConflict, 'Approve · Conflicting · conversation 7c1d0e52'],
    [calls.decideConflictReused, 'Approve · Conflicting · conversation 7c1d0e52'],
    [calls.decideRefused, 'Approve · Refused · conversation 7c1d0e52'],
    [calls.sendLocalDelivered, 'Delivered → Migration review · "Please rebase onto main before the review; the mig…"'],
    [calls.sendRemoteDelivered, 'Delivered → conversation 7c1d0e52 · on peer 3f2a9c1b · "Please rebase onto main before the review; the mig…"'],
    [calls.sendRemoteQueued, 'Queued → conversation 7c1d0e52 · on staging-box · "Please rebase onto main before the review; the mig…"'],
    [calls.sendRemoteDuplicate, 'Delivered (duplicate) → conversation 7c1d0e52 · on staging-box · "Please rebase onto main before the review; the mig…"'],
    [calls.sendRemoteRejected, 'Rejected → conversation 7c1d0e52 · on staging-box · "Please rebase onto main before the review; the mig…" · target_unavailable'],
    [calls.answerRemote, 'Answered · "Which database should the migration targ…" → "Postgres" (+1 more) · on staging-box'],
    [calls.answerLocal, 'Answered · "Ship today?" → "Yes"'],
    [calls.answerStale, 'Stale request · "Ship today?" → "Yes" · on staging-box · Current request: req-41'],
    [calls.watchLocal, 'Watching · Migration review · Idle'],
    [calls.watchRemote, 'Watching 7c1d0e52 · terminal_and_waits_v2 · active · on staging-box'],
    [calls.unwatchLocal, 'Watch ended'],
    [calls.unwatchRemote, 'Stopped locally; remote not confirmed · 7c1d0e52 · on staging-box'],
    [calls.listLocal, 'Watching · Migration review · Idle'],
    [calls.listRemote, '2 watches+ · on staging-box · more pages'],
    [calls.createAccepted, 'Create · /home/dev/projects/phoenix-ide · Use this checkout · Accepted'],
    [calls.createRead, 'Creation · Published · Published · objective running'],
    [calls.renameApplied, 'Rename → "Renderer overflow audit" · Applied'],
    [calls.continueAccepted, 'Continue · renderer-audit-2 · Continued'],
  ] as Array<[CoordinatorFixtureCall, string]>)('summarizes #%#', (call, expected) => {
    expect(resultSummary(call), call.id).toBe(expected);
  });

  it('never leads with a bare instance UUID', () => {
    for (const call of Object.values(calls)) {
      const summary = resultSummary(call) ?? summarizeCoordinatorToolInput(call.name, call.input) ?? '';
      expect(summary).not.toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-/i);
      expect(summary).not.toContain(PEER_ID);
    }
  });

  it('declines errors, plain text, and unexpected shapes so the raw rendering stays', () => {
    expect(resultSummary(calls.sendRemoteError)).toBeNull();
    for (const name of ['inspect_task_proposal', 'decide_task_proposal', 'send_conversation_message', 'answer_conversation_question', 'watch_conversation', 'unwatch_conversation', 'list_watched_conversations', 'create_conversation', 'rename_conversation', 'continue_conversation']) {
      for (const text of ['', 'plain text failure', '{', '[]', '[1,2]', 'null', '"x"', '42', '{}', '{"outcome":{"nested":true}}', '{"state":"pending"}', '{"status":12}']) {
        const parsed = parseCoordinatorToolResult(name, {}, text);
        if (name === 'list_watched_conversations' && text === '[]') {
          expect(parsed).toMatchObject({ shape: 'local_list', watches: [] });
        } else {
          expect(parsed, `${name} ${text}`).toBeNull();
        }
      }
    }
    expect(parseCoordinatorToolResult('bash', {}, '{}')).toBeNull();
  });

  it('does not reinterpret an error result as success even when its text is JSON', () => {
    expect(summarizeCoordinatorToolResult('create_conversation', {}, JSON.stringify({ status: 'error', error: 'boom' }), { isError: true })).toBeNull();
    expect(summarizeCoordinatorToolResult('decide_task_proposal', {}, calls.decideApproveApplied.result, { isError: true })).toBeNull();
  });

  it('keeps a remote list from being read as a local one', () => {
    const view = parseCoordinatorToolResult(calls.listRemote.name, calls.listRemote.input, calls.listRemote.result);
    expect(view).toMatchObject({ kind: 'watch', shape: 'remote_list', hasMore: true });
    const empty = parseCoordinatorToolResult('list_watched_conversations', calls.listRemote.input, '{"subscriptions":[],"has_more":false,"next_cursor":null}');
    expect(empty).toMatchObject({ shape: 'remote_list', rows: [] });
  });

  it('survives hostile and oversized fields', () => {
    const huge = 'x'.repeat(100_000);
    const call = calls.decideRequestChangesRemote;
    const summary = summarizeCoordinatorToolResult(call.name, { ...call.input, decision: { action: 'request_changes', feedback: huge }, instance: huge }, call.result);
    expect(summary).toContain(`"${'x'.repeat(50)}…"`);
    expect(summary!.length).toBeLessThan(300);
    const garbage = { ...calls.sendRemoteDelivered, input: { instance: { not: 'a string' }, message: 42 } };
    expect(summarizeCoordinatorToolResult(garbage.name, garbage.input, garbage.result)).toContain('Delivered');
  });

  it('keeps emoji intact when clipping previews', () => {
    const emoji = '😀'.repeat(200);
    const summary = summarizeCoordinatorToolResult('send_conversation_message', { target: '@conv:abc', message: emoji, message_id: 'm' }, JSON.stringify({ outcome: 'delivered', target: '@conv:abc', conversation_id: 't', message_id: 'm' }));
    expect(summary).not.toMatch(/[\ud800-\udbff](?![\udc00-\udfff])/);
  });
});

describe('task proposal decision inputs', () => {
  const name = 'decide_task_proposal';

  it.each([
    ['legacy', { decision: 'request_changes', feedback: 'tighten scope' }],
    ['nested', { decision: { action: 'request_changes', feedback: 'tighten scope' } }],
  ])('reads %s inputs without changing which result owns the recorded decision', (_, input) => {
    expect(summarizeCoordinatorToolInput(name, input)).toBe('Request changes · "tighten scope"');
    expect(summarizeCoordinatorToolResult(name, input, '{"outcome":"conflict","decision":"reject"}'))
      .toBe('Request changes · Conflicting · "tighten scope"');
    expect(summarizeCoordinatorToolResult(name, input, '{"outcome":"applied"}'))
      .toBe('Requested changes · Applied · "tighten scope"');
    expect(summarizeCoordinatorToolResult(name, input, '{"outcome":"replayed","decision":"reject"}'))
      .toBe('Rejected · Replayed');
  });

  it.each([
    [{ action: 'request_changes', feedback: 'nested' }, 'Request changes', 'nested'],
    [{ action: 'request_changes' }, 'Request changes', null],
    [{ action: 'approve', feedback: 'not for approval' }, 'Approve', null],
    [{ action: 'unknown', feedback: 'not a decision' }, 'Decide', null],
  ] as const)('does not borrow flat feedback for decision %j', (decision, label, feedback) => {
    const input = { decision, feedback: 'flat' };
    expect(summarizeCoordinatorToolInput(name, input)).toBe(feedback ? `${label} · "${feedback}"` : label);
    expect(formatCoordinatorToolInputDisplay(name, input)).toEqual(feedback
      ? { display: `${label}\n${feedback}`, isMultiline: true }
      : { display: label, isMultiline: false });
    expect(parseCoordinatorToolResult(name, input, '{"outcome":"stale"}')).toMatchObject({ feedback });
  });
});

describe('local send receipts', () => {
  it('labels steering and rejected local receipts', () => {
    const queued = JSON.stringify({ outcome: 'queued_as_steering', target: '@conv:abc', conversation_id: 't', message_id: 'm' });
    expect(summarizeCoordinatorToolResult('send_conversation_message', { target: '@conv:abc', message: 'hi' }, queued)).toBe('Queued as steering → @conv:abc · "hi"');
    const rejected = JSON.stringify({ outcome: 'rejected', target: '@transcript:t1', conversation_id: 't1', message_id: 'm', reason_code: 'invalid_state_for_message', message: 'nope' });
    expect(summarizeCoordinatorToolResult('send_conversation_message', { target: '@transcript:t1', message: 'hi' }, rejected)).toBe('Rejected → @transcript:t1 · "hi" · invalid_state_for_message');
  });
});

describe('federated send receipts', () => {
  it('reads disposition, navigation, and rejection details', () => {
    const delivered = parseCoordinatorToolResult(calls.sendRemoteDelivered.name, calls.sendRemoteDelivered.input, calls.sendRemoteDelivered.result);
    expect(delivered).toMatchObject({
      kind: 'send', outcome: 'delivered', duplicate: false, local: null,
      remote: { messageNavigation: { kind: 'peer' }, stableNavigation: { kind: 'peer' } },
    });
    const rejected = parseCoordinatorToolResult(calls.sendRemoteRejected.name, calls.sendRemoteRejected.input, calls.sendRemoteRejected.result);
    expect(rejected).toMatchObject({ outcome: 'rejected', remote: { rejectionCode: 'target_unavailable', rejectionMessage: 'Recipient cannot accept messages in this state' } });
  });

  it('rejects a receipt with an unknown disposition rather than guessing', () => {
    const bad = JSON.stringify({ target: { kind: 'product_conversation', product_conversation_id: 'p' }, receipt: { outcome: 'accepted', acceptance: { disposition: 'teleported' } } });
    expect(parseCoordinatorToolResult('send_conversation_message', {}, bad)).toBeNull();
  });
});

describe('input summaries before a result lands', () => {
  it.each([
    ['inspect_task_proposal', { instance: PEER_ID, product_conversation_id: 'p-1234567890' }, 'Inspect plan · conversation p-1234567890 · on peer 3f2a9c1b'],
    ['decide_task_proposal', { decision: 'approve', product_conversation_id: 'p1' }, 'Approve · conversation p1'],
    ['decide_task_proposal', { decision: { action: 'reject' }, product_conversation_id: 'p1', instance: 'box' }, 'Reject · conversation p1 · on box'],
    ['send_conversation_message', { target: '@conv:abc', message: 'hello', instance: 'box' }, '→ @conv:abc · on box · "hello"'],
    ['answer_conversation_question', { answers: { Q1: 'A1', Q2: 'A2' } }, '"Q1" → "A1" (+1 more)'],
    ['watch_conversation', { product_conversation_id: 'p1', instance: 'box' }, 'Watch · conversation p1 · on box'],
    ['unwatch_conversation', { product_conversation_id: 'p1' }, 'Unwatch · conversation p1'],
    ['list_watched_conversations', { request: { op: 'local' } }, 'List local watches'],
    ['list_watched_conversations', { request: { op: 'remote', instance: 'box', after: null } }, 'List watches · on box'],
    ['create_conversation', { request: { op: 'create', cwd: '/repo', objective: 'x', workspace: 'use_this_checkout' } }, 'Create · /repo · Use this checkout'],
    ['create_conversation', { request: { op: 'create', cwd: '/repo', objective: 'x' } }, 'Create · /repo · Managed worktree'],
    ['create_conversation', { request: { op: 'options', cwd: '/repo' } }, 'Create options · /repo'],
    ['rename_conversation', { request: { op: 'rename', title: 'New name' } }, 'Rename → "New name"'],
    ['rename_conversation', { request: { op: 'detail', reference: 'my-slug' } }, 'Rename detail · my-slug'],
    ['continue_conversation', { product_conversation_id: 'p1', instance: null }, 'Continue · conversation p1'],
  ])('%s %j', (name, input, expected) => {
    expect(summarizeCoordinatorToolInput(name, input as Record<string, unknown>)).toBe(expected);
  });

  it('returns null for tools it does not own', () => {
    expect(summarizeCoordinatorToolInput('bash', { cmd: 'ls' })).toBeNull();
    expect(formatCoordinatorToolInputDisplay('bash', { cmd: 'ls' })).toBeNull();
  });

  it('keeps the full authored text in the expanded input line', () => {
    const long = 'long message '.repeat(40).trim();
    const display = formatCoordinatorToolInputDisplay('send_conversation_message', { target: '@conv:abc', message: long, instance: 'box' });
    expect(display).toEqual({ display: `→ @conv:abc · on box\n${long}`, isMultiline: true });
    expect(formatCoordinatorToolInputDisplay('inspect_task_proposal', { product_conversation_id: 'p1' })).toEqual({ display: 'Inspect plan · conversation p1', isMultiline: false });
  });
});
