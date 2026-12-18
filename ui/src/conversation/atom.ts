import * as v from 'valibot';
import type { ContinuationOpeningView } from '../generated/ContinuationOpeningView';
import { reconcileOpening } from './opening';
import type { ConversationState, Message, Conversation, QueuedSteeringMessage } from '../api';
import type { ErrorPresentation } from '../errorPresentation';
import type { BashToolProgress } from '../generated/sse';
import type { LlmAttemptReason, WorkScopeInventory } from '../generated/sse';
import type { ConvStateKind } from '../generated/ConvStateKind';
import {
  SseTokenDataSchema,
  SseStateChangeDataSchema,
  SseMessageDataSchema,
  SseMessageUpdatedDataSchema,
  SseBashToolProgressDataSchema,
  SseAgentDoneDataSchema,
  SseLlmFirstByteDataSchema,
  SseLlmAttemptDataSchema,
  SseConversationUpdateDataSchema,
  SseBrowserSessionStateDataSchema,
  SseSteerMessageQueuedDataSchema,
  SseSteerMessageCancelledDataSchema,
  SseRateLimitSnapshotDataSchema,
  SseWorkScopeUpdateDataSchema,
  SseErrorDataSchema,
  SseSubAgentActivityDataSchema,
  type SubAgentActivityData,
} from '../sseSchemas';
import { getToolActivity } from './toolActivity';
import { parseConversationState } from '../utils';

export interface StreamingBuffer {
  text: string;
  lastSequence: number;
  startedAt: number;
  /** The server-allocated `request_id` from the inbound `Token` SSE events.
   *  When the LLM request finalizes, the server uses this same id as the
   *  resulting `AssistantMessage.message_id`. The UI keys its streaming
   *  render unit by `request_id` and its eventual `agent_turn` render unit
   *  by `message_id` — they match, so the streaming → sent transition is
   *  an in-place keyed update on a single render unit, symmetric to
   *  REQ-MLRU-001's pending_user → user pattern. */
  requestId: string;
}

/** A pending child's live status as projected onto the parent's stream
 *  (`sub_agent_activity`). Timestamps are unix ms, converted from the wire's
 *  RFC3339 strings once at the boundary. */
export interface SubAgentActivityView {
  agentId: string;
  childId: string;
  state: ConvStateKind;
  tool: string | null;
  stateUpdatedAt: number;
  retry: {
    attempt: number;
    maxAttempts: number;
    reason: LlmAttemptReason;
    retryAt: number;
  } | null;
  /** Set while the child waits for its credential source to recover. */
  reconnect: { deadlineAt: number } | null;
}

export function subAgentActivityFromWire(wire: SubAgentActivityData): SubAgentActivityView {
  return {
    agentId: wire.agent_id,
    childId: wire.child_id,
    state: wire.state,
    tool: wire.tool,
    stateUpdatedAt: Date.parse(wire.state_updated_at),
    retry: wire.retry
      ? {
          attempt: wire.retry.attempt,
          maxAttempts: wire.retry.max_attempts,
          reason: wire.retry.reason,
          retryAt: Date.parse(wire.retry.retry_at),
        }
      : null,
    reconnect: wire.reconnect ? { deadlineAt: Date.parse(wire.reconnect.deadline_at) } : null,
  };
}

export type UIError =
  | { type: 'ParseError'; raw: string }
  | { type: 'BackendError'; message: string }
  | { type: 'ConnectionFailed'; retriesExhausted: boolean };

export interface MessageRange {
  start: number;
  end: number;
}

export interface EventGap {
  expectedNextEventSeq: number;
  firstBufferedEventSeq: number;
}

export interface PendingMessagePatch {
  eventSeq: number;
  displayData?: Record<string, unknown>;
  content?: Message['content'];
  durationMs?: number;
}

export interface LiveBashProgress {
  sequenceId: number;
  progress: BashToolProgress;
}

export interface PendingMessagePatchState {
  /** Highest patch event seq already materialized onto this message id, whether
   *  the patch landed live against an existing message or was replayed later
   *  from pending state after the message row arrived. The current wire has no
   *  per-message version, so event sequence is the patch freshness key. */
  lastAppliedPatchEventSeq: number;
  /** Deferred patches for a missing message target, kept in ascending event
   *  order and replayed once a later `sse_message` creates/upserts the row. */
  patches: PendingMessagePatch[];
}

export interface ConversationAtom {
  opening: ContinuationOpeningView | null;
  conversationId: string | null;
  conversation: Conversation | null;
  phase: ConversationState;
  phaseLastAppliedEventSeq: number;
  conversationLastAppliedEventSeq: number;
  messages: Message[];
  /** Durable server-authoritative messages awaiting steering delivery. */
  steeringMessages: QueuedSteeringMessage[];
  contextWindow: { used: number };
  systemPrompt: string | null;
  /** Identity of the server-side in-memory sequence/replay incarnation. */
  streamIncarnation: string | null;
  lastAppliedEventSeq: number;
  bufferedEventEnvelopes: Record<number, SSEAction>;
  eventGap: EventGap | null;
  contiguousMessageHighWater: number;
  messageRanges: MessageRange[];
  transcriptGeneration: number | null;
  transcriptCoverage: 'tail' | 'complete';
  pendingMessagePatches: Record<string, PendingMessagePatchState>;
  /** Bounded ephemeral bash output snapshots, removed when final results land. */
  liveBashProgress: Record<string, LiveBashProgress>;
  streamingBuffer: StreamingBuffer | null;
  uiError: UIError | null;
  /** `Date.now()` when the current `tool_executing` phase began. Reset on
   *  each new tool (a single agent turn may execute many tools sequentially).
   *  `null` when not in `tool_executing`. Used by StateBar to render a live
   *  elapsed-time counter. */
  toolExecutingStartedAt: number | null;
  /** Server clock (unix ms) at which the conversation entered its current
   *  `phase`. Sourced from `StateChange.state_updated_at` and from
   *  `Init.conversation.state_updated_at`, both RFC3339 strings on the
   *  wire that the SSE-handler converts to ms via `Date.parse(s)` once.
   *  `null` until the first Init/StateChange lands. Used by StateBar to
   *  render the working-phase elapsed counter; survives reconnect /
   *  reload because the value is server-authoritative (REQ-WPV-001). */
  phaseStateUpdatedAt: number | null;
  /** Client-clock (unix ms) of the most recent SSE event observed on this
   *  connection — any named event, including the typed `ping` keep-alive.
   *  Initialised to `Date.now()` on creation; bumped by every wire-event
   *  reducer action. Used by the heartbeat watchdog (REQ-WPV-004): when
   *  `connectionState === 'live'` AND the phase is working AND
   *  `now() - lastSseEventAt > HEARTBEAT_WATCHDOG_MS`, the StateBar
   *  surfaces a "no signal from server for Ns" degraded indicator. */
  lastSseEventAt: number;
  /** Request id of the LLM request whose first byte has been observed on
   *  this turn, or `null` if no first-byte marker has arrived since the
   *  last phase entry. Set by the `sse_llm_first_byte` reducer; cleared
   *  on every `state_change` event (the phase-entry edge — every new
   *  llm_requesting attempt starts in pre-first-byte) and on the
   *  turn-terminal `agent_done` event. Drives REQ-WPV-007's
   *  `awaiting LLM response Ns` → `streaming` transition in the StateBar and the
   *  pending bubble's spec-level `placeholder → streaming` edge
   *  (REQ-WPV-006). */
  firstByteRequestId: string | null;
  /** Per-turn retry context: most recent `LlmAttempt` for the current
   *  turn (specs/llm-retry-visibility/ REQ-LRV-001 / REQ-WPV-003). The
   *  StateBar composes "(retry K/N <reason>)" from these fields and
   *  appends as a suffix to the base reason. `null` when no retry has
   *  fired this turn. Cleared on `agent_done` (success) and on terminal
   *  `error` events; survives intra-turn phase transitions
   *  (llm_requesting → tool_executing) per REQ-WPV-003's `executing bash
   *  12s (retry 2/5)` example. */
  turnRetryContext: {
    attempt: number;
    maxAttempts: number;
    reason: LlmAttemptReason;
    /** Human-rendered reason ("rate limit", "server error",
     *  "model overloaded", "network error"). Source of truth lives on the client because
     *  the wire transport is the snake_case enum. */
    reasonText: string;
    backingOffMs: number;
    /** unix ms; converted from the wire's RFC3339 string once. `null`
     *  when the wire omitted the field (non-rate-limit retries; rate
     *  limits whose 429 didn't include a reset timestamp). */
    resetsAt: number | null;
  } | null;
  /** Per-connection generation that produced the events this atom has accepted.
   *  `null` until `connection_opened` lands. Stamped wire actions are accepted
   *  only when their epoch matches this field, so neither an unestablished nor
   *  a stale connection can mutate the atom.
   *
   *  Strictly monotonic within a single useConnection mount lifetime:
   *  a stale OPEN_SSE executor closure that fires after a newer one cannot
   *  regress the value. On hook remount (e.g. revisiting the same slug after
   *  navigation), the hook explicitly dispatches `connection_reset` to null
   *  this field before the new generation's `connection_opened` arrives. */
  connectionEpoch: number | null;
  /** Coarse connection lifecycle state, dispatched from `useConnection` so
   *  the UI can render a connecting/live/reconnecting/failed indicator
   *  without inferring from event timing. Always stamped with the connection
   *  epoch (rejected if stale). */
  connectionState: 'connecting' | 'live' | 'reconnecting' | 'failed';
  /** Full work-scope resource inventory (bash handles, tmux, browser) for the
   *  scope this conversation resolves to (REQ-WSUI-010). `null` until the
   *  initial `GET /api/work-scope/:scope_key/inventory` fetch or the first
   *  `work_scope_update` SSE event lands. The push carries a complete snapshot
   *  (REQ-WSUI-007), so the reducer replaces this field wholesale rather than
   *  merging — there is no partial state to reconcile. */
  workScope: WorkScopeInventory | null;
  /** Latest live activity per pending sub-agent run, keyed by `agentId`.
   *  Replaced by each Init snapshot, upserted by `sub_agent_activity`
   *  events, cleared on `agent_done`. The parent's own retry context stays
   *  in `turnRetryContext`; this never feeds the StateBar. */
  subAgentActivity: Readonly<Record<string, SubAgentActivityView>>;
}

export interface InitPayload {
  opening: ContinuationOpeningView | null;
  conversation: Conversation;
  messages: Message[];
  steeringMessages: QueuedSteeringMessage[];
  phase: ConversationState;
  contextWindow: { used: number };
  transcriptGeneration: number;
  streamIncarnation: string;
  /** Legacy wire `last_sequence_id` converted at the UI boundary. This is an
   *  event-sequence cursor, not transcript message availability. */
  lastAppliedEventSeq: number;
  /** ReplayRing anchor: event seq of the last applied SSE event at subscribe
   *  time. Every entry in `pendingEvents` has
   *  `sequence_id > pendingAnchorSequenceId`. On fresh-connect the init
   *  reducer seeds `lastAppliedEventSeq` from this value so the pending replay
   *  helper accepts the next contiguous entry instead of treating the whole
   *  ring as already applied. */
  pendingAnchorSequenceId: number;
  /** ReplayRing contents at subscribe time. Each entry is a wire-format
   *  `SseWireEvent` (snake_case fields, `type` discriminator). Validated
   *  per-entry at apply time via the existing per-event valibot schemas;
   *  malformed entries are skipped without crashing the whole init. */
  pendingEvents: unknown[];
   /** True iff the server-side ring overflowed since the last anchor. The DB
    *  snapshot remains authoritative, but the client must not pretend it
    *  applied unseen events contiguously across the missing gap. */

  pendingTruncated: boolean;
  transcriptCoverage: 'complete' | 'tail' | 'preserve';
  /** Activity snapshot for the children pending at subscribe time. */
  subAgentActivity: SubAgentActivityView[];
}

// Task 02675: every wire-originated SSE action carries a `sequenceId` from
// the server's per-conversation monotonic counter. The reducer routes each
// one through a single `applyIfNewer` guard — see the comment on that helper
// for the contract.
//
// Task 08683: every wire-originated SSE action carries the `epoch` matching
// the `OPEN_SSE` generation that produced it. The reducer rejects such
// actions when `epoch !== atom.connectionEpoch`, closing the
// cross-conversation contamination window where a stale EventSource fires into
// a freshly-navigated atom.
//
// Client-originated actions take a different guard: the call site captures the
// conversationId at dispatch time and stamps it as `expectedConversationId`.
// The reducer drops the action when the atom is no longer that conversation,
// closing the contamination window where a slug-bound dispatch captured by an
// in-flight `await api.foo(...)` resolves after the user has navigated away.
export type SSEAction =
  | { type: 'sse_init'; payload: InitPayload; epoch?: number; connectionId?: symbol }
  | { type: 'sse_message'; opening: ContinuationOpeningView | null; message: Message; sequenceId: number; epoch?: number }
  | {
      type: 'sse_message_updated';
      opening: ContinuationOpeningView | null;
      sequenceId: number;
      messageId: string;
      transcriptGeneration?: number;
      displayData?: Record<string, unknown>;
      content?: Message['content'];
      /** Typed tool-execution duration; present only for tool-result updates. */
      durationMs?: number;
      epoch?: number;
    }
  | {
      type: 'sse_bash_tool_progress';
      sequenceId: number;
      toolUseId: string;
      progress: BashToolProgress;
      epoch?: number;
    }
  | {
      type: 'sse_state_change';
      sequenceId: number;
      phase: ConversationState;
      /** Server clock (unix ms) for the new phase's entry time. Converted
       *  from the wire's RFC3339 `state_updated_at` once at the SSE
       *  handler boundary; the reducer stores it on the atom as a number
       *  (REQ-WPV-001). */
      stateUpdatedAt: number;
      /** Error presentation (#175): kind + auto-retry/user-resume policy,
       *  present when the new phase carries an error. */
      error?: ErrorPresentation;
      epoch?: number;
    }
  | { type: 'sse_agent_done'; sequenceId: number; epoch?: number }
  | { type: 'sse_token'; sequenceId: number; delta: string; requestId: string; epoch?: number }
  | {
      // REQ-WPV-007: first-byte marker for the LLM request identified by
      // `requestId`. The reducer stamps this on the atom so the StateBar
      // can switch from `awaiting LLM response Ns` to `streaming` (no counter); the
      // pending bubble's spec-level `placeholder → streaming` edge is
      // also gated by this signal (REQ-WPV-006). Emitted exactly once
      // per request; never on requests that error before any tokens.
      type: 'sse_llm_first_byte';
      sequenceId: number;
      requestId: string;
      epoch?: number;
    }
  | {
      // REQ-LRV-001 + REQ-WPV-003: per-turn retry context populator.
      // Emitted from the executor's Effect::ScheduleRetry handler
      // immediately before the spawned backoff sleep. The reducer
      // stamps `turnRetryContext` on the atom; the StateBar appends
      // "(retry K/N <reason>)" to the base reason.
      type: 'sse_llm_attempt';
      sequenceId: number;
      attempt: number;
      maxAttempts: number;
      reason: LlmAttemptReason;
      backingOffMs: number;
      /** unix ms; null when the wire omitted the field. */
      resetsAt: number | null;
      epoch?: number;
    }
  | { type: 'sse_conversation_update'; sequenceId: number; updates: Partial<Conversation>; epoch?: number }
  | { type: 'sse_browser_session_state'; sequenceId: number; active: boolean; epoch?: number }
  | {
      type: 'sse_steer_message_queued';
      sequenceId: number;
      message: QueuedSteeringMessage;
      epoch?: number;
    }
  | {
      type: 'sse_steer_message_cancelled';
      sequenceId: number;
      messageId: string;
      epoch?: number;
    }
  // REQ-WSUI-007 / REQ-WSUI-010: full-snapshot work-scope inventory push.
  // The wire payload carries the complete `WorkScopeInventory` for the
  // scope; the reducer replaces `workScope` wholesale (no delta merge).
  // The initial pull (REQ-WSUI-006) is seeded as panel-local state, not
  // through the atom, so the SSE push is the only writer of this field.
  | {
      type: 'sse_work_scope_update';
      sequenceId: number;
      inventory: WorkScopeInventory;
      epoch?: number;
    }
  | {
      type: 'sse_sub_agent_activity';
      sequenceId: number;
      activity: SubAgentActivityView;
      epoch?: number;
    }
  // `sequenceId` is present when the error originated on the wire (server's
  // monotonic counter) and absent when it was synthesized client-side for a
  // schema / parse violation in useConnection.ts. Wire-originated errors are
  // routed through `applyIfNewer` so a replay after reconnect cannot re-pop a
  // toast the user already dismissed; client-synthesized errors are not part
  // of the server's total order and apply unconditionally.
  | { type: 'sse_error'; error: UIError; sequenceId?: number; epoch?: number }
  | { type: 'sse_sequence_consumed'; sequenceId: number; epoch?: number }
  | { type: 'clear_error' }
  // Synthesized by `useConnection` when an `OPEN_SSE` effect fires.
  // Carries the connection generation that just opened, so the atom can
  // start accepting events stamped with that epoch and reject events
  // stamped with any prior generation.
  | { type: 'connection_opened'; epoch: number; connectionId?: symbol }
  // Synthesized by `useConnection` on hook mount, before any `OPEN_SSE`.
  // Nulls `connectionEpoch` so the new machine's first `connection_opened`
  // is accepted even when the atom retains a higher epoch from a prior
  // visit. Carries no epoch itself — see comment above on the action class.
  | { type: 'connection_reset' }
  // Synthesized by `useConnection` on EVERY named SSE event (including
  // the typed `ping` keep-alive) before delegating to per-event reducer
  // handling. Bumps `lastSseEventAt` so the heartbeat watchdog can
  // distinguish "no signal" from "slow LLM stream still emitting".
  // No `epoch` — the watchdog is a client-side measurement of local
  // silence, not a server-stream state, so a stale executor's late
  // event-observed bump is benign (the worst it does is delay a
  // genuine watchdog trip by one tick).
  | { type: 'sse_event_observed' }
  // Coarse connection lifecycle indicator, dispatched from useConnection.
  | {
      type: 'connection_state';
      state: 'connecting' | 'live' | 'reconnecting' | 'failed';
      epoch?: number;
    }
   // Client-originated optimistic phase change. No sequence_id — not part of
   // the server's total order. Mutates `phase` only; does not touch
   // `lastAppliedEventSeq`. The authoritative server-side phase change arrives

  // later via `sse_state_change` and overrides this if it differs.
  | {
      type: 'local_phase_change';
      phase: ConversationState;
      expectedConversationId: string;
    }
  // Client-originated optimistic conversation update (e.g. model swap confirmation).
  | {
      type: 'local_conversation_update';
      updates: Partial<Conversation>;
      expectedConversationId: string;
    }
  | {
      type: 'local_steer_message_cancelled';
      messageId: string;
      expectedConversationId: string;
    }
  | {
      type: 'set_initial_data';
      opening?: ContinuationOpeningView | null;
      conversationId: string;
      conversation: Conversation;
      messages: Message[];
      phase: ConversationState;
      contextWindow: { used: number };
      transcriptGeneration?: number;
      transcriptCoverage?: 'tail' | 'complete';
      eventCursorFloor?: number;
      reset?: boolean;
    }
  | {
      type: 'merge_conversation_data';
      conversationId: string;
      conversation: Conversation;
      messages: Message[];
      phase: ConversationState;
      contextWindow: { used: number };
      transcriptGeneration?: number;
      transcriptCoverage?: 'tail' | 'complete';
      eventCursorFloor?: number;
      snapshotStartedAtEventSeq: number;
    }
  | {
      type: 'set_system_prompt';
      systemPrompt: string | null;
      expectedConversationId: string;
    };

export function createInitialAtom(): ConversationAtom {
  return {
    conversationId: null,
    opening: null,
    conversation: null,
    phase: { type: 'idle' },
    phaseLastAppliedEventSeq: 0,
    conversationLastAppliedEventSeq: 0,
    messages: [],
    steeringMessages: [],
    contextWindow: { used: 0 },
    systemPrompt: null,
    streamIncarnation: null,
    lastAppliedEventSeq: 0,
    bufferedEventEnvelopes: {},
    eventGap: null,
    contiguousMessageHighWater: 0,
    messageRanges: [],
    transcriptGeneration: null,
    transcriptCoverage: 'tail',
    pendingMessagePatches: {},
    liveBashProgress: {},
    streamingBuffer: null,
    uiError: null,
    toolExecutingStartedAt: null,
    phaseStateUpdatedAt: null,
    lastSseEventAt: Date.now(),
    firstByteRequestId: null,
    turnRetryContext: null,
    connectionEpoch: null,
    connectionState: 'connecting',
    workScope: null,
    subAgentActivity: {},
  };
}

/** Human-rendered prose for an `LlmAttemptReason`. The wire transports
 *  the snake_case enum; this function is the single source of truth for
 *  the user-facing strings the StateBar appends in `(retry K/N <reason>)`.
 *  Specs: `specs/llm-retry-visibility/` REQ-LRV-002 + the consumer's
 *  `render_retry_modifier_for` helper. */
export function llmAttemptReasonText(reason: LlmAttemptReason): string {
  switch (reason) {
    case 'rate_limit':
      return 'rate limit';
    case 'server_error':
      return 'server error';
    case 'server_overloaded':
      return 'model overloaded';
    case 'network':
      return 'network error';
    case 'timed_out':
      return 'request timeout';
  }
}

function normalizeMessageSequences(messages: Message[]): number[] {
  return [...new Set(messages.map((m) => m.sequence_id).filter((n) => Number.isFinite(n)))].sort((a, b) => a - b);
}

function buildMessageRangesFromSequences(sequences: number[]): MessageRange[] {
  if (sequences.length === 0) return [];
  const ranges: MessageRange[] = [];
  let start = sequences[0]!;
  let end = sequences[0]!;
  for (const seq of sequences.slice(1)) {
    if (seq === end + 1) {
      end = seq;
      continue;
    }
    ranges.push({ start, end });
    start = seq;
    end = seq;
  }
  ranges.push({ start, end });
  return ranges;
}

function deriveMessageSyncState(messages: Message[]): Pick<ConversationAtom, 'messageRanges' | 'contiguousMessageHighWater'> {
  const sequences = normalizeMessageSequences(messages);
  return {
    messageRanges: buildMessageRangesFromSequences(sequences),
    contiguousMessageHighWater: sequences.length === 0 ? 0 : sequences[sequences.length - 1]!,
  };
}

function withDerivedMessageSyncState(atom: ConversationAtom, messages: Message[]): ConversationAtom {
  return { ...atom, messages, ...deriveMessageSyncState(messages) };
}

function latestMessagePatchEventSeq(state: PendingMessagePatchState): number {
  return Math.max(
    state.lastAppliedPatchEventSeq,
    ...state.patches.map((patch) => patch.eventSeq),
  );
}

function mergeMessagesByIdentity(existing: Message[], incoming: Message[], preserveExistingMessageIds = new Set<string>()): Message[] {
  const byMessageId = new Map<string, Message>();
  const bySequenceId = new Map<number, Message>();

  const upsert = (message: Message) => {
    if (preserveExistingMessageIds.has(message.message_id) && byMessageId.has(message.message_id)) return;
    const priorByMessageId = byMessageId.get(message.message_id);
    if (priorByMessageId) bySequenceId.delete(priorByMessageId.sequence_id);
    const priorBySequenceId = bySequenceId.get(message.sequence_id);
    if (priorBySequenceId) byMessageId.delete(priorBySequenceId.message_id);
    byMessageId.set(message.message_id, message);
    bySequenceId.set(message.sequence_id, message);
  };

  for (const message of existing) upsert(message);
  for (const message of incoming) upsert(message);
  return [...byMessageId.values()].sort((a, b) => a.sequence_id - b.sequence_id);
}

function sortPendingPatches(patches: PendingMessagePatch[]): PendingMessagePatch[] {
  return [...patches].sort((a, b) => a.eventSeq - b.eventSeq);
}

/**
 * Centralized message-patch applicator for both live `sse_message_updated`
 * events and deferred replays from `pendingMessagePatches`.
 *
 * The current wire has no per-message version, so patch freshness is defined by
 * the SSE event sequence that carried the patch. Any patch whose `eventSeq` is
 * at or below the message id's `lastAppliedPatchEventSeq` is stale and becomes
 * an idempotent no-op. Applying a patch mutates only the message payload; it
 * must never advertise transcript availability by touching `messageRanges` or
 * `contiguousMessageHighWater`.
 */
function applyMessagePatch(
  message: Message,
  patch: PendingMessagePatch,
  lastAppliedPatchEventSeq: number,
): { message: Message; applied: boolean; lastAppliedPatchEventSeq: number } {
  if (patch.eventSeq <= lastAppliedPatchEventSeq) {
    return { message, applied: false, lastAppliedPatchEventSeq };
  }

  const existingDisplay = (message.display_data ?? {}) as Record<string, unknown>;
  let mergedDisplay = existingDisplay;
  if (patch.displayData !== undefined) {
    mergedDisplay = { ...existingDisplay, ...patch.displayData };
    const prevStarts = existingDisplay['tool_starts'];
    const nextStarts = patch.displayData['tool_starts'];
    const isObj = (v: unknown): v is Record<string, unknown> =>
      typeof v === 'object' && v !== null && !Array.isArray(v);
    if (isObj(prevStarts) && isObj(nextStarts)) {
      mergedDisplay = {
        ...mergedDisplay,
        tool_starts: { ...prevStarts, ...nextStarts },
      };
    }
  }

  const withDuration = patch.durationMs !== undefined ? { ...mergedDisplay, duration_ms: patch.durationMs } : mergedDisplay;
  const nextMessage = {
    ...message,
    ...((patch.displayData !== undefined || patch.durationMs !== undefined) && {
      display_data: withDuration,
    }),
    ...(patch.content !== undefined && { content: patch.content }),
  };

  return {
    message: nextMessage,
    applied: true,
    lastAppliedPatchEventSeq: patch.eventSeq,
  };
}

function storePendingMessagePatch(
  atom: ConversationAtom,
  messageId: string,
  patch: PendingMessagePatch,
): ConversationAtom {
  const existing = atom.pendingMessagePatches[messageId] ?? {
    lastAppliedPatchEventSeq: 0,
    patches: [],
  };
  const nextPatches = sortPendingPatches([...existing.patches, patch]);
  return {
    ...atom,
    pendingMessagePatches: {
      ...atom.pendingMessagePatches,
      [messageId]: {
        ...existing,
        patches: nextPatches,
      },
    },
  };
}

function applyPendingMessagePatchesToMessage(
  atom: ConversationAtom,
  message: Message,
): { atom: ConversationAtom; message: Message } {
  const pending = atom.pendingMessagePatches[message.message_id];
  if (!pending) return { atom, message };

  let nextMessage = message;
  let lastAppliedPatchEventSeq = pending.lastAppliedPatchEventSeq;
  for (const patch of pending.patches) {
    const applied = applyMessagePatch(nextMessage, patch, lastAppliedPatchEventSeq);
    nextMessage = applied.message;
    lastAppliedPatchEventSeq = applied.lastAppliedPatchEventSeq;
  }

  return {
    atom: {
      ...atom,
      pendingMessagePatches: {
        ...atom.pendingMessagePatches,
        [message.message_id]: {
          lastAppliedPatchEventSeq,
          patches: [],
        },
      },
    },
    message: nextMessage,
  };
}

function materializeMessages(atom: ConversationAtom, messages: Message[]): ConversationAtom {
  let nextAtom = atom;
  const materialized: Message[] = [];
  for (const message of messages) {
    let nextMessage = message;
    ({ atom: nextAtom, message: nextMessage } = applyPendingMessagePatchesToMessage(nextAtom, nextMessage));
    materialized.push(nextMessage);
  }
  materialized.sort((left, right) => left.sequence_id - right.sequence_id);
  const deliveredMessageIds = new Set(materialized.map((message) => message.message_id));
  return withDerivedMessageSyncState(
    {
      ...nextAtom,
      steeringMessages: nextAtom.steeringMessages.filter(
        (message) => !deliveredMessageIds.has(message.message_id),
      ),
    },
    materialized,
  );
}

function toolResultUseId(message: Message): string | null {
  if (message.message_type !== 'tool') return null;
  const content = message.content;
  if (!content || typeof content !== 'object' || Array.isArray(content)) return null;
  const id = (content as Record<string, unknown>)['tool_use_id'];
  return typeof id === 'string' ? id : null;
}

function withoutLiveBashProgress(atom: ConversationAtom, toolUseId: string | null): ConversationAtom {
  if (!toolUseId || atom.liveBashProgress[toolUseId] === undefined) return atom;
  const liveBashProgress = { ...atom.liveBashProgress };
  delete liveBashProgress[toolUseId];
  return { ...atom, liveBashProgress };
}

function clearProgressForMaterializedResults(
  live: ConversationAtom['liveBashProgress'],
  messages: readonly Message[],
): ConversationAtom['liveBashProgress'] {
  const completed = new Set(messages.map(toolResultUseId).filter((id): id is string => id !== null));
  if (completed.size === 0) return live;
  return Object.fromEntries(Object.entries(live).filter(([id]) => !completed.has(id)));
}

function clearStreamingBufferIfAffected(
  atom: ConversationAtom,
  affectedRequestId: string | null,
): ConversationAtom {
  if (!atom.streamingBuffer) return atom;
  if (affectedRequestId === null) return atom;
  if (atom.streamingBuffer.requestId !== affectedRequestId) return atom;
  return {
    ...atom,
    streamingBuffer: null,
  };
}

function currentStreamingRequestId(atom: ConversationAtom): string | null {
  return atom.firstByteRequestId ?? atom.streamingBuffer?.requestId ?? null;
}

function phaseAcceptsStreamingTokens(phase: ConversationState): boolean {
  return phase.type === 'llm_requesting'
    || (phase.type === 'server_overload_retrying' && phase.retryAt === null);
}

function phaseIsTerminalFailure(phase: ConversationState): boolean {
  return phase.type === 'error' || phase.type === 'recoverable_continuation_failure';
}

function observeOpening(current: ContinuationOpeningView | null, incoming: ContinuationOpeningView | null, conversationId: string | null, messageId?: string): ContinuationOpeningView | null {
  if (incoming && incoming.status !== 'none') {
    if (incoming.edge.successor_transcript_row_id !== conversationId) return current;
    if (messageId && incoming.status === 'accepted' && incoming.accepted_message_id !== messageId) return current;
  }
  return reconcileOpening(current, incoming);
}

function generationAfterObservation(
  local: number | null,
  incoming: number | null | undefined,
): number | null {
  if (incoming == null) return local;
  return local === null ? incoming : Math.max(local, incoming);
}

function applyWireActionBody(atom: ConversationAtom, action: SSEAction): ConversationAtom {
  switch (action.type) {
    case 'sse_message': {
      atom = { ...atom, opening: observeOpening(atom.opening, action.opening, atom.conversationId, action.message.message_id) };
      const steeringMessages = atom.steeringMessages.filter(
        (message) => message.message_id !== action.message.message_id,
      );
      const idx = atom.messages.findIndex((m) => m.message_id === action.message.message_id);
      if (idx >= 0) {
        return withoutLiveBashProgress(
          { ...atom, steeringMessages },
          toolResultUseId(action.message),
        );
      }
      let nextAtom: ConversationAtom = withoutLiveBashProgress(
        { ...atom, streamingBuffer: null, steeringMessages },
        toolResultUseId(action.message),
      );
      let nextMessage = action.message;
      ({ atom: nextAtom, message: nextMessage } = applyPendingMessagePatchesToMessage(nextAtom, nextMessage));
      return withDerivedMessageSyncState(nextAtom, [...nextAtom.messages, nextMessage]);
    }
    case 'sse_message_updated': {
      atom = { ...atom, opening: observeOpening(atom.opening, action.opening, atom.conversationId, action.messageId) };
      const patch: PendingMessagePatch = {
        eventSeq: action.sequenceId,
        ...(action.displayData !== undefined && { displayData: action.displayData }),
        ...(action.content !== undefined && { content: action.content }),
        ...(action.durationMs !== undefined && { durationMs: action.durationMs }),
      };
      const idx = atom.messages.findIndex((m) => m.message_id === action.messageId);
      if (idx < 0) {
        const next = storePendingMessagePatch(atom, action.messageId, patch);
        return {
          ...next,
          transcriptGeneration: generationAfterObservation(atom.transcriptGeneration, action.transcriptGeneration),
        };
      }
      const existingPending = atom.pendingMessagePatches[action.messageId] ?? {
        lastAppliedPatchEventSeq: 0,
        patches: [],
      };
      const applied = applyMessagePatch(atom.messages[idx]!, patch, existingPending.lastAppliedPatchEventSeq);
      const nextPendingMessagePatches = {
        ...atom.pendingMessagePatches,
        [action.messageId]: {
          lastAppliedPatchEventSeq: applied.lastAppliedPatchEventSeq,
          patches: existingPending.patches.filter((p) => p.eventSeq > applied.lastAppliedPatchEventSeq),
        },
      };
      if (!applied.applied) {
        return {
          ...atom,
          transcriptGeneration: generationAfterObservation(atom.transcriptGeneration, action.transcriptGeneration),
          pendingMessagePatches: nextPendingMessagePatches,
        };
      }
      const newMessages = [...atom.messages];
      newMessages[idx] = applied.message;
      return {
        ...atom,
        transcriptGeneration: generationAfterObservation(atom.transcriptGeneration, action.transcriptGeneration),
        messages: newMessages,
        pendingMessagePatches: nextPendingMessagePatches,
      };
    }
    case 'sse_bash_tool_progress': {
      const existing = atom.liveBashProgress[action.toolUseId];
      if (existing && existing.sequenceId > action.sequenceId) return atom;
      if (
        existing
        && existing.sequenceId === action.sequenceId
        && existing.progress.end_offset > action.progress.end_offset
      ) return atom;
      return {
        ...atom,
        liveBashProgress: {
          ...atom.liveBashProgress,
          [action.toolUseId]: { sequenceId: action.sequenceId, progress: action.progress },
        },
      };
    }
    case 'sse_state_change': {
      const phase =
        action.phase.type === 'error' && action.error ? { ...action.phase, error: action.error } : action.phase;
      const leavingStreamingPhase = phaseAcceptsStreamingTokens(atom.phase)
        && !phaseAcceptsStreamingTokens(phase);
      const next = {

        ...atom,
        phase,
        phaseLastAppliedEventSeq: action.sequenceId,
        phaseStateUpdatedAt: action.stateUpdatedAt,
        liveBashProgress: (() => {
          const previous = getToolActivity(atom.phase);
          const current = getToolActivity(phase);
          return current.type !== 'none' && (previous.type === 'none' || current.assistantMessageId !== previous.assistantMessageId)
            ? {} : atom.liveBashProgress;
        })(),
        firstByteRequestId: null,
        turnRetryContext: phaseIsTerminalFailure(phase) ? null : atom.turnRetryContext,
        toolExecutingStartedAt: action.phase.type === 'tool_executing' ? Date.now() : null,
      };
      const preserveExhaustedOutput = phase.type === 'error'
        && phase.error_kind === 'output_tokens_exhausted';
      return leavingStreamingPhase && !preserveExhaustedOutput
        ? clearStreamingBufferIfAffected(next, currentStreamingRequestId(atom))
        : next;
    }
    case 'sse_agent_done':
      return {
        ...atom,
        phase: { type: 'idle' },
        phaseLastAppliedEventSeq: action.sequenceId,
        streamingBuffer: null,
        firstByteRequestId: null,
        turnRetryContext: null,
        liveBashProgress: {},
        subAgentActivity: {},
      };
    case 'sse_llm_first_byte':
      return { ...atom, firstByteRequestId: action.requestId };
    case 'sse_llm_attempt': {
      const next = {
        ...atom,
        turnRetryContext: {
          attempt: action.attempt,
          maxAttempts: action.maxAttempts,
          reason: action.reason,
          reasonText: llmAttemptReasonText(action.reason),
          backingOffMs: action.backingOffMs,
          resetsAt: action.resetsAt,
        },
      };
      return atom.phase.type === 'llm_requesting' && action.attempt > atom.phase.attempt
        ? clearStreamingBufferIfAffected(next, currentStreamingRequestId(atom))
        : next;
    }
    case 'sse_sequence_consumed':
      return atom;
    case 'sse_token': {
      if (!phaseAcceptsStreamingTokens(atom.phase)) return atom;
      const sameRequest = atom.streamingBuffer?.requestId === action.requestId;
      return {
        ...atom,
        streamingBuffer: {
          text: (sameRequest ? (atom.streamingBuffer?.text ?? '') : '') + action.delta,
          lastSequence: action.sequenceId,
          startedAt: sameRequest ? (atom.streamingBuffer?.startedAt ?? Date.now()) : Date.now(),
          requestId: action.requestId,
        },
      };
    }
    case 'sse_conversation_update':
      if (!atom.conversation) return atom;
      return {
        ...atom,
        conversation: { ...atom.conversation, ...action.updates },
        conversationLastAppliedEventSeq: action.sequenceId,
      };
    case 'sse_browser_session_state':
      if (!atom.conversation) return atom;
      return {
        ...atom,
        conversation: { ...atom.conversation, browser_session_active: action.active },
        conversationLastAppliedEventSeq: action.sequenceId,
      };
    case 'sse_steer_message_queued': {
      const existingIndex = atom.steeringMessages.findIndex(
        (message) => message.message_id === action.message.message_id,
      );
      if (existingIndex < 0) {
        return { ...atom, steeringMessages: [...atom.steeringMessages, action.message] };
      }
      const steeringMessages = [...atom.steeringMessages];
      steeringMessages[existingIndex] = action.message;
      return { ...atom, steeringMessages };
    }
    case 'sse_steer_message_cancelled':
      return {
        ...atom,
        steeringMessages: atom.steeringMessages.filter(
          (message) => message.message_id !== action.messageId,
        ),
      };
    case 'sse_work_scope_update':
      return { ...atom, workScope: action.inventory };
    case 'sse_sub_agent_activity': {
      const existing = atom.subAgentActivity[action.activity.agentId];
      // A replayed ring entry can be older than the Init snapshot it follows.
      if (existing && action.activity.stateUpdatedAt < existing.stateUpdatedAt) return atom;
      return {
        ...atom,
        subAgentActivity: { ...atom.subAgentActivity, [action.activity.agentId]: action.activity },
      };
    }
    case 'sse_error': {
      const next = {
        ...atom,
        uiError: action.error,
        turnRetryContext: null,
      };
      return atom.phase.type === 'llm_requesting'
        ? clearStreamingBufferIfAffected(next, currentStreamingRequestId(atom))
        : next;
    }
    default:
      return atom;
  }
}

function drainBufferedEventEnvelopes(atom: ConversationAtom): ConversationAtom {
  let next = atom;
  let expected = next.lastAppliedEventSeq + 1;
  let buffered = next.bufferedEventEnvelopes[expected];
  while (buffered) {
    const rest = { ...next.bufferedEventEnvelopes };
    delete rest[expected];
    next = applyWireActionBody({ ...next, bufferedEventEnvelopes: rest }, buffered);
    next = { ...next, lastAppliedEventSeq: expected };
    expected = next.lastAppliedEventSeq + 1;
    buffered = next.bufferedEventEnvelopes[expected];
  }
  const bufferedSeqs = Object.keys(next.bufferedEventEnvelopes)
    .map(Number)
    .filter((n) => Number.isFinite(n))
    .sort((a, b) => a - b);
  return {
    ...next,
    eventGap:
      bufferedSeqs.length > 0
        ? {
            expectedNextEventSeq: next.lastAppliedEventSeq + 1,
            firstBufferedEventSeq: bufferedSeqs[0]!,
          }
        : null,
  };
}

function applyContiguousWireAction(
  atom: ConversationAtom,
  action: Extract<SSEAction, { sequenceId?: number }>,
): ConversationAtom {
  const sequenceId = action.sequenceId;
  if (sequenceId === undefined) return applyWireActionBody(atom, action as SSEAction);
  if (action.type === 'sse_bash_tool_progress') {
    if (sequenceId < atom.lastAppliedEventSeq) return atom;
    return applyWireActionBody(atom, action as SSEAction);
  }
  if (
    action.type === 'sse_steer_message_queued'
    || action.type === 'sse_steer_message_cancelled'
  ) {
    // Steering mutations are live projections of the durable queue. Their
    // sequence_id is a current-stream witness, not a newly allocated cursor;
    // init replaces the projection after reconnect or a missed event.
    if (sequenceId < atom.lastAppliedEventSeq) return atom;
    return applyWireActionBody(atom, action as SSEAction);
  }
  const mutatesOnlyIfConversationPresent = action.type === 'sse_browser_session_state';
  if (mutatesOnlyIfConversationPresent && !atom.conversation) {
    return atom;
  }
  const expectedNext = atom.lastAppliedEventSeq + 1;
  if (sequenceId <= atom.lastAppliedEventSeq) {
    if (import.meta.env.DEV) {
      console.debug('[sse] dropping replayed event', {
        eventType: action.type,
        incomingEventSeq: sequenceId,
        lastAppliedEventSeq: atom.lastAppliedEventSeq,
      });
    }
    return atom;
  }
  if (sequenceId > expectedNext) {
    if (import.meta.env.DEV) {
      console.debug('[sse] buffering out-of-order event', {
        eventType: action.type,
        incomingEventSeq: sequenceId,
        expectedNextEventSeq: expectedNext,
      });
    }
    const bufferedEventEnvelopes = { ...atom.bufferedEventEnvelopes, [sequenceId]: action as SSEAction };
    const bufferedSeqs = Object.keys(bufferedEventEnvelopes).map(Number).sort((a, b) => a - b);
    return {
      ...atom,
      bufferedEventEnvelopes,
      eventGap: {
        expectedNextEventSeq: expectedNext,
        firstBufferedEventSeq: bufferedSeqs[0]!,
      },
    };
  }
  const applied = applyWireActionBody(atom, action as SSEAction);
  return drainBufferedEventEnvelopes({ ...applied, lastAppliedEventSeq: sequenceId, eventGap: null });
}


/**
 * Wire-originated actions carry the `epoch` of the `useConnection` `OPEN_SSE`
 * generation that produced them. When that epoch doesn't match the atom's
 * current `connectionEpoch`, the action is from a stale connection — typically
 * an EventSource that was opened for a different slug and hasn't fully
 * closed yet. Drop it.
 *
 * Returns true when the action should be dropped. Logs in dev so silent
 * drops are observable. Always returns false for actions without an
 * `epoch` field (client-originated) and for `connection_opened`, which
 * establishes the accepted epoch through its own monotonic transition.
 */
function isStaleEpoch(atom: ConversationAtom, action: SSEAction): boolean {
  // `connection_opened` carries the new epoch as data; it must not be
  // pre-rejected by the guard. The reducer's case applies its own
  // monotonic check.
  if (action.type === 'connection_opened') return false;
  if (!('epoch' in action) || action.epoch === undefined) return false;
  if (atom.connectionEpoch !== null && action.epoch === atom.connectionEpoch) return false;
  if (import.meta.env.DEV) {
    console.debug('[sse] dropping stale-epoch action', {
      actionType: action.type,
      actionEpoch: action.epoch,
      atomConnectionEpoch: atom.connectionEpoch,
    });
  }
  return true;
}

/**
 * Apply one entry from `payload.pendingEvents` to the atom by routing it
 * through `conversationReducer` as if it had arrived as a live SSE event.
 *
 * Each entry is a wire-format `SseWireEvent` (snake_case fields, `type`
 * discriminator). We validate against the same per-event valibot schema
 * the live SSE handler uses, then map to the matching `SSEAction` shape
 * and re-dispatch. The reducer's per-event `applyIfNewer` guards naturally
 * drop pending entries whose seq is at or below the current floor — the
 * exact contract that lets fresh-connect (floor = anchor) accept all
 * entries while reconnect (floor = previously-observed live tip) drops
 * replays.
 *
 * Malformed entries are skipped with a dev warn rather than crashing the
 * whole init — Phase 2 (`tasks/62001`) deliberately left `pending_events`
 * loose-typed on the wire so each entry is re-validated here.
 *
 * `init` itself is excluded from the ring by construction
 * (`sse_wire.allium`); we don't recurse into a nested `sse_init`.
 */
function applyPendingEvent(atom: ConversationAtom, entry: unknown): ConversationAtom {
  if (!entry || typeof entry !== 'object') {
    if (import.meta.env.DEV) {
      console.warn('[sse] dropping malformed pending entry (not an object)', { entry });
    }
    return atom;
  }
  const obj = entry as Record<string, unknown>;
  const type = obj['type'];
  switch (type) {
    case 'token': {
      const res = v.safeParse(SseTokenDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending token entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_token',
        sequenceId: res.output.sequence_id,
        delta: res.output.text,
        requestId: res.output.request_id,
      });
    }
    case 'state_change': {
      const res = v.safeParse(SseStateChangeDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending state_change entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_state_change',
        sequenceId: res.output.sequence_id,
        phase: parseConversationState(res.output.state),
        stateUpdatedAt: Date.parse(res.output.state_updated_at),
        ...(res.output.error ? { error: res.output.error } : {}),
      });
    }
    case 'message': {
      const res = v.safeParse(SseMessageDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending message entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_message',
        message: res.output.message,
        opening: res.output.opening,
        sequenceId: res.output.sequence_id,
      });
    }
    case 'message_updated': {
      const res = v.safeParse(SseMessageUpdatedDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending message_updated entry', { issues: res.issues });
        }
        return atom;
      }
      const data = res.output;
      return conversationReducer(atom, {
        type: 'sse_message_updated',
        sequenceId: data.sequence_id,
        messageId: data.message_id,
        opening: data.opening,
        ...(data.transcript_generation != null && { transcriptGeneration: data.transcript_generation }),
        ...(data.display_data != null && { displayData: data.display_data as Record<string, unknown> }),
        ...(data.content != null && { content: data.content as Message['content'] }),
        ...(data.duration_ms != null && { durationMs: data.duration_ms }),
      });
    }
    case 'bash_tool_progress': {
      const res = v.safeParse(SseBashToolProgressDataSchema, entry);
      if (!res.success) return atom;
      return conversationReducer(atom, {
        type: 'sse_bash_tool_progress',
        sequenceId: res.output.sequence_id,
        toolUseId: res.output.tool_use_id,
        progress: res.output.progress,
      });
    }
    case 'agent_done': {
      const res = v.safeParse(SseAgentDoneDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending agent_done entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_agent_done',
        sequenceId: res.output.sequence_id,
      });
    }
    case 'llm_first_byte': {
      const res = v.safeParse(SseLlmFirstByteDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending llm_first_byte entry', {
            issues: res.issues,
          });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_llm_first_byte',
        sequenceId: res.output.sequence_id,
        requestId: res.output.request_id,
      });
    }
    case 'llm_attempt': {
      const res = v.safeParse(SseLlmAttemptDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending llm_attempt entry', {
            issues: res.issues,
          });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_llm_attempt',
        sequenceId: res.output.sequence_id,
        attempt: res.output.attempt,
        maxAttempts: res.output.max_attempts,
        reason: res.output.reason,
        backingOffMs: res.output.backing_off_ms,
        resetsAt: res.output.resets_at ? Date.parse(res.output.resets_at) : null,
      });
    }
    case 'conversation_update': {
      const res = v.safeParse(SseConversationUpdateDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending conversation_update entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_conversation_update',
        sequenceId: res.output.sequence_id,
        updates: res.output.conversation as Partial<Conversation>,
      });
    }
    case 'browser_session_state': {
      const res = v.safeParse(SseBrowserSessionStateDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending browser_session_state entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_browser_session_state',
        sequenceId: res.output.sequence_id,
        active: res.output.active,
      });
    }
    case 'work_scope_update': {
      const res = v.safeParse(SseWorkScopeUpdateDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending work_scope_update entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_work_scope_update',
        sequenceId: res.output.sequence_id,
        inventory: res.output.inventory,
      });
    }
    case 'sub_agent_activity': {
      const res = v.safeParse(SseSubAgentActivityDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending sub_agent_activity entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_sub_agent_activity',
        sequenceId: res.output.sequence_id,
        activity: subAgentActivityFromWire(res.output.activity),
      });
    }
    case 'steer_message_queued': {
      const res = v.safeParse(SseSteerMessageQueuedDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending steer_message_queued entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_steer_message_queued',
        sequenceId: res.output.sequence_id,
        message: res.output.message,
      });
    }
    case 'steer_message_cancelled': {
      const res = v.safeParse(SseSteerMessageCancelledDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending steer_message_cancelled entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_steer_message_cancelled',
        sequenceId: res.output.sequence_id,
        messageId: res.output.message_id,
      });
    }
    case 'rate_limit_snapshot': {
      const res = v.safeParse(SseRateLimitSnapshotDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending rate_limit_snapshot entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_sequence_consumed',
        sequenceId: res.output.sequence_id,
      });
    }
    case 'error': {
      const res = v.safeParse(SseErrorDataSchema, entry);
      if (!res.success) {
        if (import.meta.env.DEV) {
          console.warn('[sse] dropping malformed pending error entry', { issues: res.issues });
        }
        return atom;
      }
      return conversationReducer(atom, {
        type: 'sse_error',
        sequenceId: res.output.sequence_id,
        error: { type: 'BackendError', message: res.output.message },
      });
    }
    // Known event types that don't belong in the ring by construction:
    // init is per-stream (never broadcast); terminal/delete events post-
    // date any in-flight turn (the broadcaster anchor resets on each
    // persisted Message, and these types arrive after the final message).
    // Drop silently — surfacing them as warnings would be noise during
    // forward-compatible server changes, not signal.
    case 'init':
    case 'conversation_became_terminal':
    case 'conversation_hard_deleted':
      return atom;
    // Truly unknown discriminator (new Rust-side variant the client
    // hasn't been updated for). Warn in DEV so the drift is observable.
    default:
      if (import.meta.env.DEV) {
        console.warn('[sse] dropping unrecognized pending entry type', { type, entry });
      }
      return atom;
  }
}

export function transcriptCoverageAfterInit(
  atom: Pick<ConversationAtom, 'conversationId' | 'transcriptGeneration' | 'transcriptCoverage'>,
  payload: InitPayload,
): 'tail' | 'complete' {
  const sameOwner = atom.conversationId === payload.conversation.id;
  const sameGeneration = sameOwner
    && atom.transcriptGeneration !== null
    && atom.transcriptGeneration === payload.transcriptGeneration;
  if (payload.transcriptCoverage === 'preserve' && sameGeneration) return atom.transcriptCoverage;
  if (payload.transcriptCoverage === 'tail' && sameGeneration && atom.transcriptCoverage === 'complete') {
    return 'complete';
  }
  return payload.transcriptCoverage === 'complete' ? 'complete' : 'tail';
}

export function conversationReducer(
  atom: ConversationAtom,
  action: SSEAction
): ConversationAtom {
  if (isStaleEpoch(atom, action)) return atom;

  switch (action.type) {
    case 'sse_init': {
      const p = action.payload;

      // Phase 1 — snapshot. Apply the DB-backed view. On fresh-connect the
      // floor seeds from `pendingAnchorSequenceId` so the per-event
      // `applyIfNewer` guards in Phase 2 accept the pending entries (their
      // seqs are strictly above the anchor). On reconnect we preserve the
      // atom's existing floor so any pending entry the atom has already
      // observed live is dropped as a replay.
      //
      // Reconnect merges by message_id (replace existing with incoming +
      // append genuinely new); fresh-connect replaces entirely. See
      // `SseInitReconnectMerge` / `SseInitFreshConnect` in
      // `specs/conversation_atom/conversation_atom.allium`.
      const ownsIncomingTranscript = atom.conversationId === p.conversation.id;
      const knownGenerationMatches = ownsIncomingTranscript
        && atom.transcriptGeneration !== null
        && atom.transcriptGeneration === p.transcriptGeneration;
      const generationChanged = atom.transcriptGeneration !== null && atom.transcriptGeneration !== p.transcriptGeneration;
      const isFreshConnect = !ownsIncomingTranscript
        || atom.lastAppliedEventSeq === 0
        || generationChanged;
      // Ephemeral sequence positions disappear with the in-memory replay ring
      // on server restart. A lower authoritative init watermark therefore
      // starts a new cursor incarnation even when transcript generation is
      // unchanged; retaining the old floor would drop every new live event.
      const streamIncarnationChanged = atom.streamIncarnation !== null
        && atom.streamIncarnation !== p.streamIncarnation;
      const preservesTranscript = p.transcriptCoverage === 'preserve' && knownGenerationMatches;
      const mergesMessageSuffix = p.transcriptCoverage === 'tail' && knownGenerationMatches;
      const nextTranscriptCoverage = transcriptCoverageAfterInit(atom, p);
      let mergedMessages: Message[];
      if (preservesTranscript) {
        mergedMessages = atom.messages;
      } else if (mergesMessageSuffix) {
        mergedMessages = mergeMessagesByIdentity(atom.messages, p.messages);
      } else {
        mergedMessages = [...p.messages].sort((left, right) => left.sequence_id - right.sequence_id);
      }
      const deliveredMessageIds = new Set(mergedMessages.map((message) => message.message_id));
      const steeringMessages = p.steeringMessages.filter(
        (message) => !deliveredMessageIds.has(message.message_id),
      );

      const snapshotMessageAnchor = p.messages.reduce(
        (maxSeq, message) => Math.max(maxSeq, message.sequence_id),
        0,
      );
      const phase1Floor = Math.max(
        isFreshConnect || streamIncarnationChanged
          ? p.pendingAnchorSequenceId
          : atom.lastAppliedEventSeq,
        snapshotMessageAnchor,
      );
      const initPhaseAuthoritySeq = Math.max(phase1Floor, p.lastAppliedEventSeq);
      // streamingBuffer policy: fresh-connect always clears (atom had no
      // buffer to preserve). Reconnect preserves the existing buffer when
      // the snapshot phase still accepts streaming tokens AND the ring did not
      // overflow — pending tokens with seq > floor extend it via the
      // sse_token reducer, tokens at or below are dropped as replays.
      // Clearing on reconnect unconditionally would create a blank-UI
      // window the pending replay cannot rebuild because applyIfNewer
      // drops the very tokens we'd need. When pendingTruncated is true
      // we MUST clear — the missing middle of the stream is unreplayable
      // and the old event cursor could skip across the missing span, so any
      // preserved buffer would be a stale prefix that future live tokens
      // append onto (producing a gapped, corrupted message). When the
      // snapshot phase is anything else, the turn ended while
      // disconnected and we clear. See SseInitReconnectMerge in
      // specs/conversation_atom/conversation_atom.allium.
      const phase1StreamingBuffer =
        !isFreshConnect
        && !streamIncarnationChanged
        && phaseAcceptsStreamingTokens(p.phase)
        && !p.pendingTruncated
          ? atom.streamingBuffer
          : null;
      let next: ConversationAtom = {
        ...atom,
        conversationId: p.conversation.id,
        opening: observeOpening(ownsIncomingTranscript ? atom.opening : null, p.opening, p.conversation.id),
        conversation: p.conversation,
        phase: p.phase,
        phaseLastAppliedEventSeq: initPhaseAuthoritySeq,
        conversationLastAppliedEventSeq: 0,
        contextWindow: p.contextWindow,
        streamIncarnation: p.streamIncarnation,
        lastAppliedEventSeq: phase1Floor,
        bufferedEventEnvelopes: {},
        eventGap: null,
        transcriptGeneration: generationAfterObservation(
          ownsIncomingTranscript ? atom.transcriptGeneration : null,
          p.transcriptGeneration,
        ),
        transcriptCoverage: nextTranscriptCoverage,
        pendingMessagePatches: isFreshConnect || streamIncarnationChanged
          ? {}
          : atom.pendingMessagePatches,
        ...deriveMessageSyncState(mergedMessages),
        messages: mergedMessages,
        steeringMessages,
        streamingBuffer: phase1StreamingBuffer,
        uiError: null,
        toolExecutingStartedAt: p.phase.type === 'tool_executing' ? Date.now() : null,
        // REQ-WPV-001: seed the server-authoritative phase-entry timestamp
        // from `Init.conversation.state_updated_at` (RFC3339 on the wire,
        // converted to ms here). Falls back to `null` if the server
        // omitted it (old payload during rollout, or a brand-new
        // conversation that hasn't yet had a state transition).
        phaseStateUpdatedAt: p.conversation.state_updated_at
          ? Date.parse(p.conversation.state_updated_at)
          : null,
        // (Watchdog clock `lastSseEventAt` is bumped by the unconditional
        // `sse_event_observed` dispatch in useConnection's on() wrapper, the
        // single source for it — see the `sse_event_observed` case.)
        // REQ-WPV-007: an Init snapshot lands the authoritative phase;
        // any first-byte signal from before this Init is by definition
        // pre-reset state and must not bleed forward. If the replayed
        // pending events contain a first-byte for the current request,
        // the SseLlmFirstByteDataSchema path below re-stamps it.
        firstByteRequestId: null,
        // REQ-WPV-003 / REQ-LRV: same reasoning for the retry suffix. Clear
        // any retry context carried over from before this Init — otherwise a
        // reconnect-init after a finished retried turn (whose `agent_done`
        // replay was missed, e.g. truncated ring) would preserve a stale
        // `(retry N)` and surface it on the NEXT turn. If the turn is
        // genuinely mid-backoff, the replayed `llm_attempt` in Phase 2
        // re-stamps it.
        turnRetryContext: null,
        subAgentActivity: Object.fromEntries(p.subAgentActivity.map((activity) => [activity.agentId, activity])),
      };

      next = materializeMessages(next, mergedMessages);

      // Phase 2 — fold pending events through the reducer. Each entry is a
      // wire-format SseWireEvent; per-entry validation gates against the
      // existing valibot schemas before dispatch. Malformed entries are
      // skipped with a dev warn rather than crashing the whole init.
      if (p.pendingTruncated && import.meta.env.DEV) {
        console.debug('[sse] init pendingTruncated=true — server ring overflowed; DB-only render', {
          pendingAnchorSequenceId: p.pendingAnchorSequenceId,
          lastAppliedEventSeq: p.lastAppliedEventSeq,
          pendingCount: p.pendingEvents.length,
        });
      }
      // Init's owner phase/Stop pair is sampled after the pending frontier.
      // Fold the older phase events for their cleanup effects, then retain the
      // sampled pair rather than exposing a replayed occurrence as current.
      const initPhase = next;
      for (const entry of p.pendingEvents) {
        next = applyPendingEvent(next, entry);
      }
      if (initPhase.phase.stopOccurrence !== undefined) {
        next = {
          ...next,
          phase: initPhase.phase,
          phaseLastAppliedEventSeq: initPhase.phaseLastAppliedEventSeq,
          phaseStateUpdatedAt: initPhase.phaseStateUpdatedAt,
          toolExecutingStartedAt: initPhase.toolExecutingStartedAt,
        };
      }

      // Phase 3 — safety belt. Cover the cases where pendingEvents was
      // truncated/empty but the server's witnessed tip is ahead of the
      // anchor: advance the floor so future live events with lower seqs are
      // correctly dropped. Also covers the original "stale-init lags live
      // events" case where the reconnect snapshot lags the live cursor.
      if (p.pendingTruncated) {
        next = {
          ...next,
          lastAppliedEventSeq: p.lastAppliedEventSeq,
          bufferedEventEnvelopes: {},
          eventGap: null,
          pendingMessagePatches: {},
          liveBashProgress: clearProgressForMaterializedResults(next.liveBashProgress, mergedMessages),
        };
      }
      return {
        ...next,
        liveBashProgress: clearProgressForMaterializedResults(next.liveBashProgress, mergedMessages),
      };
    }

    case 'sse_message':
    case 'sse_message_updated':
    case 'sse_bash_tool_progress':
    case 'sse_state_change':
    case 'sse_agent_done':
    case 'sse_llm_first_byte':
    case 'sse_llm_attempt':
    case 'sse_token':
    case 'sse_conversation_update':
    case 'sse_browser_session_state':
    case 'sse_steer_message_queued':
    case 'sse_steer_message_cancelled':
    case 'sse_work_scope_update':
    case 'sse_sub_agent_activity':
      return applyContiguousWireAction(atom, action);

    case 'sse_sequence_consumed':
      return applyContiguousWireAction(atom, action);

    case 'sse_error':
      return action.sequenceId !== undefined
        ? applyContiguousWireAction(atom, action)
        : { ...atom, uiError: action.error, turnRetryContext: null };

    case 'clear_error':
      return { ...atom, uiError: null };

    case 'connection_opened': {
      // Strictly monotonic. A stale OPEN_SSE executor closure firing after a
      // newer one already advanced the atom must not regress the epoch — that
      // would re-accept events the new generation has already superseded. The
      // hook handles legitimate remount via an explicit `connection_reset`,
      // so by the time this case runs an out-of-order epoch is always stale.
      if (atom.connectionEpoch !== null && action.epoch <= atom.connectionEpoch) {
        if (import.meta.env.DEV) {
          console.debug('[sse] dropping stale connection_opened', {
            actionEpoch: action.epoch,
            atomConnectionEpoch: atom.connectionEpoch,
          });
        }
        return atom;
      }
      return { ...atom, connectionEpoch: action.epoch };
    }

    case 'connection_reset':
      // Hook remount: drop the retained epoch so the new generation's
      // `connection_opened` (which may be a lower number than what we last
      // saw) can lift the atom forward. Reset the visible state too so the
      // UI shows `connecting` until the new stream actually opens.
      return { ...atom, connectionEpoch: null, connectionState: 'connecting' };

    case 'connection_state':
      return { ...atom, connectionState: action.state };

    case 'sse_event_observed':
      // REQ-WPV-004: cheap, no-payload action fired from useConnection's
      // event wrapper on every named SSE event. Bumps the watchdog
      // clock so a working phase with active token flow doesn't false-
      // positive into "no signal from server."
      //
      // This is the SINGLE source for `lastSseEventAt`. Per-event reducers
      // deliberately do NOT bump it: this dispatch is unconditional (fires
      // before the event's own action and is not gated by `applyIfNewer`),
      // so even a stale/duplicate event or a payload-less keep-alive `ping`
      // correctly resets the heartbeat — "any observed traffic = alive."
      return { ...atom, lastSseEventAt: Date.now() };

    case 'local_phase_change':
      if (action.expectedConversationId !== atom.conversationId) return atom;
      // Optimistic client-side phase update — does NOT bump lastAppliedEventSeq.
      // Clear `phaseStateUpdatedAt` so the StateBar / pending bubble do not
      // render an elapsed counter using the *previous* phase's server
      // timestamp. The next server `state_change` will install the
      // authoritative entry time for the new phase.
      return { ...atom, phase: action.phase, phaseStateUpdatedAt: null };

    case 'local_conversation_update':
      if (action.expectedConversationId !== atom.conversationId) return atom;
      if (!atom.conversation) return atom;
      return { ...atom, conversation: { ...atom.conversation, ...action.updates } };

    case 'local_steer_message_cancelled':
      if (action.expectedConversationId !== atom.conversationId) return atom;
      return {
        ...atom,
        steeringMessages: atom.steeringMessages.filter(
          (message) => message.message_id !== action.messageId,
        ),
      };

    case 'set_initial_data': {
      // Don't overwrite if SSE has already provided authoritative data
      if (atom.lastAppliedEventSeq > 0 && !action.reset) return atom;
      const base = action.reset ? createInitialAtom() : atom;
      return {
        ...base,
        opening: observeOpening(atom.conversationId === action.conversationId ? atom.opening : null, action.opening ?? null, action.conversationId),
        conversationId: action.conversationId,
        conversation: action.conversation,
        messages: action.messages,
        phase: action.phase,
        phaseLastAppliedEventSeq: 0,
        conversationLastAppliedEventSeq: 0,
        contextWindow: action.contextWindow,
        transcriptGeneration: action.transcriptGeneration ?? action.conversation.transcript_generation ?? 1,
        transcriptCoverage: action.transcriptCoverage ?? 'tail',
        lastAppliedEventSeq: action.reset
          ? (action.eventCursorFloor ?? 0)
          : Math.max(atom.lastAppliedEventSeq, action.eventCursorFloor ?? 0),
        bufferedEventEnvelopes: {},
        eventGap: null,
        pendingMessagePatches: {},
      };
    }

    case 'merge_conversation_data': {
      if (atom.conversationId !== null && atom.conversationId !== action.conversationId) return atom;
      const livePatchedMessageIds = new Set(
        Object.entries(atom.pendingMessagePatches)
          .filter(([, pending]) => latestMessagePatchEventSeq(pending) > action.snapshotStartedAtEventSeq)
          .map(([messageId]) => messageId),
      );
      const messages = mergeMessagesByIdentity(atom.messages, action.messages, livePatchedMessageIds);
      const incomingFloor = action.eventCursorFloor ?? 0;
      const lastAppliedEventSeq = Math.max(atom.lastAppliedEventSeq, incomingFloor);
      const conversation = atom.conversationLastAppliedEventSeq > action.snapshotStartedAtEventSeq && atom.conversation
        ? atom.conversation
        : action.conversation;
      let merged: ConversationAtom = {
        ...atom,
        conversationId: action.conversationId,
        conversation,
        messages,
        phase: atom.phase.stopOccurrence !== undefined || atom.phaseLastAppliedEventSeq > action.snapshotStartedAtEventSeq
          ? atom.phase
          : action.phase,
        phaseLastAppliedEventSeq: atom.phaseLastAppliedEventSeq,
        pendingMessagePatches: Object.fromEntries(
          Object.entries(atom.pendingMessagePatches).filter(
            ([, pending]) => latestMessagePatchEventSeq(pending) > action.snapshotStartedAtEventSeq,
          ),
        ),
        contextWindow: action.contextWindow,
        transcriptGeneration: action.transcriptGeneration ?? action.conversation.transcript_generation ?? atom.transcriptGeneration ?? 1,
        transcriptCoverage: action.transcriptCoverage ?? atom.transcriptCoverage,
        lastAppliedEventSeq,
        ...deriveMessageSyncState(messages),
      };
      merged = materializeMessages(merged, messages);
      return lastAppliedEventSeq > atom.lastAppliedEventSeq ? drainBufferedEventEnvelopes(merged) : merged;
    }

    case 'set_system_prompt':
      if (action.expectedConversationId !== atom.conversationId) return atom;
      return { ...atom, systemPrompt: action.systemPrompt };
  }
}
