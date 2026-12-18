import type { Message, ToolResultContent } from '../../api';

/**
 * Realistic conversation-management tool calls, built from the exact JSON the
 * server emits (local and federated). Shared by the parser/view tests and the
 * `coordinator-management` rendering scenario.
 */
export interface CoordinatorFixtureCall {
  id: string;
  name: string;
  input: Record<string, unknown>;
  result: string;
  isError?: boolean;
  displayData?: Record<string, unknown>;
}

const PEER_ID = '3f2a9c1b-5d4e-4f60-8a71-0b9c2d3e4f50';
const CALLER_ID = '9a8b7c6d-1e2f-4a3b-8c4d-5e6f7a8b9c0d';
const PRODUCT_ID = '7c1d0e52-9b3a-4c8e-a1f4-2d6b8e0a3c91';
const TRANSCRIPT_ID = '0e4f2a18-6b7c-4d9e-8f10-a2b3c4d5e6f7';
const MESSAGE_UUID = '8f53edc3-0711-46d8-8f3b-004201a2f410';
const SHA = 'b5bb9d8014a0f9b1d61e21e796d78dccdf1352f23cd32812f4850b878ae4944c';
const GUARD = {
  occurrence: { assistant_message_id: 'msg-8812', tool_use_id: 'toolu_01Aprop' },
  body_sha256: SHA,
};
const PLAN_BODY = '# Fix login redirect\n\n1. Preserve `next` through the OAuth callback.\n2. Add a regression test.\n\n<script>alert("plan")</script> [click](javascript:alert(1))';

function peerUrl(path: string): string {
  return `https://peer.example.test:8031${path}`;
}

function remoteAcceptance(disposition: 'delivered' | 'queued') {
  return {
    admitted_message_id: 'msg-9001',
    accepting_transcript: TRANSCRIPT_ID,
    stable_destination: { instance_id: PEER_ID, product_conversation_id: PRODUCT_ID },
    stable_navigation: { kind: 'peer', url: peerUrl(`/c/${PRODUCT_ID}`) },
    accepting_transcript_navigation: { kind: 'peer', url: peerUrl(`/c/${TRANSCRIPT_ID}?source_transcript=${TRANSCRIPT_ID}`) },
    accepting_message_navigation: { kind: 'peer', url: peerUrl(`/c/${TRANSCRIPT_ID}?source_transcript=${TRANSCRIPT_ID}&message=msg-9001`) },
    disposition,
  };
}

function remoteReceipt(receipt: unknown) {
  return JSON.stringify({
    destination_instance_id: PEER_ID,
    caller_instance_id: CALLER_ID,
    target: { kind: 'product_conversation', product_conversation_id: PRODUCT_ID },
    operation_id: MESSAGE_UUID,
    receipt,
  });
}

const subscription = {
  reference: { instance_id: PEER_ID, product_conversation_id: PRODUCT_ID },
  subscription_id: 'c2f1e0d9-8b7a-4695-a4b3-c2d1e0f9a8b7',
  state: 'active',
  admitted_cursor: 4,
  enrolled: true,
  pending_unsubscribe: false,
  event_profile: 'terminal_and_waits_v2',
};

const sendInput = {
  target: `@conv:${PRODUCT_ID}`,
  message: 'Please rebase onto main before the review; the migration order changed. Reply here when the branch is ready.',
  message_id: MESSAGE_UUID,
};

const decideInput = {
  product_conversation_id: PRODUCT_ID,
  transcript_id: TRANSCRIPT_ID,
  guard: GUARD,
};

export const coordinatorManagementCalls = {
  inspectPendingRemote: {
    id: 'cm-inspect-remote',
    name: 'inspect_task_proposal',
    input: { instance: PEER_ID, product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({
      state: 'pending',
      product_conversation_id: PRODUCT_ID,
      transcript_id: TRANSCRIPT_ID,
      task_file: 'tasks/01234-p1-ready--fix-login-redirect.md',
      title: 'Fix login redirect',
      priority: 'p1',
      kind: 'taskmd',
      body: PLAN_BODY,
      guard: GUARD,
      decisions: { availability: 'available', approve: { availability: 'ready' } },
    }),
  },
  inspectPendingLocal: {
    id: 'cm-inspect-local',
    name: 'inspect_task_proposal',
    input: { product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({
      state: 'pending',
      product_conversation_id: PRODUCT_ID,
      transcript_id: TRANSCRIPT_ID,
      task_file: 'tasks/01300-p2-ready--tidy-config.md',
      title: 'Tidy config loading',
      priority: 'p2',
      kind: null,
      body: 'Plain plan.',
      guard: null,
      decisions: { availability: 'available', approve: { availability: 'blocked', reason: 'No active WorkScope' } },
    }),
  },
  inspectNotPending: {
    id: 'cm-inspect-idle',
    name: 'inspect_task_proposal',
    input: { instance: 'staging-box', product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({ state: 'not_pending', product_conversation_id: PRODUCT_ID, transcript_id: TRANSCRIPT_ID, conversation_state: 'idle' }),
  },
  inspectWithheld: {
    id: 'cm-inspect-withheld',
    name: 'inspect_task_proposal',
    input: { instance: 'staging-box', product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({ state: 'withheld', product_conversation_id: PRODUCT_ID, transcript_id: TRANSCRIPT_ID, reason: 'The plan contains text shaped like a credential.' }),
  },
  decideApproveApplied: {
    id: 'cm-decide-approve',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'approve' },
    result: JSON.stringify({ outcome: 'applied', decision: 'approve', occurrence: GUARD.occurrence }),
  },
  decideRequestChangesRemote: {
    id: 'cm-decide-changes',
    name: 'decide_task_proposal',
    input: {
      instance: 'staging-box', ...decideInput,
      decision: { action: 'request_changes', feedback: 'Please split the migration into its own task and keep the redirect fix small.' },
    },
    result: JSON.stringify({ outcome: 'applied', decision: 'request_changes', occurrence: GUARD.occurrence }),
  },
  decideReplayed: {
    id: 'cm-decide-replay',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'reject' },
    result: JSON.stringify({ outcome: 'replayed', decision: 'reject', occurrence: GUARD.occurrence, claimed_at_us: 1790000000000000 }),
  },
  decideStale: {
    id: 'cm-decide-stale',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: { action: 'approve' } },
    result: JSON.stringify({ outcome: 'stale', reason: 'proposal_changed', current: GUARD }),
  },
  decideStaleTranscript: {
    id: 'cm-decide-stale-transcript',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'approve' },
    result: JSON.stringify({ outcome: 'stale', reason: 'transcript_changed', current_transcript_id: 'successor-transcript' }),
  },
  decideNotPending: {
    id: 'cm-decide-not-pending',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'approve' },
    result: JSON.stringify({ outcome: 'not_pending', conversation_state: 'idle' }),
  },
  decideConflict: {
    id: 'cm-decide-conflict',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'approve' },
    result: JSON.stringify({ outcome: 'conflict', reason: 'occurrence_decided_by_another_call', decision: 'reject', claimed_at_us: 1790000000000000 }),
  },
  decideConflictReused: {
    id: 'cm-decide-conflict-reused',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'approve' },
    result: JSON.stringify({ outcome: 'conflict', reason: 'source_call_reused', prior_decision: 'request_changes' }),
  },
  decideRefused: {
    id: 'cm-decide-refused',
    name: 'decide_task_proposal',
    input: { ...decideInput, decision: 'approve' },
    result: JSON.stringify({ outcome: 'refused', reason: 'Approval needs an active WorkScope.' }),
  },
  sendLocalDelivered: {
    id: 'cm-send-local',
    name: 'send_conversation_message',
    input: sendInput,
    result: JSON.stringify({ outcome: 'delivered', target: sendInput.target, conversation_id: TRANSCRIPT_ID, message_id: MESSAGE_UUID }),
    displayData: { recipient_identity: { display_name: 'Migration review', transcript_slug: 'migration-review' } },
  },
  sendRemoteDelivered: {
    id: 'cm-send-remote',
    name: 'send_conversation_message',
    input: { instance: PEER_ID, ...sendInput },
    result: remoteReceipt({ outcome: 'accepted', acceptance: remoteAcceptance('delivered') }),
  },
  sendRemoteQueued: {
    id: 'cm-send-remote-queued',
    name: 'send_conversation_message',
    input: { instance: 'staging-box', ...sendInput },
    result: remoteReceipt({ outcome: 'accepted', acceptance: remoteAcceptance('queued') }),
  },
  sendRemoteDuplicate: {
    id: 'cm-send-remote-duplicate',
    name: 'send_conversation_message',
    input: { instance: 'staging-box', ...sendInput },
    result: remoteReceipt({ outcome: 'duplicate', acceptance: remoteAcceptance('delivered') }),
  },
  sendRemoteRejected: {
    id: 'cm-send-remote-rejected',
    name: 'send_conversation_message',
    input: { instance: 'staging-box', ...sendInput },
    result: remoteReceipt({ outcome: 'rejected', code: 'target_unavailable', message: 'Recipient cannot accept messages in this state' }),
  },
  sendRemoteError: {
    id: 'cm-send-remote-error',
    name: 'send_conversation_message',
    input: { instance: 'staging-box', ...sendInput },
    result: 'remote send failed (delivery may be uncertain; no local fallback): connection reset',
    isError: true,
  },
  answerRemote: {
    id: 'cm-answer-remote',
    name: 'answer_conversation_question',
    input: {
      instance: 'staging-box',
      transcript_id: TRANSCRIPT_ID,
      request_id: 'req-41',
      answers: { 'Which database should the migration target?': 'Postgres', 'Ship today?': 'No, wait for review' },
      notes: { 'Ship today?': 'The user asked for a review pass first.' },
    },
    result: JSON.stringify({ outcome: 'answered' }),
  },
  answerLocal: {
    id: 'cm-answer-local',
    name: 'answer_conversation_question',
    input: { transcript_id: TRANSCRIPT_ID, request_id: 'req-42', answers: { 'Ship today?': 'Yes' } },
    result: JSON.stringify({ transcript_id: TRANSCRIPT_ID, request_id: 'req-42', status: 'answered' }),
  },
  answerStale: {
    id: 'cm-answer-stale',
    name: 'answer_conversation_question',
    input: { instance: 'staging-box', transcript_id: TRANSCRIPT_ID, request_id: 'req-40', answers: { 'Ship today?': 'Yes' } },
    result: JSON.stringify({ outcome: 'stale_request', current_request_id: 'req-41' }),
  },
  watchLocal: {
    id: 'cm-watch-local',
    name: 'watch_conversation',
    input: { product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({ product_conversation_id: PRODUCT_ID, current_transcript_id: TRANSCRIPT_ID, current_state: { type: 'Idle' }, display_name: 'Migration review' }),
  },
  watchRemote: {
    id: 'cm-watch-remote',
    name: 'watch_conversation',
    input: { instance: 'staging-box', product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({ ...subscription, snapshot: { transcript_id: TRANSCRIPT_ID, state: { kind: 'nonterminal' } } }),
  },
  unwatchLocal: {
    id: 'cm-unwatch-local',
    name: 'unwatch_conversation',
    input: { product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({ product_conversation_id: PRODUCT_ID, ended: true }),
  },
  unwatchRemote: {
    id: 'cm-unwatch-remote',
    name: 'unwatch_conversation',
    input: { instance: 'staging-box', product_conversation_id: PRODUCT_ID },
    result: JSON.stringify({ reference: subscription.reference, subscription_id: subscription.subscription_id, local_stopped: true, remote_confirmed: false }),
  },
  listLocal: {
    id: 'cm-list-local',
    name: 'list_watched_conversations',
    input: { request: { op: 'local' } },
    result: JSON.stringify([{ product_conversation_id: PRODUCT_ID, current_transcript_id: TRANSCRIPT_ID, current_state: { type: 'Idle' }, display_name: 'Migration review' }]),
  },
  listRemote: {
    id: 'cm-list-remote',
    name: 'list_watched_conversations',
    input: { request: { op: 'remote', instance: 'staging-box', after: null } },
    result: JSON.stringify({ subscriptions: [subscription, { ...subscription, subscription_id: 'd3a2f1e0-9c8b-4706-b5c4-d3e2f1a0b9c8', state: 'failed_gap', event_profile: 'terminal_v1', reference: { instance_id: PEER_ID, product_conversation_id: 'a-second-conversation-with-a-rather-long-identifier-0123456789' } }], has_more: true, next_cursor: 'd3a2f1e0-9c8b-4706-b5c4-d3e2f1a0b9c8' }),
  },
  createAccepted: {
    id: 'cm-create',
    name: 'create_conversation',
    input: {
      request: { op: 'create', request_id: 'f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b', cwd: '/home/dev/projects/phoenix-ide', objective: 'Audit the transcript renderer for overflow on narrow screens and report findings.', start: 'submit_objective', workspace: 'use_this_checkout' },
    },
    result: JSON.stringify({ status: 'accepted', request_id: 'f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b', product_conversation_id: PRODUCT_ID, next: 'read request_id; accepted does not imply ready' }),
  },
  createRead: {
    id: 'cm-create-read',
    name: 'create_conversation',
    input: { request: { op: 'read', request_id: 'f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b' } },
    result: JSON.stringify({
      request_id: 'f1e2d3c4-b5a6-4978-8a9b-0c1d2e3f4a5b',
      product_conversation_id: PRODUCT_ID,
      status: 'published',
      provisioning_stage: 'published',
      error: null,
      publication: { kind: 'available', conversation_id: TRANSCRIPT_ID, canonical_route: '/c/audit-renderer' },
      initial_objective_execution: { status: 'running' },
    }),
  },
  renameApplied: {
    id: 'cm-rename',
    name: 'rename_conversation',
    input: { request: { op: 'rename', operation_id: 'a0b1c2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d', product_conversation_id: PRODUCT_ID, expected_root_transcript_id: TRANSCRIPT_ID, expected_name_revision: 2, title: 'Renderer overflow audit' } },
    result: JSON.stringify({ status: 'applied', receipt: { operation_id: 'a0b1c2d3-e4f5-4a6b-8c7d-9e0f1a2b3c4d', product_conversation_id: PRODUCT_ID, title: 'Renderer overflow audit' } }),
  },
  continueAccepted: {
    id: 'cm-continue',
    name: 'continue_conversation',
    input: { product_conversation_id: PRODUCT_ID, predecessor_transcript_id: TRANSCRIPT_ID, summary_message_id: 'msg-summary-77' },
    result: JSON.stringify({ conversation_id: 'successor-transcript-1', slug: 'renderer-audit-2', status: 'accepted' }),
  },
} as const satisfies Record<string, CoordinatorFixtureCall>;

export function coordinatorFixtureMessages(
  calls: readonly CoordinatorFixtureCall[],
  conversationId: string,
): Message[] {
  const messages: Message[] = [];
  let sequence = 1;
  for (const call of calls) {
    const content: ToolResultContent = { tool_use_id: call.id, content: call.result, is_error: call.isError ?? false };
    messages.push({
      event_presentation: null,
      message_id: `agent-${call.id}`,
      conversation_id: conversationId,
      sequence_id: sequence,
      type: 'agent',
      message_type: 'agent',
      created_at: `2026-02-01T11:${String(sequence % 60).padStart(2, '0')}:30.000Z`,
      content: [{ type: 'tool_use', id: call.id, name: call.name, input: call.input }],
      display_data: {},
    });
    sequence += 1;
    messages.push({
      event_presentation: null,
      message_id: `tool-${call.id}`,
      conversation_id: conversationId,
      sequence_id: sequence,
      type: 'tool',
      message_type: 'tool',
      created_at: `2026-02-01T11:${String(sequence % 60).padStart(2, '0')}:31.000Z`,
      content,
      display_data: call.displayData ?? {},
    });
    sequence += 1;
  }
  return messages;
}
