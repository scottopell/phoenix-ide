// Parsing and one-line summaries for the Coordinator's conversation-management
// tool calls. The parsers read the exact JSON the server emits (see the Rust
// structs named per tool below) and return `null` for anything unexpected, so
// callers fall back to the generic raw rendering instead of guessing.

import { safePrefix } from '../utils/textBounds';

export const COORDINATOR_MANAGEMENT_TOOL_NAMES: ReadonlySet<string> = new Set([
  'inspect_task_proposal',
  'decide_task_proposal',
  'send_conversation_message',
  'answer_conversation_question',
  'watch_conversation',
  'unwatch_conversation',
  'list_watched_conversations',
  'create_conversation',
  'rename_conversation',
  'continue_conversation',
]);

export function isCoordinatorManagementTool(name: string): boolean {
  return COORDINATOR_MANAGEMENT_TOOL_NAMES.has(name);
}

type Json = Record<string, unknown>;

export type Tone = 'ok' | 'warn' | 'bad' | 'neutral';

function isRecord(value: unknown): value is Json {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function str(value: unknown): string | null {
  return typeof value === 'string' && value.length > 0 ? value : null;
}

function bool(value: unknown): boolean | null {
  return typeof value === 'boolean' ? value : null;
}

/** Collapse whitespace and cut on a code-point-safe boundary. */
export function clip(text: string, max: number): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  return flat.length > max ? `${safePrefix(flat, max)}…` : flat;
}

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function shortId(id: string): string {
  return UUID_RE.test(id) ? id.slice(0, 8) : clip(id, 16);
}

function parseJson(text: string): unknown {
  if (!text) return null;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// Peer identity. The result never names the peer; only the `instance` input
// (saved name or UUID) does, and a few receipts carry a bare instance UUID.
// ---------------------------------------------------------------------------

export interface PeerLabel {
  /** Short, human-first label: the saved name, or `peer 3f2a9c1b` for a UUID. */
  label: string;
  /** Full value for tooltips and details. */
  full: string;
}

export function peerLabel(raw: unknown, fallbackInstanceId?: unknown): PeerLabel | null {
  const selector = str(raw);
  if (selector !== null && selector !== 'local') {
    return UUID_RE.test(selector)
      ? { label: `peer ${selector.slice(0, 8)}`, full: selector }
      : { label: clip(selector, 40), full: selector };
  }
  if (selector === 'local') return null;
  const fallback = str(fallbackInstanceId);
  return fallback ? { label: `peer ${shortId(fallback)}`, full: fallback } : null;
}

function onPeer(peer: PeerLabel | null): string {
  return peer ? `on ${peer.label}` : '';
}

function joinParts(parts: Array<string | null | undefined | false>): string {
  return parts.filter((part): part is string => typeof part === 'string' && part.length > 0).join(' · ');
}

// ---------------------------------------------------------------------------
// Safe navigation
// ---------------------------------------------------------------------------

export type SafeNavigation =
  | { kind: 'internal'; to: string }
  | { kind: 'external'; href: string; host: string };

// eslint-disable-next-line no-control-regex -- rejecting control characters is the point
const UNSAFE_CHARS_RE = /[\u0000-\u001f\u007f\s]/;

/**
 * Accept only an app-relative `/c/...` path (when `allowInternal`) or an
 * absolute http(s) URL without credentials. Everything else is `null` and
 * must be rendered as inert text.
 */
export function safeNavigation(value: unknown, allowInternal: boolean): SafeNavigation | null {
  const raw = str(value);
  if (raw === null || UNSAFE_CHARS_RE.test(raw)) return null;
  if (raw.startsWith('/')) {
    return allowInternal && raw.startsWith('/c/') && raw.length > 3 ? { kind: 'internal', to: raw } : null;
  }
  try {
    const url = new URL(raw);
    if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;
    if (url.username || url.password || !url.host) return null;
    return { kind: 'external', href: url.href, host: url.host };
  } catch {
    return null;
  }
}

// ---------------------------------------------------------------------------
// inspect_task_proposal — `Inspection` (task_proposal_actions.rs)
// ---------------------------------------------------------------------------

export interface InspectView {
  kind: 'inspect';
  peer: PeerLabel | null;
  productConversationId: string | null;
  state: 'pending' | 'not_pending' | 'withheld';
  title: string | null;
  priority: string | null;
  taskFile: string | null;
  planKind: string | null;
  body: string | null;
  guard: { bodySha256: string; assistantMessageId: string; toolUseId: string } | null;
  decisions: { available: boolean; approveBlockedReason: string | null; unavailableReason: string | null } | null;
  conversationState: string | null;
  reason: string | null;
}

function parseGuard(value: unknown): InspectView['guard'] {
  if (!isRecord(value) || !isRecord(value['occurrence'])) return null;
  const sha = str(value['body_sha256']);
  const message = str(value['occurrence']['assistant_message_id']);
  const tool = str(value['occurrence']['tool_use_id']);
  return sha && message && tool ? { bodySha256: sha, assistantMessageId: message, toolUseId: tool } : null;
}

function parseInspect(input: Json, result: unknown): InspectView | null {
  if (!isRecord(result)) return null;
  const state = result['state'];
  if (state !== 'pending' && state !== 'not_pending' && state !== 'withheld') return null;
  const view: InspectView = {
    kind: 'inspect',
    peer: peerLabel(input['instance']),
    productConversationId: str(result['product_conversation_id']) ?? str(input['product_conversation_id']),
    state,
    title: null,
    priority: null,
    taskFile: null,
    planKind: null,
    body: null,
    guard: null,
    decisions: null,
    conversationState: null,
    reason: null,
  };
  if (state === 'pending') {
    const title = str(result['title']);
    if (title === null || typeof result['body'] !== 'string') return null;
    view.title = title;
    view.priority = str(result['priority']);
    view.taskFile = str(result['task_file']);
    view.planKind = str(result['kind']);
    view.body = result['body'];
    view.guard = parseGuard(result['guard']);
    const decisions = result['decisions'];
    if (isRecord(decisions)) {
      const approve = isRecord(decisions['approve']) ? decisions['approve'] : null;
      view.decisions = {
        available: decisions['availability'] === 'available',
        approveBlockedReason: approve && approve['availability'] === 'blocked' ? str(approve['reason']) ?? 'blocked' : null,
        unavailableReason: decisions['availability'] === 'unavailable' ? str(decisions['reason']) ?? 'unavailable' : null,
      };
    }
  } else if (state === 'not_pending') {
    view.conversationState = str(result['conversation_state']);
  } else {
    view.reason = str(result['reason']);
  }
  return view;
}

export function priorityLabel(priority: string | null): string | null {
  return priority ? priority.toUpperCase() : null;
}

// ---------------------------------------------------------------------------
// decide_task_proposal — `DecisionOutcome` (task_proposal_actions.rs)
// ---------------------------------------------------------------------------

export type DecisionKind = 'approve' | 'reject' | 'request_changes';

const DECISION_DONE: Record<DecisionKind, string> = {
  approve: 'Approved',
  reject: 'Rejected',
  request_changes: 'Requested changes',
};
const DECISION_VERB: Record<DecisionKind, string> = {
  approve: 'Approve',
  reject: 'Reject',
  request_changes: 'Request changes',
};

function decisionKind(value: unknown): DecisionKind | null {
  return value === 'approve' || value === 'reject' || value === 'request_changes' ? value : null;
}

type DecisionInput =
  | { action: 'approve' | 'reject'; feedback: null }
  | { action: 'request_changes'; feedback: string | null };

function readDecisionInput(input: Json): DecisionInput | null {
  const raw = input['decision'];
  const nested = isRecord(raw) ? raw : null;
  const action = decisionKind(nested ? nested['action'] : raw);
  if (action === null) return null;
  if (action !== 'request_changes') return { action, feedback: null };
  return { action, feedback: str(nested ? nested['feedback'] : input['feedback']) };
}

const DECIDE_OUTCOMES: Record<string, { label: string; tone: Tone }> = {
  applied: { label: 'Applied', tone: 'ok' },
  replayed: { label: 'Replayed', tone: 'ok' },
  stale: { label: 'Stale', tone: 'warn' },
  not_pending: { label: 'Not pending', tone: 'warn' },
  conflict: { label: 'Conflicting', tone: 'bad' },
  refused: { label: 'Refused', tone: 'bad' },
};

export interface DecideView {
  kind: 'decide';
  peer: PeerLabel | null;
  productConversationId: string | null;
  decision: DecisionKind | null;
  /** True only when the server confirms the decision was recorded. */
  recorded: boolean;
  decisionLabel: string;
  outcome: string;
  outcomeLabel: string;
  tone: Tone;
  detail: string | null;
  feedback: string | null;
}

function decideDetail(result: Json): string | null {
  const outcome = result['outcome'];
  const reason = result['reason'];
  const decisionText = (value: unknown): string => {
    const kind = decisionKind(value);
    return kind ? DECISION_DONE[kind] : 'a decision';
  };
  switch (outcome) {
    case 'stale':
      return reason === 'transcript_changed'
        ? 'The conversation moved to a different transcript; inspect it again.'
        : reason === 'proposal_changed'
          ? 'A different proposal is now pending; inspect it again.'
          : null;
    case 'not_pending':
      return str(result['conversation_state']) ? `The conversation is ${String(result['conversation_state'])}, not waiting on a plan.` : 'The conversation is not waiting on a plan.';
    case 'conflict':
      return reason === 'source_call_reused'
        ? `This call was already used for a different request (earlier: ${decisionText(result['prior_decision'])}).`
        : reason === 'occurrence_decided_by_another_call'
          ? `Another call already decided this proposal (${decisionText(result['decision'])}).`
          : null;
    case 'refused':
      return str(result['reason']);
    default:
      return null;
  }
}

function parseDecide(input: Json, result: unknown): DecideView | null {
  if (!isRecord(result)) return null;
  const outcome = str(result['outcome']);
  const meta = outcome ? DECIDE_OUTCOMES[outcome] : undefined;
  if (!outcome || !meta) return null;
  const recorded = outcome === 'applied' || outcome === 'replayed';
  const requested = readDecisionInput(input);
  const decision = (recorded ? decisionKind(result['decision']) : null) ?? requested?.action ?? null;
  const feedback = decision === 'request_changes' ? requested?.feedback ?? null : null;
  return {
    kind: 'decide',
    peer: peerLabel(input['instance']),
    productConversationId: str(input['product_conversation_id']),
    decision,
    recorded,
    decisionLabel: decision ? (recorded ? DECISION_DONE[decision] : DECISION_VERB[decision]) : 'Decision',
    outcome,
    outcomeLabel: meta.label,
    tone: meta.tone,
    detail: decideDetail(result),
    feedback,
  };
}

// ---------------------------------------------------------------------------
// send_conversation_message — local `SendConversationMessageOutput` and the
// federated `RemoteSendMessageResponse`
// ---------------------------------------------------------------------------

export type LocalSendOutcome = {
  outcome: 'delivered' | 'queued_as_steering' | 'rejected';
  target?: string;
  conversation_id?: string;
  message_id: string;
  display_name?: string;
  transcript_slug?: string;
  reason_code?: string;
  message?: string;
};

export interface RemoteNavigation {
  kind: 'peer' | 'app_local';
  value: string;
}

export interface SendView {
  kind: 'send';
  peer: PeerLabel | null;
  outcome: 'delivered' | 'queued' | 'rejected';
  duplicate: boolean;
  recipient: string;
  preview: string | null;
  /** Local receipt, rendered by the long-standing local card. */
  local: LocalSendOutcome | null;
  remote: {
    destinationInstanceId: string | null;
    operationId: string | null;
    targetKind: string | null;
    targetId: string | null;
    admittedMessageId: string | null;
    acceptingTranscript: string | null;
    stableConversationId: string | null;
    stableNavigation: RemoteNavigation | null;
    transcriptNavigation: RemoteNavigation | null;
    messageNavigation: RemoteNavigation | null;
    rejectionCode: string | null;
    rejectionMessage: string | null;
  } | null;
}

function isLocalSend(result: Json): boolean {
  return (result['outcome'] === 'delivered' || result['outcome'] === 'queued_as_steering' || result['outcome'] === 'rejected')
    && typeof result['message_id'] === 'string';
}

function parseNavigation(value: unknown): RemoteNavigation | null {
  if (!isRecord(value)) return null;
  if (value['kind'] === 'peer' && str(value['url'])) return { kind: 'peer', value: String(value['url']) };
  if (value['kind'] === 'app_local' && str(value['path'])) return { kind: 'app_local', value: String(value['path']) };
  return null;
}

function remoteTarget(target: unknown): { kind: string; id: string } | null {
  if (!isRecord(target)) return null;
  const kind = str(target['kind']);
  const id = kind === 'product_conversation' ? str(target['product_conversation_id']) : kind === 'transcript' ? str(target['transcript_id']) : null;
  return kind && id ? { kind, id } : null;
}

function describeTarget(kind: string, id: string): string {
  return kind === 'transcript' ? `transcript ${shortId(id)}` : `conversation ${shortId(id)}`;
}

function localRecipient(response: LocalSendOutcome): string {
  if (response.display_name) return response.display_name;
  const target = response.target ?? '';
  const separator = target.indexOf(':');
  return separator > 0 ? `${target.slice(0, separator + 1)}${shortId(target.slice(separator + 1))}` : target || 'unresolved target';
}

function parseSend(input: Json, result: unknown, displayData: unknown): SendView | null {
  if (!isRecord(result)) return null;
  const message = str(input['message']);
  const preview = message ? clip(message, 160) : null;
  if (isLocalSend(result)) {
    const identity = isRecord(displayData) && isRecord(displayData['recipient_identity']) ? displayData['recipient_identity'] : {};
    const local = { ...(result as unknown as LocalSendOutcome), ...(identity as Partial<LocalSendOutcome>) };
    return {
      kind: 'send',
      peer: null,
      outcome: local.outcome === 'queued_as_steering' ? 'queued' : local.outcome,
      duplicate: false,
      recipient: localRecipient(local),
      preview,
      local,
      remote: null,
    };
  }
  const receipt = result['receipt'];
  if (!isRecord(receipt)) return null;
  const target = remoteTarget(result['target']);
  const base = {
    destinationInstanceId: str(result['destination_instance_id']),
    operationId: str(result['operation_id']),
    targetKind: target?.kind ?? null,
    targetId: target?.id ?? null,
  };
  const peer = peerLabel(input['instance'], result['destination_instance_id']);
  const accepted = receipt['outcome'] === 'accepted' || receipt['outcome'] === 'duplicate';
  if (accepted) {
    const acceptance = receipt['acceptance'];
    if (!isRecord(acceptance)) return null;
    const disposition = acceptance['disposition'];
    if (disposition !== 'delivered' && disposition !== 'queued') return null;
    const stable = isRecord(acceptance['stable_destination']) ? str(acceptance['stable_destination']['product_conversation_id']) : null;
    const recipient = stable ? describeTarget('product_conversation', stable) : target ? describeTarget(target.kind, target.id) : 'remote conversation';
    return {
      kind: 'send',
      peer,
      outcome: disposition,
      duplicate: receipt['outcome'] === 'duplicate',
      recipient,
      preview,
      local: null,
      remote: {
        ...base,
        admittedMessageId: str(acceptance['admitted_message_id']),
        acceptingTranscript: str(acceptance['accepting_transcript']),
        stableConversationId: stable,
        stableNavigation: parseNavigation(acceptance['stable_navigation']),
        transcriptNavigation: parseNavigation(acceptance['accepting_transcript_navigation']),
        messageNavigation: parseNavigation(acceptance['accepting_message_navigation']),
        rejectionCode: null,
        rejectionMessage: null,
      },
    };
  }
  if (receipt['outcome'] === 'rejected') {
    return {
      kind: 'send',
      peer,
      outcome: 'rejected',
      duplicate: false,
      recipient: target ? describeTarget(target.kind, target.id) : 'remote conversation',
      preview,
      local: null,
      remote: {
        ...base,
        admittedMessageId: null,
        acceptingTranscript: null,
        stableConversationId: null,
        stableNavigation: null,
        transcriptNavigation: null,
        messageNavigation: null,
        rejectionCode: str(receipt['code']),
        rejectionMessage: str(receipt['message']),
      },
    };
  }
  return null;
}

export function sendOutcomeLabel(view: Pick<SendView, 'outcome' | 'duplicate' | 'local'>): string {
  const base = view.outcome === 'delivered' ? 'Delivered' : view.outcome === 'queued' ? (view.local ? 'Queued as steering' : 'Queued') : 'Rejected';
  return view.duplicate ? `${base} (duplicate)` : base;
}

// ---------------------------------------------------------------------------
// answer_conversation_question — remote `AnswerOutcome`; the local path
// returns `{transcript_id, request_id, status: "answered"}`
// ---------------------------------------------------------------------------

const ANSWER_OUTCOMES: Record<string, { label: string; tone: Tone }> = {
  answered: { label: 'Answered', tone: 'ok' },
  replayed: { label: 'Replayed', tone: 'ok' },
  source_call_reused: { label: 'Conflicting', tone: 'bad' },
  not_handed_over: { label: 'Not handed over', tone: 'warn' },
  not_waiting: { label: 'Not waiting', tone: 'warn' },
  stale_request: { label: 'Stale request', tone: 'warn' },
  answers_mismatch: { label: 'Answers mismatch', tone: 'bad' },
  stale_transcript: { label: 'Stale transcript', tone: 'warn' },
  refused: { label: 'Refused', tone: 'bad' },
};

export interface AnswerView {
  kind: 'answer';
  peer: PeerLabel | null;
  outcome: string;
  outcomeLabel: string;
  tone: Tone;
  detail: string | null;
  questions: Array<{ question: string; answer: string; note: string | null }>;
}

function answerDetail(result: Json): string | null {
  switch (result['outcome']) {
    case 'not_waiting': return str(result['conversation_state']) ? `The conversation is ${String(result['conversation_state'])}.` : null;
    case 'stale_request': return str(result['current_request_id']) ? `Current request: ${String(result['current_request_id'])}` : null;
    case 'stale_transcript': return str(result['current_transcript_id']) ? `Current transcript: ${String(result['current_transcript_id'])}` : null;
    case 'refused': return str(result['reason']);
    case 'source_call_reused': return 'This call was already used for a different request.';
    case 'not_handed_over': return 'The question was never reported through your watch.';
    case 'answers_mismatch': return 'The answers do not match the questions currently asked.';
    default: return null;
  }
}

function answerQuestions(input: Json): AnswerView['questions'] {
  const answers = isRecord(input['answers']) ? input['answers'] : {};
  const notes = isRecord(input['notes']) ? input['notes'] : {};
  return Object.entries(answers)
    .filter((entry): entry is [string, string] => typeof entry[1] === 'string')
    .map(([question, answer]) => ({ question, answer, note: str(notes[question]) }));
}

function parseAnswer(input: Json, result: unknown): AnswerView | null {
  if (!isRecord(result)) return null;
  const outcome = str(result['outcome']) ?? str(result['status']);
  const meta = outcome ? ANSWER_OUTCOMES[outcome] : undefined;
  if (!outcome || !meta) return null;
  return {
    kind: 'answer',
    peer: peerLabel(input['instance']),
    outcome,
    outcomeLabel: meta.label,
    tone: meta.tone,
    detail: answerDetail(result),
    questions: answerQuestions(input),
  };
}

// ---------------------------------------------------------------------------
// watch_conversation / unwatch_conversation / list_watched_conversations
// ---------------------------------------------------------------------------

export type WatchSnapshot = {
  product_conversation_id: string;
  current_transcript_id: string;
  current_state: { type?: string };
  display_name?: string;
  transcript_slug?: string;
  project_path?: string;
};

export type UnwatchOutcome = { product_conversation_id: string; ended: boolean };

export interface RemoteSubscriptionRow {
  instanceId: string;
  productConversationId: string;
  subscriptionId: string | null;
  state: string;
  eventProfile: string | null;
  enrolled: boolean | null;
  pendingUnsubscribe: boolean | null;
  admittedCursor: string | null;
  snapshotState: string | null;
}

export type WatchView =
  | { kind: 'watch'; shape: 'local_list'; watches: WatchSnapshot[] }
  | { kind: 'watch'; shape: 'local_unwatch'; outcome: UnwatchOutcome }
  | { kind: 'watch'; shape: 'remote_subscription'; peer: PeerLabel | null; row: RemoteSubscriptionRow }
  | { kind: 'watch'; shape: 'remote_unwatch'; peer: PeerLabel | null; instanceId: string; subscriptionId: string | null; productConversationId: string; localStopped: boolean; remoteConfirmed: boolean }
  | { kind: 'watch'; shape: 'remote_list'; peer: PeerLabel | null; rows: RemoteSubscriptionRow[]; hasMore: boolean; nextCursor: string | null };

export function isWatchSnapshot(value: unknown): value is WatchSnapshot {
  return isRecord(value) && typeof value['product_conversation_id'] === 'string' && typeof value['current_transcript_id'] === 'string';
}

function parseSubscriptionRow(value: unknown): RemoteSubscriptionRow | null {
  if (!isRecord(value) || !isRecord(value['reference'])) return null;
  const instanceId = str(value['reference']['instance_id']);
  const productConversationId = str(value['reference']['product_conversation_id']);
  const state = str(value['state']);
  if (!instanceId || !productConversationId || !state) return null;
  const snapshot = isRecord(value['snapshot']) && isRecord(value['snapshot']['state']) ? str(value['snapshot']['state']['kind']) : null;
  const cursor = value['admitted_cursor'];
  return {
    instanceId,
    productConversationId,
    subscriptionId: str(value['subscription_id']),
    state,
    eventProfile: str(value['event_profile']),
    enrolled: bool(value['enrolled']),
    pendingUnsubscribe: bool(value['pending_unsubscribe']),
    admittedCursor: typeof cursor === 'number' || typeof cursor === 'string' ? String(cursor) : null,
    snapshotState: snapshot,
  };
}

function listInstance(input: Json): unknown {
  const request = input['request'];
  return isRecord(request) ? request['instance'] : undefined;
}

function parseWatch(name: string, input: Json, result: unknown): WatchView | null {
  const instance = name === 'list_watched_conversations' ? listInstance(input) : input['instance'];
  if (Array.isArray(result)) {
    return name === 'list_watched_conversations' && result.every(isWatchSnapshot)
      ? { kind: 'watch', shape: 'local_list', watches: result }
      : null;
  }
  if (!isRecord(result)) return null;
  if (isWatchSnapshot(result)) {
    return name === 'list_watched_conversations' ? null : { kind: 'watch', shape: 'local_list', watches: [result] };
  }
  if (name === 'unwatch_conversation') {
    if (typeof result['product_conversation_id'] === 'string' && typeof result['ended'] === 'boolean') {
      return { kind: 'watch', shape: 'local_unwatch', outcome: { product_conversation_id: result['product_conversation_id'], ended: result['ended'] } };
    }
    const reference = result['reference'];
    if (isRecord(reference) && str(reference['instance_id']) && str(reference['product_conversation_id'])
      && bool(result['local_stopped']) !== null && bool(result['remote_confirmed']) !== null) {
      return {
        kind: 'watch',
        shape: 'remote_unwatch',
        peer: peerLabel(instance, reference['instance_id']),
        instanceId: String(reference['instance_id']),
        subscriptionId: str(result['subscription_id']),
        productConversationId: String(reference['product_conversation_id']),
        localStopped: result['local_stopped'] as boolean,
        remoteConfirmed: result['remote_confirmed'] as boolean,
      };
    }
    return null;
  }
  if (name === 'list_watched_conversations') {
    const subscriptions = result['subscriptions'];
    if (!Array.isArray(subscriptions) || typeof result['has_more'] !== 'boolean') return null;
    const rows = subscriptions.map(parseSubscriptionRow);
    if (rows.some((row) => row === null)) return null;
    const present = rows as RemoteSubscriptionRow[];
    return {
      kind: 'watch',
      shape: 'remote_list',
      peer: peerLabel(instance, present[0]?.instanceId),
      rows: present,
      hasMore: result['has_more'],
      nextCursor: str(result['next_cursor']),
    };
  }
  const row = parseSubscriptionRow({ ...result, snapshot: result['snapshot'] });
  return row ? { kind: 'watch', shape: 'remote_subscription', peer: peerLabel(instance, row.instanceId), row } : null;
}

// ---------------------------------------------------------------------------
// create_conversation / rename_conversation / continue_conversation
// ---------------------------------------------------------------------------

export interface ActionRow {
  label: string;
  value: string;
  mono?: boolean;
}

export interface ActionView {
  kind: 'action';
  tool: 'create_conversation' | 'rename_conversation' | 'continue_conversation';
  peer: PeerLabel | null;
  heading: string;
  statusLabel: string;
  tone: Tone;
  rows: ActionRow[];
  /** Conversation id to link, only when the id is local to this instance. */
  linkConversationId: string | null;
  linkLabel: string;
  note: string | null;
  error: string | null;
  summary: string;
}

export function workspaceLabel(workspace: unknown): string {
  return workspace === 'use_this_checkout' ? 'Use this checkout' : 'Managed worktree';
}

function titleCase(status: string): string {
  const text = status.replace(/_/g, ' ');
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function requestOf(input: Json): Json {
  return isRecord(input['request']) ? input['request'] : {};
}

function parseCreate(input: Json, result: unknown): ActionView | null {
  if (!isRecord(result)) return null;
  const request = requestOf(input);
  const peer = peerLabel(input['instance']);
  const local = peer === null;
  const status = str(result['status']);
  if (!status) return null;
  const cwd = str(request['cwd']) ?? str(result['cwd']);
  const rows: ActionRow[] = [];
  if (cwd) rows.push({ label: 'Directory', value: cwd, mono: true });
  const base = { kind: 'action' as const, tool: 'create_conversation' as const, peer, error: null };
  if (status === 'options') {
    const projects = Array.isArray(result['projects']) ? result['projects'].length : 0;
    const models = Array.isArray(result['models']) ? result['models'].length : 0;
    rows.push({ label: 'Projects', value: String(projects) }, { label: 'Models', value: String(models) });
    return { ...base, heading: 'Create options', statusLabel: 'Options', tone: 'neutral', rows, linkConversationId: null, linkLabel: '', note: null, summary: joinParts(['Create options', cwd && clip(cwd, 60), `${projects} ${projects === 1 ? 'project' : 'projects'}`, onPeer(peer)]) };
  }
  const requestId = str(result['request_id']);
  if (requestId) rows.push({ label: 'Request', value: requestId, mono: true });
  if (status === 'unknown') {
    return { ...base, heading: 'Creation request', statusLabel: 'Unknown', tone: 'warn', rows, linkConversationId: null, linkLabel: '', note: 'No attributable outcome is retained for this request; do not infer success.', summary: joinParts(['Create · unknown request', requestId && shortId(requestId), onPeer(peer)]) };
  }
  const productId = str(result['product_conversation_id']);
  const publication = isRecord(result['publication']) ? result['publication'] : null;
  const published = publication && publication['kind'] === 'available' ? str(publication['conversation_id']) : null;
  const objective = str(request['objective']);
  const op = str(request['op']);
  if (op === 'create' || (op === null && status === 'accepted')) {
    const workspace = workspaceLabel(request['workspace']);
    rows.push({ label: 'Workspace', value: workspace });
    if (objective) rows.push({ label: 'Objective', value: clip(objective, 240) });
    if (productId) rows.push({ label: 'Conversation', value: productId, mono: true });
    const accepted = status === 'accepted';
    return {
      ...base,
      heading: 'Create conversation',
      statusLabel: accepted ? 'Accepted' : titleCase(status),
      tone: accepted ? 'ok' : 'neutral',
      rows,
      linkConversationId: null,
      linkLabel: 'Open conversation',
      note: accepted ? 'Accepted; the conversation is not necessarily ready or started.' : null,
      summary: joinParts(['Create', cwd && clip(cwd, 50), workspace, titleCase(status), onPeer(peer)]),
    };
  }
  const stage = str(result['provisioning_stage']);
  const executionRecord = isRecord(result['initial_objective_execution']) ? result['initial_objective_execution'] : null;
  const execution = executionRecord ? str(executionRecord['status']) : null;
  const executionReason = executionRecord ? str(executionRecord['reason']) : null;
  if (stage) rows.push({ label: 'Stage', value: titleCase(stage) });
  if (execution) rows.push({ label: 'Objective', value: executionReason ? `${titleCase(execution)}: ${clip(executionReason, 300)}` : titleCase(execution) });
  if (productId) rows.push({ label: 'Conversation', value: productId, mono: true });
  const historical = publication !== null && publication['kind'] === 'historical';
  const error = str(result['error']);
  return {
    ...base,
    heading: 'Creation status',
    statusLabel: titleCase(status),
    tone: error ? 'bad' : status === 'published' || published ? 'ok' : 'neutral',
    rows,
    linkConversationId: local && published !== null ? productId : null,
    linkLabel: 'Open conversation',
    note: historical ? 'The original publication is historical and has no live route.' : null,
    error,
    summary: joinParts(['Creation', titleCase(status), stage && titleCase(stage), execution && `objective ${execution.replace(/_/g, ' ')}`, onPeer(peer)]),
  };
}

const RENAME_STATUS: Record<string, { label: string; tone: Tone }> = {
  applied: { label: 'Applied', tone: 'ok' },
  replayed: { label: 'Replayed', tone: 'ok' },
  stale: { label: 'Stale', tone: 'warn' },
  conflict: { label: 'Conflict', tone: 'bad' },
  not_found: { label: 'Not found', tone: 'bad' },
  unavailable: { label: 'Unavailable', tone: 'bad' },
  unknown: { label: 'Unknown', tone: 'warn' },
  detail: { label: 'Detail', tone: 'neutral' },
};

function parseRename(input: Json, result: unknown): ActionView | null {
  if (!isRecord(result)) return null;
  const request = requestOf(input);
  const peer = peerLabel(input['instance']);
  const local = peer === null;
  const status = str(result['status']);
  const meta = status ? RENAME_STATUS[status] : undefined;
  if (!status || !meta) return null;
  const receipt = isRecord(result['receipt']) ? result['receipt'] : null;
  const title = (receipt && str(receipt['title'])) ?? str(request['title']);
  const productId = (receipt && str(receipt['product_conversation_id'])) ?? str(request['product_conversation_id']);
  const rows: ActionRow[] = [];
  if (title) rows.push({ label: 'Title', value: clip(title, 200) });
  if (productId) rows.push({ label: 'Conversation', value: productId, mono: true });
  const reference = str(request['reference']);
  if (reference) rows.push({ label: 'Reference', value: reference, mono: true });
  const operationId = str(request['operation_id']) ?? (receipt && str(receipt['operation_id']));
  if (operationId) rows.push({ label: 'Operation', value: operationId, mono: true });
  const op = str(request['op']);
  const verb = op === 'detail' || status === 'detail' ? 'Rename detail' : 'Rename';
  const historical = result['historical'] === true;
  const next = historical ? 'Historical receipt: the conversation may no longer exist, so no link is offered.' : str(result['next']);
  return {
    kind: 'action',
    tool: 'rename_conversation',
    peer,
    heading: verb === 'Rename' ? 'Rename conversation' : 'Rename detail',
    statusLabel: meta.label,
    tone: meta.tone,
    rows,
    linkConversationId: local && status === 'applied' && !historical ? productId : null,
    linkLabel: 'Open conversation',
    note: next,
    error: null,
    summary: verb === 'Rename detail'
      ? joinParts(['Rename detail', reference && clip(reference, 40), onPeer(peer)])
      : joinParts([title ? `Rename → "${clip(title, 60)}"` : 'Rename', meta.label, onPeer(peer)]),
  };
}

const CONTINUE_STATUS: Record<string, { label: string; tone: Tone }> = {
  accepted: { label: 'Continued', tone: 'ok' },
  already_exists: { label: 'Already continued', tone: 'ok' },
  dispatch_failed: { label: 'Dispatch failed', tone: 'bad' },
};

function parseContinue(input: Json, result: unknown): ActionView | null {
  if (!isRecord(result)) return null;
  const peer = peerLabel(input['instance']);
  const status = str(result['status']);
  const meta = status ? CONTINUE_STATUS[status] : undefined;
  const conversationId = str(result['conversation_id']);
  if (!status || !meta || !conversationId) return null;
  const rows: ActionRow[] = [{ label: 'Successor', value: str(result['slug']) ?? conversationId, mono: true }];
  const predecessor = str(input['predecessor_transcript_id']);
  if (predecessor) rows.push({ label: 'Predecessor', value: predecessor, mono: true });
  const error = str(result['error']);
  return {
    kind: 'action',
    tool: 'continue_conversation',
    peer,
    heading: 'Continue conversation',
    statusLabel: meta.label,
    tone: meta.tone,
    rows,
    linkConversationId: peer === null ? conversationId : null,
    linkLabel: 'Open successor',
    note: status === 'accepted' ? 'The successor was created from the retained summary; its opening message is system-generated.' : null,
    error,
    summary: joinParts(['Continue', str(result['slug']) ?? shortId(conversationId), meta.label, onPeer(peer)]),
  };
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

export type CoordinatorToolView = InspectView | DecideView | SendView | AnswerView | WatchView | ActionView;

/**
 * Parse a successful tool result. Returns `null` for error results, plain
 * text, or any shape the server does not emit for this tool.
 */
export function parseCoordinatorToolResult(
  name: string,
  input: Record<string, unknown>,
  resultText: string,
  options: { isError?: boolean | undefined; displayData?: unknown } = {},
): CoordinatorToolView | null {
  if (options.isError || !isCoordinatorManagementTool(name)) return null;
  const result = parseJson(resultText);
  if (result === null) return null;
  switch (name) {
    case 'inspect_task_proposal': return parseInspect(input, result);
    case 'decide_task_proposal': return parseDecide(input, result);
    case 'send_conversation_message': return parseSend(input, result, options.displayData);
    case 'answer_conversation_question': return parseAnswer(input, result);
    case 'watch_conversation':
    case 'unwatch_conversation':
    case 'list_watched_conversations': return parseWatch(name, input, result);
    case 'create_conversation': return parseCreate(input, result);
    case 'rename_conversation': return parseRename(input, result);
    case 'continue_conversation': return parseContinue(input, result);
    default: return null;
  }
}

export function summarizeView(view: CoordinatorToolView): string {
  switch (view.kind) {
    case 'inspect':
      if (view.state === 'pending') {
        return joinParts([view.title && clip(view.title, 70), priorityLabel(view.priority), 'pending', view.taskFile && clip(view.taskFile, 50), onPeer(view.peer)]);
      }
      return joinParts([view.state === 'withheld' ? 'Plan withheld' : 'Not waiting on a plan', view.reason && clip(view.reason, 60), view.conversationState, onPeer(view.peer)]);
    case 'decide':
      return joinParts([view.decisionLabel, view.outcomeLabel, view.feedback && `"${clip(view.feedback, 50)}"`, view.productConversationId && `conversation ${shortId(view.productConversationId)}`, onPeer(view.peer)]);
    case 'send':
      return joinParts([`${sendOutcomeLabel(view)} → ${clip(view.recipient, 40)}`, onPeer(view.peer), view.preview && `"${clip(view.preview, 50)}"`, view.outcome === 'rejected' && (view.remote?.rejectionCode ?? view.local?.reason_code)]);
    case 'answer': {
      const first = view.questions[0];
      const more = view.questions.length > 1 ? `(+${view.questions.length - 1} more)` : '';
      return joinParts([view.outcomeLabel, first && `"${clip(first.question, 40)}" → "${clip(first.answer, 30)}" ${more}`.trim(), onPeer(view.peer), view.outcome !== 'answered' && view.outcome !== 'replayed' && view.detail && clip(view.detail, 50)]);
    }
    case 'watch':
      return summarizeWatch(view);
    case 'action':
      return view.summary;
  }
}

function summarizeWatch(view: WatchView): string {
  switch (view.shape) {
    case 'local_list':
      return view.watches.length === 0
        ? 'No active watches'
        : view.watches.length === 1
          ? joinParts(['Watching', clip(view.watches[0]!.display_name ?? shortId(view.watches[0]!.product_conversation_id), 50), view.watches[0]!.current_state?.type])
          : `${view.watches.length} active watches`;
    case 'local_unwatch':
      return view.outcome.ended ? 'Watch ended' : 'Watch not found';
    case 'remote_subscription':
      return joinParts([`Watching ${shortId(view.row.productConversationId)}`, view.row.eventProfile, view.row.state.replace(/_/g, ' '), onPeer(view.peer)]);
    case 'remote_unwatch':
      return joinParts([view.remoteConfirmed ? 'Watch ended (remote confirmed)' : view.localStopped ? 'Stopped locally; remote not confirmed' : 'Watch not stopped', shortId(view.productConversationId), onPeer(view.peer)]);
    case 'remote_list':
      return joinParts([`${view.rows.length} ${view.rows.length === 1 ? 'watch' : 'watches'}${view.hasMore ? '+' : ''}`, onPeer(view.peer), view.hasMore && 'more pages']);
  }
}

export function summarizeCoordinatorToolResult(
  name: string,
  input: Record<string, unknown>,
  resultText: string,
  options: { isError?: boolean | undefined; displayData?: unknown } = {},
): string | null {
  const view = parseCoordinatorToolResult(name, input, resultText, options);
  return view ? summarizeView(view) : null;
}

/** One-line description of what was requested, usable before a result lands. */
export function summarizeCoordinatorToolInput(
  name: string,
  input: Record<string, unknown>,
  options: { preview?: boolean | undefined } = {},
): string | null {
  const preview = options.preview !== false;
  const peer = peerLabel(input['instance']);
  const conversation = str(input['product_conversation_id']);
  const conversationText = conversation ? `conversation ${shortId(conversation)}` : null;
  switch (name) {
    case 'inspect_task_proposal':
      return joinParts(['Inspect plan', conversationText, onPeer(peer)]);
    case 'decide_task_proposal': {
      const requested = readDecisionInput(input);
      const feedback = requested?.feedback;
      return joinParts([requested ? DECISION_VERB[requested.action] : 'Decide', preview && feedback && `"${clip(feedback, 50)}"`, conversationText, onPeer(peer)]);
    }
    case 'send_conversation_message': {
      const target = str(input['target']);
      const message = str(input['message']);
      const separator = target ? target.indexOf(':') : -1;
      const targetText = target && separator > 0 ? `${target.slice(0, separator + 1)}${shortId(target.slice(separator + 1))}` : target;
      return joinParts([targetText && `→ ${targetText}`, onPeer(peer), preview && message && `"${clip(message, 60)}"`]) || null;
    }
    case 'answer_conversation_question': {
      const questions = answerQuestions(input);
      const first = questions[0];
      if (!first) return joinParts(['Answer question', onPeer(peer)]);
      if (!preview) return joinParts([`Answer ${questions.length} ${questions.length === 1 ? 'question' : 'questions'}`, onPeer(peer)]);
      const more = questions.length > 1 ? `(+${questions.length - 1} more)` : '';
      return joinParts([`"${clip(first.question, 40)}" → "${clip(first.answer, 30)}" ${more}`.trim(), onPeer(peer)]);
    }
    case 'watch_conversation':
      return joinParts(['Watch', conversationText, onPeer(peer)]);
    case 'unwatch_conversation':
      return joinParts(['Unwatch', conversationText, onPeer(peer)]);
    case 'list_watched_conversations': {
      const request = requestOf(input);
      const listPeer = peerLabel(request['instance']);
      return listPeer ? joinParts(['List watches', onPeer(listPeer)]) : 'List local watches';
    }
    case 'create_conversation': {
      const request = requestOf(input);
      const op = str(request['op']);
      const cwd = str(request['cwd']);
      if (op === 'read') return joinParts(['Creation status', str(request['request_id']) && shortId(String(request['request_id'])), onPeer(peer)]);
      if (op === 'options') return joinParts(['Create options', cwd && clip(cwd, 60), onPeer(peer)]);
      return joinParts(['Create', cwd && clip(cwd, 50), workspaceLabel(request['workspace']), onPeer(peer)]);
    }
    case 'rename_conversation': {
      const request = requestOf(input);
      const op = str(request['op']);
      const title = str(request['title']);
      if (op === 'detail') return joinParts(['Rename detail', str(request['reference']) && clip(String(request['reference']), 40), onPeer(peer)]);
      if (op === 'read') return joinParts(['Rename status', onPeer(peer)]);
      return joinParts([title ? `Rename → "${clip(title, 60)}"` : 'Rename', onPeer(peer)]);
    }
    case 'continue_conversation':
      return joinParts(['Continue', conversationText, onPeer(peer)]);
    default:
      return null;
  }
}

/**
 * Expanded-card input line: the one-line request header followed by the full
 * free text the Coordinator authored (message, feedback, objective, answers),
 * which the compact summary only previews.
 */
export function formatCoordinatorToolInputDisplay(
  name: string,
  input: Record<string, unknown>,
): { display: string; isMultiline: boolean } | null {
  const header = summarizeCoordinatorToolInput(name, input, { preview: false });
  if (!header) return null;
  let body: string | null = null;
  switch (name) {
    case 'send_conversation_message':
      body = str(input['message']);
      break;
    case 'decide_task_proposal':
      body = readDecisionInput(input)?.feedback ?? null;
      break;
    case 'create_conversation':
      body = str(requestOf(input)['objective']);
      break;
    case 'answer_conversation_question':
      body = answerQuestions(input).map((entry) => `${entry.question} → ${entry.answer}`).join('\n') || null;
      break;
    default:
      break;
  }
  return body ? { display: `${header}\n${body}`, isMultiline: true } : { display: header, isMultiline: false };
}
