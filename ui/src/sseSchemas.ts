import type { ChainSseWireEvent } from './generated/ChainSseWireEvent';
// SSE wire-format runtime validation (task 02674) + compile-time
// alignment to Rust-generated types (task 02677).
//
// Every SSE event handler in `hooks/useConnection.ts` used to cast the result
// of `JSON.parse` with `as SomeType`, which the TypeScript compiler enforces
// at compile time and *nothing* enforces at runtime. A malformed-but-parseable
// payload (missing field, wrong type, null where a string was expected) would
// reach the conversation reducer unchanged and silently corrupt state — most
// dangerously by letting a string `sequence_id` through, which breaks the
// atom's numeric event-sequence dedupe/contiguity guards via string compare.
//
// As of task 02677 the schemas are typed with `v.GenericSchema<T>` where `T`
// is the Rust-generated wire type from `./generated/sse`. That closes the
// loop: a Rust type change bubbles up as a regenerated TS type, which tsc
// then rejects against the valibot schema until the schema is updated to
// match. Drift between the Rust wire format and the runtime validator is
// now a compile error rather than a production runtime surprise.
//
// Strictness: object schemas are *loose* (extra top-level keys allowed). The
// Rust backend adds forward-compatible fields routinely; rejecting unknown
// keys would turn every minor server addition into a client-side crash, which
// is worse than the original silent-drift problem. What we validate is that
// required fields are present and typed correctly.

import * as v from 'valibot';
import { ContinuationOpeningSchema } from './conversation/opening';
import type { EventPresentation } from './generated/EventPresentation';
import type { QuestionResolution } from './generated/QuestionResolution';
import type { ErrorKind as WireErrorKind } from './generated/sse';
import type { Conversation, InputOrigin, Message, QueuedSteeringMessage } from './api';
// Generated wire types — aliased so we can reuse the short `Sse*Data`
// names for the transform-output types consumers actually want.
import type {
  SseInitData as WireInitData,
  SseMessageData as WireMessageData,
  SseMessageUpdatedData as WireMessageUpdatedData,
  SseBashToolProgressData as WireBashToolProgressData,
  SseStateChangeData as WireStateChangeData,
  SseTokenData as WireTokenData,
  SseLlmFirstByteData as WireLlmFirstByteData,
  SseLlmAttemptData as WireLlmAttemptData,
  SseAgentDoneData as WireAgentDoneData,
  SseConversationBecameTerminalData as WireConversationBecameTerminalData,
  SseConversationUpdateData as WireConversationUpdateData,
  SseErrorData as WireErrorData,
  SseConversationHardDeletedData as WireConversationHardDeletedData,
  SseBrowserSessionStateData as WireBrowserSessionStateData,
  SseSteerMessageQueuedData as WireSteerMessageQueuedData,
  SseSteerMessageCancelledData as WireSteerMessageCancelledData,
  ErrorPresentation as WireErrorPresentation,
  SseRateLimitSnapshotData as WireRateLimitSnapshotData,
  SseWorkScopeUpdateData as WireWorkScopeUpdateData,
  WorkScopeInventory as WireWorkScopeInventory,
  QuotaDetails as WireQuotaDetails,
  RateLimitWindow as WireRateLimitWindow,
  CreditsSnapshot as WireCreditsSnapshot,
  ChainQaTokenData as WireChainQaTokenData,
  ChainQaCompletedData as WireChainQaCompletedData,
  ChainQaFailedData as WireChainQaFailedData,
  ProductConversationsSnapshot as WireProductConversationsSnapshot,
  BashResponse as WireBashResponse,
  BashErrorResponse as WireBashErrorResponse,
  TmuxToolResponse as WireTmuxToolResponse,
  TmuxErrorResponse as WireTmuxErrorResponse,
  LlmAttemptReason as WireLlmAttemptReason,
  SseWireEvent,
} from './generated/sse';
import type { SubAgentActivity as WireSubAgentActivity } from './generated/SubAgentActivity';
import type { ConvStateKind as WireConvStateKind } from './generated/ConvStateKind';

type WireSubAgentActivityData = Omit<Extract<SseWireEvent, { type: 'sub_agent_activity' }>, 'type'>;

// ---------------------------------------------------------------------------
// Supporting schemas for objects reused across event envelopes. These
// validate the load-bearing fields (the ones where a type drift silently
// corrupts the reducer — `sequence_id` is the exemplar) and accept the full
// richer shape as trusted wire data once the critical fields pass.
//
// The `v.pipe(..., v.transform())` pattern below is the explicit seam where
// we move from "wire view validated by the schema" to "domain type consumed
// by the UI". Casting here keeps the trust boundary visible in one file
// instead of scattering `as Message` casts at every consumer.
// ---------------------------------------------------------------------------

/** Conversation object as it arrives on the wire. UI consumers render many
 *  optional fields; we validate only `id` (the stable identifier every caller
 *  depends on) and trust the rest — the Rust backend's serde-serialized
 *  `EnrichedConversation` is the structural source of truth for optional
 *  fields. The generated `SseInitData.conversation` is `unknown` on purpose
 *  (the full Conversation shape is hand-authored in `./api.ts` and the
 *  generated wire type avoids duplicating it); the transform below is the
 *  single boundary where we cast to the rich `Conversation` type. */
const ConversationSchema = v.pipe(
  v.looseObject({ id: v.string() }),
  v.transform((obj): Conversation => obj as unknown as Conversation),
);

/** Hand-authored mirror of the Rust `MessageType` enum
 *  (see `ui/src/generated/MessageType.ts`). The picklist is strict so an
 *  unknown type surfaces as a schema violation (forward-compat risk accepted
 *  for this field — new message types are rare and additive). A conversation's
 *  history can include `error` messages (parse-error fallback) and
 *  `continuation` messages (continuation summaries), so both must be listed
 *  here — otherwise init for any conversation with those in history would
 *  fail to validate.
 *
 *  Exported for a tripwire test in `sseSchemas.test.ts` that asserts this
 *  list matches the generated `MessageType` union character-for-character.
 *  Without the tripwire, a new Rust-side variant would fail only at runtime
 *  (parse violation → toast) the first time a conversation carrying the new
 *  type hit the client. `satisfies` on the schema below catches schemas that
 *  are narrower than the wire type, but NOT a hand-authored picklist whose
 *  narrowness is the intent. */
export const MESSAGE_TYPE_OPTIONS = [
  'user',
  'agent',
  'tool',
  'system',
  'skill',
  'error',
  'continuation',
] as const;

export const InputOriginSchema: v.GenericSchema<unknown, InputOrigin> = v.variant('kind', [
  v.looseObject({ kind: v.literal('unknown_historical') }),
  v.looseObject({ kind: v.literal('user_api') }),
  v.looseObject({ kind: v.literal('coordinator_question_reply') }),
  v.looseObject({ kind: v.literal('system_generated') }),
  v.looseObject({ kind: v.literal('sub_agent_task') }),
  v.looseObject({ kind: v.literal('slack_gateway'), request_id: v.string() }),
  v.looseObject({ kind: v.literal('subscription_event'), event_id: v.string() }),
  v.looseObject({ kind: v.literal('scheduled_reminder'), reminder_id: v.string() }),
  v.looseObject({
    kind: v.literal('internal_conversation'),
    product_conversation_id: v.string(),
    transcript_id: v.string(),
    source_call: v.optional(v.nullable(v.object({ message_id: v.string(), tool_use_id: v.string() })), null),
  }),
  v.looseObject({ kind: v.literal('remote_api'), instance_id: v.string() }),
  v.looseObject({
    kind: v.literal('remote_conversation'),
    instance_id: v.string(),
    product_conversation_id: v.string(),
    transcript_id: v.string(),
    source_call: v.nullable(v.object({ message_id: v.string(), tool_use_id: v.string() })),
  }),
  v.looseObject({
    kind: v.literal('remote_coordinator'),
    instance_id: v.string(),
    product_conversation_id: v.string(),
    transcript_id: v.string(),
    source_call: v.nullable(v.object({ message_id: v.string(), tool_use_id: v.string() })),
  }),
]);

const FederatedDispositionSchema = v.variant('state', [
  v.looseObject({ state: v.literal('pending') }),
  v.looseObject({ state: v.literal('authorizing') }),
  v.looseObject({ state: v.literal('authorized'), authorization_id: v.string() }),
  v.looseObject({ state: v.literal('suppressed'), reason: v.picklist(['authorization_denied', 'trust_revoked', 'source_unreachable', 'evidence_expired', 'subscription_ended']) }),
  v.looseObject({ state: v.literal('accepted'), transcript_id: v.string() }),
]);

const FederatedNavigationSchema = v.variant('status', [
  v.looseObject({ status: v.literal('available'), stable_url: v.string(), source_url: v.string() }),
  v.looseObject({ status: v.literal('unavailable') }),
]);

const QuestionResolutionSchema: v.GenericSchema<unknown, QuestionResolution> = v.object({
  ask_message_id: v.string(),
  outcome: v.picklist(['answered', 'dismissed']),
});

export const EventPresentationSchema: v.GenericSchema<unknown, EventPresentation> = v.variant('status', [
  v.looseObject({
    status: v.literal('available'),
    event_id: v.string(),
    product_conversation_id: v.string(),
    display_name: v.nullable(v.string()),
    source_transcript_id: v.string(),
    source_occurrence_kind: v.string(),
    source_occurrence_id: v.string(),
    source_generation: v.number(),
    occurred_at_us: v.number(),
    provenance: v.picklist(['subscription', 'mandatory_close_failure']),
    ending_evidence: v.string(),
    outcome: v.variant('kind', [
      v.looseObject({ kind: v.literal('turn_finished') }),
      v.looseObject({ kind: v.literal('failed'), reason: v.string() }),
      v.looseObject({ kind: v.literal('cleanup_failed'), reason: v.string() }),
      v.looseObject({ kind: v.literal('cancelled') }),
      v.looseObject({ kind: v.literal('awaiting_user_response') }),
      v.looseObject({ kind: v.literal('awaiting_task_approval') }),
      v.looseObject({ kind: v.literal('goal_changed') }),
    ]),
  }),
  v.looseObject({
    status: v.literal('federated_fact'),
    ending_evidence: v.literal('unsupported_remote'),
    event_id: v.string(),
    source_instance_id: v.string(),
    source_product_conversation_id: v.string(),
    subscription_id: v.string(),
    source_event_id: v.string(),
    sequence: v.number(),
    source_occurrence_kind: v.picklist(['direct_turn', 'steering', 'seeded_fork', 'interaction_response', 'creation', 'continuation_summary', 'task_approval_wait', 'question_request']),
    source_occurrence_id: v.string(),
    source_generation: v.number(),
    source_transcript_id: v.string(),
    outcome: v.picklist(['completed', 'failed', 'cancelled', 'awaiting_task_approval', 'awaiting_user_response']),
    occurred_at_us: v.number(),
    disposition: FederatedDispositionSchema,
    navigation: FederatedNavigationSchema,
  }),
  v.looseObject({
    status: v.literal('federated_gap'),
    event_id: v.string(),
    source_instance_id: v.string(),
    source_product_conversation_id: v.string(),
    subscription_id: v.string(),
    last_acknowledged: v.number(),
    last_produced: v.number(),
    reason: v.picklist(['event_count', 'payload_bytes', 'disconnected_age']),
    failed_at_us: v.number(),
    terminal_evidence_expires_at_us: v.number(),
    source_transcript_id: v.string(),
    current: v.variant('kind', [
      v.looseObject({ kind: v.literal('nonterminal') }),
      v.looseObject({ kind: v.literal('terminal'), outcome: v.picklist(['completed', 'failed', 'cancelled']) }),
    ]),
    disposition: FederatedDispositionSchema,
    navigation: FederatedNavigationSchema,
  }),
  v.looseObject({
    status: v.literal('unavailable'),
    event_id: v.string(),
    reason: v.picklist(['missing', 'lookup_failed', 'redacted']),
  }),
]);

/** Message block carried in `init.messages` and `message.message`. Validates
 *  the reducer's load-bearing fields (`sequence_id` as number is the main
 *  point — a string would corrupt the dedup guard).
 *
 *  `content` is a discriminated union (text / content-blocks / tool-result)
 *  already tolerated by the reducer and view layer — we don't re-derive that
 *  union here because the server's Rust enum is the source of truth and
 *  duplicating it in valibot would create parallel representations. */
const MessageSchema = v.pipe(
  v.looseObject({
    message_id: v.string(),
    sequence_id: v.number(),
    conversation_id: v.string(),
    message_type: v.picklist(MESSAGE_TYPE_OPTIONS),
    origin: InputOriginSchema,
    event_presentation: v.nullable(EventPresentationSchema),
    question_resolution: v.optional(v.nullable(QuestionResolutionSchema)),
    content: v.unknown(),
    display_data: v.optional(v.unknown()),
    usage_data: v.optional(v.unknown()),
    created_at: v.string(),
  }),
  v.transform((obj): Message => obj as unknown as Message),
);

export const QueuedSteeringMessageSchema = v.pipe(
  v.looseObject({
    message_id: v.string(),
    origin: InputOriginSchema,
    text: v.string(),
    images: v.array(v.looseObject({
      data: v.string(),
      media_type: v.string(),
    })),
    files: v.array(v.looseObject({
      original_name: v.string(),
      media_type: v.string(),
      size_bytes: v.number(),
      stored_path: v.string(),
    })),
  }),
  v.transform((obj): QueuedSteeringMessage => obj),
);

// ---------------------------------------------------------------------------
// Event schemas. One per `addEventListener` in useConnection.ts.
//
// Each `SseXxxDataSchema` is annotated with `v.GenericSchema<SseXxxData>`,
// where `SseXxxData` comes from `./generated/sse`. TSC rejects at compile
// time if the schema's InferOutput drifts from the Rust-derived type.
// ---------------------------------------------------------------------------

const LLM_ATTEMPT_REASON_OPTIONS = [
  'rate_limit',
  'server_error',
  'server_overloaded',
  'network',
  'timed_out',
] as const satisfies readonly WireLlmAttemptReason[];

// Exhaustive over the Rust-derived kind union: a new state kind fails to
// compile here until it is listed.
const CONV_STATE_KINDS: Record<WireConvStateKind, true> = {
  idle: true,
  llm_requesting: true,
  server_overload_retrying: true,
  tool_executing: true,
  cancelling_tool: true,
  awaiting_sub_agents: true,
  cancelling_sub_agents: true,
  error: true,
  awaiting_continuation: true,
  recoverable_continuation_failure: true,
  awaiting_recovery: true,
  awaiting_task_approval: true,
  awaiting_user_response: true,
  context_exhausted: true,
  handed_off: true,
  terminal: true,
  completed: true,
  failed: true,
  provisioning: true,
  creation_failed: true,
  creation_cancelled: true,
  seeded_llm_requesting: true,
};

const CONV_STATE_KIND_OPTIONS = Object.keys(CONV_STATE_KINDS) as WireConvStateKind[];

/** One pending child's live activity, projected onto the parent's stream.
 *  `state` is the child's state kind; `tool` names the tool it is running
 *  while in `tool_executing`. Specs: `specs/llm-retry-visibility/` REQ-LRV-004. */
export const SubAgentActivitySchema = v.looseObject({
  agent_id: v.string(),
  child_id: v.string(),
  state: v.picklist(CONV_STATE_KIND_OPTIONS),
  tool: v.nullable(v.string()),
  state_updated_at: v.string(),
  retry: v.nullable(v.looseObject({
    attempt: v.number(),
    max_attempts: v.number(),
    reason: v.picklist(LLM_ATTEMPT_REASON_OPTIONS),
    retry_at: v.string(),
  })),
  reconnect: v.nullable(v.looseObject({ deadline_at: v.string() })),
}) satisfies v.GenericSchema<unknown, WireSubAgentActivity>;

// Every event schema below carries `sequence_id: v.number()` as a required
// field (task 02675). The client's reducer routes every action through a
// single `applyIfNewer(atom, sequence_id, apply)` helper, so a missing or
// string-typed sequence_id is a protocol violation the schema must reject —
// not something we want to quietly tolerate and then crash in the reducer.

/** `init`: full state snapshot at connect / reconnect.
 *
 *  `conversation` and `messages` are the structured fields the
 *  reducer reads. `project_name` is a top-level mirror that
 *  `transformInitData` in useConnection.ts merges back into the conversation
 *  object — it lives at the top level on the wire because the Rust
 *  `SseEvent::Init` struct carries it as a flat field.
 *
 *  `sequence_id` and `last_sequence_id` are the same number by construction
 *  (the snapshot's own place in the total order equals the highest-ever-
 *  emitted id at subscribe time). Both are required.
 *
 *  `presentation_mode` is `string` (not optional) in the Rust wire type — task
 *  02677 tightened this field from the previously-optional schema shape
 *  after the generated type surfaced the actual wire contract. */
export const SseInitDataSchema = v.looseObject({
  opening: v.nullable(ContinuationOpeningSchema),
  sequence_id: v.number(),
  conversation: ConversationSchema,
  transcript_generation: v.number(),
  transcript_coverage: v.picklist(['complete', 'tail', 'preserve']),
  messages: v.array(MessageSchema),
  steering_messages: v.array(QueuedSteeringMessageSchema),
  agent_working: v.boolean(),
  last_sequence_id: v.number(),
  stream_incarnation: v.string(),
  presentation_mode: v.string(),
  context_window_size: v.number(),
  project_name: v.nullable(v.string()),
  // ReplayRing snapshot (Phase 2: server-side wiring). The reducer does
  // not yet consume these — see `specs/sse_wire/sse_wire.allium`
  // StreamOpened and `tasks/62002` for Phase 3 client wiring. Validate
  // the load-bearing top-level shape now so a future reducer addition
  // can rely on the fields being present and well-typed.
  //
  // `pending_events` is intentionally `unknown[]`: Phase 3 will apply
  // the per-event schemas (SseTokenDataSchema etc.) at replay time so
  // each entry is validated through the same path as its live
  // counterpart. Validating it here as a strongly-typed discriminated
  // union would require a recursive SseWireEvent schema that drifts
  // independently from the per-event validators below.
  pending_anchor_sequence_id: v.number(),
  pending_events: v.array(v.unknown()),
  pending_truncated: v.boolean(),
  // Snapshot of live activity for the children pending at subscribe time.
  // Missing (older server) decodes as no activity.
  sub_agent_activity: v.optional(v.array(SubAgentActivitySchema), []),
}) satisfies v.GenericSchema<unknown, WireInitData>;

/** `message`: a newly-created message joins the conversation.
 *
 *  The envelope `sequence_id` is the same integer as `message.sequence_id`
 *  by construction (server guarantees equality — see `SseBroadcaster::send_message`
 *  in `src/runtime.rs`). The reducer uses the envelope id for ordering and
 *  the message id for identity-based defense-in-depth dedup. */
export const SseMessageDataSchema = v.looseObject({
  opening: v.nullable(ContinuationOpeningSchema),
  sequence_id: v.number(),
  message: MessageSchema,
}) satisfies v.GenericSchema<unknown, WireMessageData>;

/** `message_updated`: in-place mutation of an existing message's mutable
 *  fields. `display_data` and `content` are optional because either one can
 *  change independently — the server sends both keys (possibly `null`) every
 *  time. `duration_ms` is present only on tool-result updates; absent on
 *  all other paths. `sequence_id` is the envelope id; the persisted
 *  `message.sequence_id` is immutable and not repeated here. */
export const SseMessageUpdatedDataSchema = v.looseObject({
  opening: v.nullable(ContinuationOpeningSchema),
  sequence_id: v.number(),
  message_id: v.string(),
  transcript_generation: v.nullable(v.number()),
  display_data: v.nullable(v.unknown()),
  content: v.nullable(v.unknown()),
  duration_ms: v.exactOptional(v.number()),
}) satisfies v.GenericSchema<unknown, WireMessageUpdatedData>;

const BashProgressLineSchema = v.looseObject({
  offset: v.number(),
  text: v.string(),
});

const BashToolProgressSchema = v.looseObject({
  handle: v.string(),
  start_offset: v.number(),
  end_offset: v.number(),
  truncated_before: v.boolean(),
  lines: v.array(BashProgressLineSchema),
  partial: v.nullable(v.string()),
});

export const SseBashToolProgressDataSchema = v.looseObject({
  sequence_id: v.number(),
  tool_use_id: v.string(),
  progress: BashToolProgressSchema,
}) satisfies v.GenericSchema<unknown, WireBashToolProgressData>;

export type SseBashToolProgressData = v.InferOutput<typeof SseBashToolProgressDataSchema>;

const ERROR_KIND_OPTIONS = [
  'auth',
  'rate_limit',
  'usage_limit_reached',
  'network',
  'invalid_request',
  'prompt_rejected',
  'invalid_response',
  'server_error',
  'server_overloaded',
  'timed_out',
  'cancelled',
  'sub_agent_error',
  'context_exhausted',
  'context_capacity_conflict',
  'planned_context_pressure',
  'output_tokens_exhausted',
  'turn_limit_exhausted',
  'content_filter',
  'connectivity_unavailable',
] as const satisfies readonly WireErrorKind[];

const ErrorPresentationSchema = v.looseObject({
  kind: v.picklist(ERROR_KIND_OPTIONS),
  can_auto_retry: v.boolean(),
  can_user_resume: v.boolean(),
}) satisfies v.GenericSchema<unknown, WireErrorPresentation>;

/** `state_change`: conversation phase transition. The inner `state` is a
 *  discriminated union by `type` (idle / awaiting_llm / tool_executing / …).
 *  Rather than re-derive that union here, we pass the raw value to
 *  `parseConversationState` in utils.ts, which already performs its own
 *  tagged-union validation. We just assert the envelope is present. */
export const SseStateChangeDataSchema = v.looseObject({
  sequence_id: v.number(),
  state: v.unknown(),
  presentation_mode: v.string(),
  /** RFC3339 string on the wire — the same shape as the Init carrier
   *  (`Conversation.state_updated_at` via `#[serde(flatten)]`). The
   *  SSE-handler boundary converts to ms once via `Date.parse(s)`
   *  before storing on the atom. Specs:
   *  `specs/working-phase-visibility/` REQ-WPV-001. */
  state_updated_at: v.string(),
  error: v.exactOptional(ErrorPresentationSchema),
}) satisfies v.GenericSchema<unknown, WireStateChangeData>;

/** `token`: ephemeral streaming delta during an LLM request. */
export const SseTokenDataSchema = v.looseObject({
  sequence_id: v.number(),
  text: v.string(),
  request_id: v.string(),
}) satisfies v.GenericSchema<unknown, WireTokenData>;

/** `llm_first_byte`: marker emitted exactly once per LLM request,
 *  immediately before the first `Token` event for the same `request_id`.
 *  Drives the StateBar's `awaiting LLM response Ns` → `streaming` transition.
 *  Spec: `specs/working-phase-visibility/` REQ-WPV-007. */
export const SseLlmFirstByteDataSchema = v.looseObject({
  sequence_id: v.number(),
  request_id: v.string(),
}) satisfies v.GenericSchema<unknown, WireLlmFirstByteData>;

/** `llm_attempt`: retry-context marker emitted from the executor's
 *  `Effect::ScheduleRetry` handler immediately before the spawned
 *  backoff sleep. Drives the StateBar's `(retry K/N <reason>)`
 *  suffix per specs/llm-retry-visibility/ REQ-LRV-001 / 003. */
export const SseLlmAttemptDataSchema = v.looseObject({
  sequence_id: v.number(),
  attempt: v.number(),
  max_attempts: v.number(),
  reason: v.picklist(LLM_ATTEMPT_REASON_OPTIONS),
  backing_off_ms: v.number(),
  /** RFC3339 string when known; omitted from JSON when None on the
   *  Rust side (`skip_serializing_if = "Option::is_none"`). */
  resets_at: v.exactOptional(v.string()),
}) satisfies v.GenericSchema<unknown, WireLlmAttemptData>;

/** `conversation_update`: partial conversation metadata update. The backend
 *  sends a strict subset of the Conversation fields (see Rust
 *  `ConversationMetadataUpdate`). We accept any object and let the reducer
 *  merge it shallowly — forward compatibility matters here more than
 *  enforcement, because new metadata fields are added frequently. */
export const SseConversationUpdateDataSchema = v.looseObject({
  sequence_id: v.number(),
  conversation: v.record(v.string(), v.unknown()),
}) satisfies v.GenericSchema<unknown, WireConversationUpdateData>;

/** `agent_done`: empty envelope apart from the sequence_id. Still validated
 *  so that a future server change that adds fields can be discovered by a
 *  type-check or a new test rather than a silent nop. */
export const SseAgentDoneDataSchema = v.looseObject({
  sequence_id: v.number(),
}) satisfies v.GenericSchema<unknown, WireAgentDoneData>;

/** `conversation_became_terminal`: carries only the sequence_id today.
 *  Wired up as a no-op in the UI but validated so that if the server starts
 *  including teardown detail it is not silently dropped. */
export const SseConversationBecameTerminalDataSchema = v.looseObject({
  sequence_id: v.number(),
}) satisfies v.GenericSchema<unknown, WireConversationBecameTerminalData>;

/** `error` (backend-application channel): distinguished from a native
 *  EventSource connection error (which arrives with no `data` at all) by
 *  the presence of a parseable JSON body. The backend emits a flat
 *  `message` string plus a typed `error` object; the UI has historically
 *  read `message` and we keep that contract while forwarding the typed
 *  error for kind-aware affordances.
 *
 *  Native EventSource connection-reset errors go through a different path
 *  in useConnection.ts and do not use this schema. */
export const SseErrorDataSchema = v.looseObject({
  sequence_id: v.number(),
  message: v.string(),
  error: v.unknown(),
}) satisfies v.GenericSchema<unknown, WireErrorData>;

/** `conversation_hard_deleted`: REQ-BED-032 step 6. Conversation row is gone
 *  from SQLite; its runtime resources (bash handles, tmux server, browser)
 *  have been cleaned up. UI subscribers refresh sidebar /
 *  navigation. The cascade today emits this on the per-conversation
 *  channel only; sidebar listeners that aren't on the deleted conversation
 *  rely on the `DesktopLayout` 5s polling to pick up the deletion. */
export const SseConversationHardDeletedDataSchema = v.looseObject({
  sequence_id: v.number(),
  conversation_id: v.string(),
  deleted_conversation_ids: v.array(v.string()),
}) satisfies v.GenericSchema<unknown, WireConversationHardDeletedData>;

/** `browser_session_state`: fired on the server's create / destroy edge for
 *  a browser session in `BrowserSessionManager`. The UI uses this as the
 *  single source of truth for whether to show / auto-mount the live browser
 *  view (REQ-BT-018). Replaces the old client-side proxy that walked
 *  messages looking for `browser_*` tool uses. */
export const SseBrowserSessionStateDataSchema = v.looseObject({
  sequence_id: v.number(),
  active: v.boolean(),
}) satisfies v.GenericSchema<unknown, WireBrowserSessionStateData>;

/** `steer_message_queued`: a steering message was accepted and queued for
 *  delivery when the conversation next reaches `Idle`. The UI uses this to
 *  confirm the client-side `steering_queued` status and surface a queue
 *  position indicator on the message bubble. */
export const SseSteerMessageQueuedDataSchema = v.looseObject({
  sequence_id: v.number(),
  message: QueuedSteeringMessageSchema,
  queue_position: v.number(),
}) satisfies v.GenericSchema<unknown, WireSteerMessageQueuedData>;

export const SseSteerMessageCancelledDataSchema = v.looseObject({
  sequence_id: v.number(),
  message_id: v.string(),
}) satisfies v.GenericSchema<unknown, WireSteerMessageCancelledData>;

/** Per-window quota state (`primary` / `secondary` slots inside QuotaDetails).
 *  `used_percent` is the only guaranteed field; `window_minutes` and
 *  `resets_at` are absent on minimal codex payloads. */
const RateLimitWindowSchema = v.looseObject({
  used_percent: v.number(),
  window_minutes: v.nullable(v.number()),
  resets_at: v.nullable(v.number()),
}) satisfies v.GenericSchema<unknown, WireRateLimitWindow>;

const QuotaLimitFamilySchema = v.looseObject({
  limit_name: v.string(),
  primary: v.nullable(RateLimitWindowSchema),
  secondary: v.nullable(RateLimitWindowSchema),
});

const CreditsSnapshotSchema = v.looseObject({
  has_credits: v.boolean(),
  unlimited: v.boolean(),
  balance: v.nullable(v.string()),
}) satisfies v.GenericSchema<unknown, WireCreditsSnapshot>;

const SpendControlLimitSnapshotSchema = v.looseObject({
  limit: v.string(),
  used: v.string(),
  remaining_percent: v.number(),
  resets_at: v.number(),
});

const RateLimitReachedTypeSchema = v.picklist([
  'rate_limit_reached',
  'workspace_owner_credits_depleted',
  'workspace_member_credits_depleted',
  'workspace_owner_usage_limit_reached',
  'workspace_member_usage_limit_reached',
]);

/** Structured quota state — every field is nullable per the Rust spec
 *  (`crates/phoenix-ide/src/llm/rate_limit.rs`). The SSE-event path
 *  (task 67003) populates `primary` / `secondary` / `credits` /
 *  `plan_type` / `limit_id`; the 429-header path adds `resets_at`,
 *  `limit_name`, `promo_message`. */
const QuotaDetailsSchema = v.looseObject({
  plan_type: v.nullable(v.string()),
  resets_at: v.nullable(v.string()),
  limit_id: v.nullable(v.string()),
  limit_name: v.nullable(v.string()),
  primary: v.nullable(RateLimitWindowSchema),
  secondary: v.nullable(RateLimitWindowSchema),
  additional_limits: v.array(QuotaLimitFamilySchema),
  credits: v.nullable(CreditsSnapshotSchema),
  individual_limit: v.nullable(SpendControlLimitSnapshotSchema),
  promo_message: v.nullable(v.string()),
  rate_limit_reached_type: v.nullable(RateLimitReachedTypeSchema),
}) satisfies v.GenericSchema<unknown, WireQuotaDetails>;

/** `rate_limit_snapshot`: mid-stream quota update from the codex backend
 *  (task 67003). Ephemeral — not persisted; the latest snapshot drives
 *  the Settings dropdown's quota row. */
export const SseRateLimitSnapshotDataSchema = v.looseObject({
  sequence_id: v.number(),
  snapshot: QuotaDetailsSchema,
}) satisfies v.GenericSchema<unknown, WireRateLimitSnapshotData>;

/** `work_scope_update`: full refreshed `WorkScopeInventory` snapshot pushed
 *  when a bash handle or browser session in the scope changes state
 *  (REQ-WSUI-007). We validate the load-bearing `sequence_id` (the field the
 *  reducer's `applyIfNewer` total order depends on) and carry the `inventory`
 *  body through as trusted wire data — the Rust-side `WorkScopeInventory` is
 *  the structural source of truth, mirrored by the generated TS type. The
 *  `satisfies` binding still lights up a tsc error if the Rust event reshapes
 *  its envelope. */
export const SseWorkScopeUpdateDataSchema = v.pipe(
  v.looseObject({
    sequence_id: v.number(),
    inventory: v.unknown(),
  }),
  v.transform(
    (obj): WireWorkScopeUpdateData => ({
      sequence_id: obj.sequence_id,
      inventory: obj.inventory as WireWorkScopeInventory,
    }),
  ),
) satisfies v.GenericSchema<unknown, WireWorkScopeUpdateData>;

/** `sub_agent_activity`: a pending child's latest state and retry context,
 *  broadcast on the parent's stream. Ephemeral; rides the replay ring. */
export const SseSubAgentActivityDataSchema = v.looseObject({
  sequence_id: v.number(),
  activity: SubAgentActivitySchema,
}) satisfies v.GenericSchema<unknown, WireSubAgentActivityData>;

// ---------------------------------------------------------------------------
// Chain Q&A wire-event schemas (Phoenix Chains v1, REQ-CHN-004 / 005).
//
// Distinct from the conversation-scoped events above because chain
// broadcasters carry a per-question demux discriminator (`chain_qa_id`)
// instead of the per-conversation monotonic `sequence_id`. Schemas use the
// same `satisfies v.GenericSchema<unknown, T>` annotation pattern so a
// Rust-side change to `ChainSseWireEvent` lights up here as a tsc error
// against the generated TS type.
// ---------------------------------------------------------------------------

/** Streaming token chunk for an in-flight chain Q&A. */
export const ChainQaTokenSchema = v.looseObject({
  chain_qa_id: v.string(),
  delta: v.string(),
}) satisfies v.GenericSchema<unknown, WireChainQaTokenData>;

export const ChainQaAnswerResetSchema = v.looseObject({
  chain_qa_id: v.string(),
}) satisfies v.GenericSchema<unknown, Omit<Extract<ChainSseWireEvent, { type: 'chain_qa_answer_reset' }>, 'type'>>;
export type ChainQaAnswerResetData = v.InferOutput<typeof ChainQaAnswerResetSchema>;

/** Stream completed cleanly. `full_answer` matches what was just persisted
 *  to `chain_qa.answer`; subsequent reads via the GET endpoint return the
 *  same string. */
export const ChainQaCompletedSchema = v.looseObject({
  chain_qa_id: v.string(),
  full_answer: v.string(),
}) satisfies v.GenericSchema<unknown, WireChainQaCompletedData>;

/** Stream ended in error before producing a full answer. `partial_answer`
 *  carries whatever tokens streamed before the failure (may be `null` when
 *  no token was emitted). */
export const ChainQaFailedSchema = v.looseObject({
  chain_qa_id: v.string(),
  error: v.string(),
  partial_answer: v.nullable(v.string()),
}) satisfies v.GenericSchema<unknown, WireChainQaFailedData>;

// ---------------------------------------------------------------------------
// Product-conversation list stream (`/api/product-conversations/events`).
// Its first event is the list; later events are the per-conversation wire
// events above.
// ---------------------------------------------------------------------------

const ProductConversationReadStateSchema = v.variant('state', [
  v.looseObject({ state: v.literal('read') }),
  v.looseObject({ state: v.literal('unread'), reason: v.picklist(['marked', 'new_activity']) }),
]);

/** `product_conversations_snapshot`: the list as of `sequence_id`. Rows are
 *  checked to be objects only, as the list read's rows are. */
export const ProductConversationsSnapshotSchema = v.looseObject({
  sequence_id: v.number(),
  list: v.looseObject({
    product_conversations: v.array(v.custom<WireProductConversationsSnapshot['list']['product_conversations'][number]>(
      (row) => typeof row === 'object' && row !== null && !Array.isArray(row),
    )),
    coordinator: v.nullable(v.looseObject({
      product_conversation_id: v.string(),
      read_state: ProductConversationReadStateSchema,
    })),
    history_count: v.number(),
  }),
}) satisfies v.GenericSchema<unknown, WireProductConversationsSnapshot>;
export type ProductConversationsSnapshotData = v.InferOutput<typeof ProductConversationsSnapshotSchema>;

export type ChainQaTokenData = v.InferOutput<typeof ChainQaTokenSchema>;
export type ChainQaCompletedData = v.InferOutput<typeof ChainQaCompletedSchema>;
export type ChainQaFailedData = v.InferOutput<typeof ChainQaFailedSchema>;

// The `Sse*Data` types callers import are the schemas' `InferOutput`s —
// i.e. what the validator produces after transforming wire data into UI
// types (Conversation, Message). This is what the reducer and hooks
// actually consume. The schemas' `satisfies v.GenericSchema<unknown, T>`
// annotations bind each schema to its Rust-generated wire shape for
// compile-time drift detection.
export type SseInitData = v.InferOutput<typeof SseInitDataSchema>;
export type SseMessageData = v.InferOutput<typeof SseMessageDataSchema>;
export type SseMessageUpdatedData = v.InferOutput<typeof SseMessageUpdatedDataSchema>;
export type SseStateChangeData = v.InferOutput<typeof SseStateChangeDataSchema>;
export type SseTokenData = v.InferOutput<typeof SseTokenDataSchema>;
export type SseConversationUpdateData = v.InferOutput<typeof SseConversationUpdateDataSchema>;
export type SseAgentDoneData = v.InferOutput<typeof SseAgentDoneDataSchema>;
export type SseConversationBecameTerminalData = v.InferOutput<
  typeof SseConversationBecameTerminalDataSchema
>;
export type SseErrorData = v.InferOutput<typeof SseErrorDataSchema>;
export type SseConversationHardDeletedData = v.InferOutput<
  typeof SseConversationHardDeletedDataSchema
>;
export type SseBrowserSessionStateData = v.InferOutput<
  typeof SseBrowserSessionStateDataSchema
>;
export type SseSteerMessageQueuedData = v.InferOutput<typeof SseSteerMessageQueuedDataSchema>;
export type SseSteerMessageCancelledData = v.InferOutput<typeof SseSteerMessageCancelledDataSchema>;
export type SseRateLimitSnapshotData = v.InferOutput<typeof SseRateLimitSnapshotDataSchema>;
export type SseWorkScopeUpdateData = v.InferOutput<typeof SseWorkScopeUpdateDataSchema>;
export type SubAgentActivityData = v.InferOutput<typeof SubAgentActivitySchema>;
export type SseSubAgentActivityData = v.InferOutput<typeof SseSubAgentActivityDataSchema>;
export type QuotaDetails = v.InferOutput<typeof QuotaDetailsSchema>;
export type RateLimitWindow = v.InferOutput<typeof RateLimitWindowSchema>;
export type CreditsSnapshot = v.InferOutput<typeof CreditsSnapshotSchema>;

// ---------------------------------------------------------------------------
// Bash and tmux tool response schemas (task 02697).
//
// These validate the JSON the tool emits as `tool_result` content (carried
// inside an enriched message's `content` / `display_data` payload). Each
// schema is annotated `satisfies v.GenericSchema<unknown, T>` against the
// Rust-generated wire type so a Rust-side change surfaces as a tsc error
// here.
//
// Object schemas remain `looseObject` — the backend may add forward-compat
// fields (e.g. additional kill metadata); rejecting unknown keys would
// turn every additive Rust change into a runtime crash.
// ---------------------------------------------------------------------------

const BashRingLineSchema = v.looseObject({
  offset: v.number(),
  bytes: v.string(),
});

const BashRingWindowFieldsSchema = {
  start_offset: v.number(),
  end_offset: v.number(),
  truncated_before: v.boolean(),
  lines: v.array(BashRingLineSchema),
  // The live trailing partial (un-newlined) line; absent on tombstone reads
  // and when there is no in-progress line (skip_serializing_if on the wire).
  partial: v.exactOptional(v.string()),
} as const;

const BashRunningPayloadSchema = v.looseObject({
  status: v.literal('running'),
  handle: v.string(),
  cmd: v.string(),
  label: v.exactOptional(v.nullable(v.string())),
  display: v.string(),
  kill_signal_sent: v.exactOptional(v.nullable(v.string())),
  kill_attempted_at: v.exactOptional(v.nullable(v.string())),
  signal_sent: v.exactOptional(v.nullable(v.string())),
  ...BashRingWindowFieldsSchema,
});

const BashStillRunningPayloadSchema = v.looseObject({
  status: v.literal('still_running'),
  handle: v.string(),
  cmd: v.string(),
  label: v.exactOptional(v.nullable(v.string())),
  waited_ms: v.number(),
  kill_signal_sent: v.exactOptional(v.nullable(v.string())),
  kill_attempted_at: v.exactOptional(v.nullable(v.string())),
  ...BashRingWindowFieldsSchema,
});

const BashKillPendingKernelPayloadSchema = v.looseObject({
  status: v.literal('kill_pending_kernel'),
  handle: v.string(),
  cmd: v.string(),
  label: v.exactOptional(v.nullable(v.string())),
  kill_signal_sent: v.string(),
  kill_attempted_at: v.string(),
  display: v.exactOptional(v.nullable(v.string())),
  signal_sent: v.exactOptional(v.nullable(v.string())),
  waited_ms: v.exactOptional(v.nullable(v.number())),
  ...BashRingWindowFieldsSchema,
});

const BashTombstonedPayloadSchema = v.looseObject({
  status: v.literal('tombstoned'),
  handle: v.string(),
  cmd: v.string(),
  label: v.exactOptional(v.nullable(v.string())),
  final_cause: v.string(),
  exit_code: v.nullable(v.number()),
  signal_number: v.exactOptional(v.nullable(v.number())),
  duration_ms: v.number(),
  finished_at: v.string(),
  kill_signal_sent: v.exactOptional(v.nullable(v.string())),
  kill_attempted_at: v.exactOptional(v.nullable(v.string())),
  display: v.exactOptional(v.nullable(v.string())),
  signal_sent: v.exactOptional(v.nullable(v.string())),
  ...BashRingWindowFieldsSchema,
});

const BashRunTombstonePayloadSchema = (status: 'exited' | 'killed') =>
  v.looseObject({
    status: v.literal(status),
    handle: v.string(),
    cmd: v.string(),
    label: v.exactOptional(v.nullable(v.string())),
    final_cause: v.string(),
    exit_code: v.nullable(v.number()),
    signal_number: v.exactOptional(v.nullable(v.number())),
    duration_ms: v.number(),
    finished_at: v.string(),
    kill_signal_sent: v.exactOptional(v.nullable(v.string())),
    kill_attempted_at: v.exactOptional(v.nullable(v.string())),
    ...BashRingWindowFieldsSchema,
  });

const BashUnregisteredRunFields = {
  cmd: v.string(),
  label: v.nullable(v.string()),
  launch_error: v.picklist(['identity_unavailable', 'registration_failed']),
  descendants: v.literal('unverified'),
  output_complete: v.boolean(),
  duration_ms: v.number(),
  ...BashRingWindowFieldsSchema,
};

const BashUnregisteredTerminalSchema = (status: 'unregistered_exited' | 'unregistered_killed') =>
  v.looseObject({
    status: v.literal(status),
    ...BashUnregisteredRunFields,
    exit_code: v.nullable(v.number()),
    signal_number: v.nullable(v.number()),
  });

const BashOutcomeUnknownSchema = v.looseObject({
  status: v.literal('outcome_unknown'),
  ...BashUnregisteredRunFields,
  error: v.string(),
  error_message: v.string(),
});

const BashWaiterPanickedPayloadSchema = v.looseObject({
  status: v.literal('waiter_panicked'),
  handle: v.string(),
  cmd: v.string(),
  label: v.exactOptional(v.nullable(v.string())),
  error_message: v.string(),
});

/** Discriminated bash response. Branches by the `status` tag (REQ-BASH-002 /
 *  REQ-BASH-003 / REQ-BASH-006). Drift from the Rust wire type surfaces as a
 *  tsc error against the `satisfies` annotation. */
export const BashResponseSchema = v.variant('status', [
  BashRunningPayloadSchema,
  BashStillRunningPayloadSchema,
  BashKillPendingKernelPayloadSchema,
  BashTombstonedPayloadSchema,
  BashRunTombstonePayloadSchema('exited'),
  BashRunTombstonePayloadSchema('killed'),
  BashUnregisteredTerminalSchema('unregistered_exited'),
  BashUnregisteredTerminalSchema('unregistered_killed'),
  BashOutcomeUnknownSchema,
  BashWaiterPanickedPayloadSchema,
]) satisfies v.GenericSchema<unknown, WireBashResponse>;

const BashLiveHandleSummarySchema = v.looseObject({
  handle: v.string(),
  cmd: v.string(),
  label: v.exactOptional(v.nullable(v.string())),
  age_seconds: v.number(),
  status: v.string(),
});

/** Bash error envelope (REQ-BASH-008). */
export const BashErrorResponseSchema = v.variant('error', [
  v.looseObject({
    error: v.literal('handle_not_found'),
    error_message: v.string(),
    handle_id: v.string(),
    hint: v.string(),
  }),
  v.looseObject({
    error: v.literal('handle_cap_reached'),
    error_message: v.string(),
    cap: v.number(),
    live_handles: v.array(BashLiveHandleSummarySchema),
    hint: v.string(),
  }),
  v.looseObject({
    error: v.literal('wait_seconds_out_of_range'),
    error_message: v.string(),
    provided: v.number(),
    max_wait_seconds: v.number(),
  }),
  v.looseObject({
    error: v.literal('command_safety_rejected'),
    error_message: v.string(),
    reason: v.string(),
  }),
  v.looseObject({
    error: v.literal('spawn_failed'),
    error_message: v.string(),
  }),
  v.looseObject({
    error: v.literal('launch_release_unknown'),
    error_message: v.string(),
    handle: v.string(),
  }),
  v.looseObject({
    error: v.literal('mutually_exclusive_modes'),
    error_message: v.string(),
    conflicting_args: v.array(v.string()),
    recommended_action: v.string(),
  }),
]) satisfies v.GenericSchema<unknown, WireBashErrorResponse>;

/** Tmux tool successful response (REQ-TMUX-012). stdout / stderr are kept
 *  separate (different from bash's combined ring buffer) because tmux
 *  subcommands emit structured CLI output where the distinction matters. */
export const TmuxToolResponseSchema = v.looseObject({
  status: v.string(),
  exit_code: v.nullable(v.number()),
  duration_ms: v.number(),
  stdout: v.string(),
  stderr: v.string(),
  truncated: v.boolean(),
}) satisfies v.GenericSchema<unknown, WireTmuxToolResponse>;

/** Tmux tool error envelope (matches `error_envelope` in `src/tools/tmux.rs`). */
export const TmuxErrorResponseSchema = v.looseObject({
  error: v.string(),
  message: v.string(),
}) satisfies v.GenericSchema<unknown, WireTmuxErrorResponse>;

export type BashResponseData = v.InferOutput<typeof BashResponseSchema>;
export type BashErrorResponseData = v.InferOutput<typeof BashErrorResponseSchema>;
export type TmuxToolResponseData = v.InferOutput<typeof TmuxToolResponseSchema>;
export type TmuxErrorResponseData = v.InferOutput<typeof TmuxErrorResponseSchema>;
