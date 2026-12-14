import { render, screen, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router-dom';
import { describe, expect, it } from 'vitest';
import { coordinatorManagementCalls as calls, type CoordinatorFixtureCall } from '../fixtures/toolResults/coordinatorManagement';
import { CoordinatorToolViewCard } from './CoordinatorManagementToolViews';
import { parseCoordinatorToolResult } from './coordinatorToolSummary';

function renderCall(call: CoordinatorFixtureCall, resultText = call.result) {
  const view = parseCoordinatorToolResult(call.name, call.input, resultText, { displayData: call.displayData });
  if (!view) throw new Error(`fixture ${call.id} did not parse`);
  return render(
    <MemoryRouter>
      <CoordinatorToolViewCard view={view} input={call.input} resultText={resultText} />
    </MemoryRouter>,
  );
}

function summaryClosed(container: HTMLElement, label: string) {
  const summary = Array.from(container.querySelectorAll('summary')).find((node) => node.textContent === label);
  expect(summary, `summary ${label}`).toBeTruthy();
  expect(summary!.parentElement).not.toHaveAttribute('open');
  return summary!.parentElement!;
}

describe('inspect_task_proposal card', () => {
  it('leads with title, priority, state, task file, and peer; plan and guard stay collapsed', () => {
    const { container } = renderCall(calls.inspectPendingRemote);
    const card = container.querySelector('[data-coordinator-tool="inspect_task_proposal"]')!;
    expect(card.querySelector('.cmt-title')).toHaveTextContent('Fix login redirect');
    expect(card).toHaveTextContent('P1');
    expect(card).toHaveTextContent('pending');
    expect(card).toHaveTextContent('tasks/01234-p1-ready--fix-login-redirect.md');
    expect(card).toHaveTextContent('peer 3f2a9c1b');
    expect(card).toHaveTextContent('Approve, reject or request changes');
    expect(card.firstElementChild?.textContent).not.toMatch(/3f2a9c1b-5d4e/);
    const plan = summaryClosed(container, 'Reviewed plan');
    summaryClosed(container, 'Guard');
    const raw = summaryClosed(container, 'Raw result');
    expect(raw.querySelector('pre')!.textContent).toBe(calls.inspectPendingRemote.result);
    expect(raw.querySelector('button')).not.toBeNull();
    expect(plan.querySelector('pre')!.textContent).toContain('<script>alert("plan")</script> [click](javascript:alert(1))');
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('a[href^="javascript"]')).toBeNull();
    expect(screen.queryAllByRole('link')).toHaveLength(0);
  });

  it('explains a blocked approval and a missing guard', () => {
    const { container } = renderCall(calls.inspectPendingLocal);
    expect(container).toHaveTextContent('approval blocked: No active WorkScope');
    expect(container).toHaveTextContent('cannot be decided natively');
    expect(container.querySelector('summary')?.textContent).toBe('Reviewed plan');
    expect(Array.from(container.querySelectorAll('summary')).map((node) => node.textContent)).not.toContain('Guard');
  });

  it('renders not-pending and withheld plans without a plan body', () => {
    const idle = renderCall(calls.inspectNotPending);
    expect(idle.container).toHaveTextContent('Not waiting on a plan');
    expect(idle.container).toHaveTextContent('idle');
    idle.unmount();
    const withheld = renderCall(calls.inspectWithheld);
    expect(withheld.container).toHaveTextContent('Plan withheld');
    expect(withheld.container).toHaveTextContent('credential');
    expect(Array.from(withheld.container.querySelectorAll('summary')).map((node) => node.textContent)).not.toContain('Reviewed plan');
  });
});

describe('decide_task_proposal card', () => {
  it('states decision and outcome and attributes the decision to a Coordinator', () => {
    const { container } = renderCall(calls.decideRequestChangesRemote);
    const card = container.querySelector('[data-coordinator-tool="decide_task_proposal"]')!;
    expect(card.querySelector('strong')).toHaveTextContent('Requested changes');
    expect(card).toHaveTextContent('Applied');
    expect(card).toHaveTextContent('staging-box');
    expect(card).toHaveTextContent('Please split the migration into its own task');
    expect(card).toHaveTextContent('Recorded as a decision by a Coordinator, not by the user.');
    summaryClosed(container, 'Guard and IDs');
    summaryClosed(container, 'Raw result');
  });

  it.each([
    [calls.decideApproveApplied, 'Approved', 'Applied', 'Recorded as a decision by a Coordinator'],
    [calls.decideReplayed, 'Rejected', 'Replayed', 'nothing was redone'],
    [calls.decideStale, 'Approve', 'Stale', 'No decision was recorded'],
    [calls.decideStaleTranscript, 'Approve', 'Stale', 'different transcript'],
    [calls.decideNotPending, 'Approve', 'Not pending', 'not waiting on a plan'],
    [calls.decideConflict, 'Approve', 'Conflicting', 'Another call already decided this proposal (Rejected)'],
    [calls.decideConflictReused, 'Approve', 'Conflicting', 'earlier: Requested changes'],
    [calls.decideRefused, 'Approve', 'Refused', 'Approval needs an active WorkScope.'],
  ] as Array<[CoordinatorFixtureCall, string, string, string]>)('%#: %s / %s', (call, decision, outcome, text) => {
    const { container } = renderCall(call);
    expect(container.querySelector('strong')).toHaveTextContent(decision);
    expect(container.querySelector('.cmt-badge')).toHaveTextContent(outcome);
    expect(container).toHaveTextContent(text);
    if (outcome !== 'Applied' && outcome !== 'Replayed') {
      expect(container).not.toHaveTextContent('Recorded as a decision');
    }
  });

  it('links a local conversation but never a peer one', () => {
    const local = renderCall(calls.decideApproveApplied);
    expect(within(local.container).getByRole('link')).toHaveAttribute('href', '/c/7c1d0e52-9b3a-4c8e-a1f4-2d6b8e0a3c91');
    local.unmount();
    const remote = renderCall(calls.decideRequestChangesRemote);
    expect(remote.container.querySelector('a')).toBeNull();
  });
});

describe('send_conversation_message card', () => {
  it('keeps the long-standing local receipt card', () => {
    const { container } = renderCall(calls.sendLocalDelivered);
    expect(container).toHaveTextContent('Delivered');
    expect(screen.getByRole('link', { name: 'Migration review' })).toHaveAttribute('href', '/c/7c1d0e52-9b3a-4c8e-a1f4-2d6b8e0a3c91');
    expect(container).toHaveTextContent('recipient understanding or completion is not implied');
  });

  it('renders a delivered federated receipt with validated external links and the honest caveat', () => {
    const { container } = renderCall(calls.sendRemoteDelivered);
    const card = container.querySelector('[data-coordinator-tool="send_conversation_message"]')!;
    expect(card.querySelector('strong')).toHaveTextContent('Delivered');
    expect(card).toHaveTextContent('conversation 7c1d0e52');
    expect(card).toHaveTextContent('peer 3f2a9c1b');
    expect(card).toHaveTextContent('Please rebase onto main');
    expect(card).toHaveTextContent('Accepted by Phoenix; recipient understanding or completion is not implied.');
    const links = Array.from(card.querySelectorAll('a'));
    expect(links.map((link) => link.textContent)).toEqual([
      expect.stringContaining('conversation 7c1d0e52'),
      expect.stringContaining('Open accepted message'),
      expect.stringContaining('Open receiving transcript'),
    ]);
    for (const link of links) {
      expect(link).toHaveAttribute('target', '_blank');
      expect(link).toHaveAttribute('rel', 'noopener noreferrer');
      expect(link.getAttribute('href')).toMatch(/^https:\/\/peer\.example\.test:8031\/c\//);
    }
    expect(links[1]).toHaveAttribute('href', expect.stringContaining('message=msg-9001'));
    summaryClosed(container, 'IDs');
    summaryClosed(container, 'Raw result');
  });

  it('distinguishes queued, duplicate, and rejected receipts', () => {
    const queued = renderCall(calls.sendRemoteQueued);
    expect(queued.container.querySelector('strong')).toHaveTextContent('Queued');
    expect(queued.container).toHaveTextContent('staging-box');
    queued.unmount();
    const duplicate = renderCall(calls.sendRemoteDuplicate);
    expect(duplicate.container.querySelector('strong')).toHaveTextContent('Delivered (duplicate)');
    expect(duplicate.container).toHaveTextContent('nothing was delivered twice');
    duplicate.unmount();
    const rejected = renderCall(calls.sendRemoteRejected);
    expect(rejected.container.querySelector('strong')).toHaveTextContent('Rejected');
    expect(rejected.container).toHaveTextContent('target_unavailable: Recipient cannot accept messages in this state');
    expect(rejected.container).not.toHaveTextContent('Accepted by Phoenix');
    expect(rejected.container.querySelector('a')).toBeNull();
  });

  it('renders unsafe or unresolvable navigation as inert text', () => {
    const hostile = JSON.parse(calls.sendRemoteDelivered.result) as { receipt: { acceptance: Record<string, unknown> } };
    const acceptance = hostile.receipt.acceptance;
    acceptance['stable_navigation'] = { kind: 'peer', url: 'javascript:alert(1)' };
    acceptance['accepting_message_navigation'] = { kind: 'peer', url: 'data:text/html,<b>x</b>' };
    acceptance['accepting_transcript_navigation'] = { kind: 'app_local', path: '/c/transcript' };
    const { container } = renderCall(calls.sendRemoteDelivered, JSON.stringify(hostile));
    expect(container.querySelector('a')).toBeNull();
    expect(container.querySelector('[href^="javascript"]')).toBeNull();
    expect(container).toHaveTextContent('javascript:alert(1)');
    expect(container).toHaveTextContent('/c/transcript');
  });
});

describe('answer_conversation_question card', () => {
  it('shows questions with chosen answers and tucks notes away', () => {
    const { container } = renderCall(calls.answerRemote);
    const card = container.querySelector('[data-coordinator-tool="answer_conversation_question"]')!;
    expect(card.querySelector('strong')).toHaveTextContent('Answered');
    expect(card).toHaveTextContent('2 questions');
    expect(card).toHaveTextContent('Which database should the migration target?');
    expect(card).toHaveTextContent('Postgres');
    expect(card).toHaveTextContent('staging-box');
    const notes = summaryClosed(container, 'Notes');
    expect(notes).toHaveTextContent('The user asked for a review pass first.');
  });

  it('names non-applied outcomes with their reason', () => {
    const { container } = renderCall(calls.answerStale);
    expect(container.querySelector('strong')).toHaveTextContent('Stale request');
    expect(container).toHaveTextContent('Current request: req-41');
  });
});

describe('watch family cards', () => {
  it('renders a remote watch receipt instead of claiming there are no watches', () => {
    const { container } = renderCall(calls.watchRemote);
    expect(container).not.toHaveTextContent('No active watches');
    expect(container).toHaveTextContent('Watching');
    expect(container).toHaveTextContent('terminal_and_waits_v2');
    expect(container).toHaveTextContent('active');
    expect(container).toHaveTextContent('staging-box');
    expect(container).toHaveTextContent('nonterminal');
  });

  it('is honest when a remote unwatch is not confirmed', () => {
    const { container } = renderCall(calls.unwatchRemote);
    expect(container).toHaveTextContent('Stopped locally');
    expect(container).toHaveTextContent('remote not confirmed');
    expect(container).toHaveTextContent('may still send events');
  });

  it('renders a paged remote list', () => {
    const { container } = renderCall(calls.listRemote);
    expect(container).not.toHaveTextContent('No active watches');
    expect(container.querySelectorAll('.cmt-subscription')).toHaveLength(2);
    expect(container).toHaveTextContent('failed gap');
    expect(container).toHaveTextContent('More pages exist');
    expect(container).toHaveTextContent('not a live snapshot');
  });

  it('keeps the local cards', () => {
    renderCall(calls.listLocal);
    expect(screen.getByRole('link', { name: 'Migration review' })).toHaveAttribute('href', '/c/7c1d0e52-9b3a-4c8e-a1f4-2d6b8e0a3c91');
  });
});

describe('create / rename / continue cards', () => {
  it('describes an accepted creation without implying readiness', () => {
    const { container } = renderCall(calls.createAccepted);
    expect(container.querySelector('strong')).toHaveTextContent('Create conversation');
    expect(container).toHaveTextContent('Accepted');
    expect(container).toHaveTextContent('Use this checkout');
    expect(container).toHaveTextContent('/home/dev/projects/phoenix-ide');
    expect(container).toHaveTextContent('not necessarily ready');
    expect(container.querySelector('a')).toBeNull();
  });

  it('links a published creation but never a historical one', () => {
    const published = renderCall(calls.createRead);
    expect(screen.getByRole('link', { name: 'Open conversation' })).toHaveAttribute('href', '/c/7c1d0e52-9b3a-4c8e-a1f4-2d6b8e0a3c91');
    published.unmount();
    const historical = JSON.stringify({ ...JSON.parse(calls.createRead.result), publication: { kind: 'historical', conversation_id: 'gone' } });
    const view = renderCall(calls.createRead, historical);
    expect(view.container.querySelector('a')).toBeNull();
    expect(view.container).toHaveTextContent('historical and has no live route');
    view.unmount();
    const unpublished = JSON.stringify({ ...JSON.parse(calls.createRead.result), status: 'accepted', publication: null });
    expect(renderCall(calls.createRead, unpublished).container.querySelector('a')).toBeNull();
  });

  it('keeps an accepted creation read on the status path without inventing a workspace', () => {
    const accepted = JSON.stringify({ ...JSON.parse(calls.createRead.result), status: 'accepted', publication: null });
    const { container } = renderCall(calls.createRead, accepted);
    expect(container.querySelector('strong')).toHaveTextContent('Creation status');
    expect(container).not.toHaveTextContent('Workspace');
    expect(container).not.toHaveTextContent('Managed worktree');
  });

  it('offers a rename link only for a fresh application, not a historical replay', () => {
    const applied = renderCall(calls.renameApplied);
    expect(screen.getByRole('link', { name: 'Open conversation' })).toHaveAttribute('href', '/c/7c1d0e52-9b3a-4c8e-a1f4-2d6b8e0a3c91');
    applied.unmount();
    const replayed = JSON.stringify({ ...JSON.parse(calls.renameApplied.result), status: 'replayed', historical: true });
    const { container } = renderCall(calls.renameApplied, replayed);
    expect(container.querySelector('a')).toBeNull();
    expect(container).toHaveTextContent('Replayed');
    expect(container).toHaveTextContent('Historical receipt');
  });

  it('keeps the full payload inspectable on action cards', () => {
    const failed = JSON.stringify({ ...JSON.parse(calls.createRead.result), initial_objective_execution: { status: 'failed', reason: 'model quota exhausted' } });
    const { container } = renderCall(calls.createRead, failed);
    expect(container).toHaveTextContent('Failed: model quota exhausted');
    const raw = summaryClosed(container, 'Raw result');
    expect(raw.querySelector('pre')!.textContent).toBe(failed);
    expect(raw.querySelector('button')).not.toBeNull();
    const detail = JSON.stringify({ status: 'detail', canonical_route: '/c/slug', detail: { title: 'Old title', can_rename: true }, allowed_actions: ['detail', 'rename'] });
    const rename = renderCall({ ...calls.renameApplied, input: { request: { op: 'detail', reference: 'slug' } } }, detail);
    expect(summaryClosed(rename.container, 'Raw result').querySelector('pre')!.textContent).toBe(detail);
  });

  it('labels the default workspace as a managed worktree', () => {
    const call = { ...calls.createAccepted, input: { request: { op: 'create', cwd: '/repo', objective: 'x' } } };
    const { container } = renderCall(call);
    expect(container).toHaveTextContent('Managed worktree');
  });

  it('does not link a remote conversation to a local route', () => {
    const call = { ...calls.createAccepted, input: { instance: 'staging-box', request: calls.createAccepted.input.request } };
    const { container } = renderCall(call);
    expect(container.querySelector('a')).toBeNull();
    expect(container).toHaveTextContent('staging-box');
  });

  it('renders creation status, rename, and continue results', () => {
    const read = renderCall(calls.createRead);
    expect(read.container).toHaveTextContent('Creation status');
    expect(read.container).toHaveTextContent('Published');
    expect(read.container).toHaveTextContent('Running');
    read.unmount();
    const rename = renderCall(calls.renameApplied);
    expect(rename.container).toHaveTextContent('Renderer overflow audit');
    expect(rename.container).toHaveTextContent('Applied');
    rename.unmount();
    const cont = renderCall(calls.continueAccepted);
    expect(cont.container).toHaveTextContent('Continued');
    expect(screen.getByRole('link', { name: 'Open successor' })).toHaveAttribute('href', '/c/successor-transcript-1');
  });
});

describe('every new card keeps its full result inspectable', () => {
  it.each((Object.values(calls) as CoordinatorFixtureCall[]).filter((call) => !call.isError && !call.id.includes('local')))('$id', (call) => {
    const { container } = renderCall(call);
    const raw = summaryClosed(container, 'Raw result');
    expect(raw.querySelector('pre')!.textContent).toBe(call.result);
    expect(raw.querySelector('button')).not.toBeNull();
  });

  it('shows which subscription a remote unwatch stopped', () => {
    const { container } = renderCall(calls.unwatchRemote);
    expect(container).toHaveTextContent('c2f1e0d9-8b7a-4695-a4b3-c2d1e0f9a8b7');
  });
});
