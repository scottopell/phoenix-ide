# LLM Retry Visibility

## User Story

As a user watching a Phoenix conversation, I need to see why a turn is taking a long time, which retry policy applies, how many attempts remain, and when the next attempt is due.

## Background

When the LLM client returns a retryable `LlmError`
(`Network | RateLimit | ServerError | TimedOut`) or receives the dedicated `ServerOverloaded` capacity outcome, the executor maps it to an `LlmOutcome` and feeds an
`Event::LlmError` to the state machine. The state machine
(`handle_core_error_retry` in `transition.rs`, and `handle_core_continuation`
for the post-tool-round path) bumps the `attempt` counter, schedules a
backoff via `Effect::ScheduleRetry { delay, attempt }`, and emits an
`Effect::NotifyStateChange`. The executor's `Effect::ScheduleRetry`
handler (`ConversationRuntime::execute_effect`) spawns a sleep task that emits
`EffectOutcome::RetryTimeout` to drive `RetryTimeout -> RequestLlm`
when the delay elapses. A `ServerError`, `Network` or `TimedOut` attempt
that streamed nothing for at least two minutes is a silent stall and is
never retried automatically (REQ-LRV-009).

The state's `attempt` field is surfaced on the wire as part of
the `StateChange.state` payload (clients can read `state.attempt`).
The retry-attempt projection carries the following context between the executor and the client:

- **The reason** (`RateLimit | ServerError | Network | TimedOut | ServerOverloaded`), classified by
  `llm_error_to_outcome` and surfaced as `LlmAttempt.reason`.
- **The backoff delay**, surfaced as `LlmAttempt.backing_off_ms`.
- **The quota reset timestamp**, surfaced as `LlmAttempt.resets_at` when known.
- **The maximum attempts**, surfaced as `LlmAttempt.max_attempts`.

This spec adds the wire/runtime contract for surfacing those values
during the backoff window. The display side that consumes them is
governed by `specs/working-phase-visibility/`'s REQ-WPV-003: the
producer here owns the data, the sibling spec owns the rendering.

## Requirements

### REQ-LRV-001: Retry Context Wire Event

WHEN the state machine schedules a retry for a retryable `LlmError`
(`Effect::ScheduleRetry` is emitted from either `handle_core_error_retry`
during `LlmRequesting` or `handle_core_continuation` during
`AwaitingContinuation`)
THE SYSTEM SHALL emit an SSE event `LlmAttempt` carrying the retry
context, immediately before the spawned backoff sleep begins

**Wire shape (additive — see design.md for exact field types):**

```
LlmAttempt {
    sequence_id: i64,
    attempt: u32,           // 1-indexed, matches state.attempt
    max_attempts: u32,      // 3 generic; 5 selected-model overload
    reason: LlmAttemptReason,   // RateLimit | ServerError | Network | TimedOut | ServerOverloaded
    backing_off_ms: u64,    // the delay value in Effect::ScheduleRetry
    resets_at: Option<DateTime<Utc>>,  // RFC3339 string, when known
}
```

**Rationale:** The state's `attempt` counter on `StateChange` answers
"how many tries"; it does not answer "why" or "how long until the
next try". Threading the reason and delay through a typed event keeps
the producer (executor) and the consumer (client renderer) coupled by
data, not by string parsing.

---

### REQ-LRV-002: Retry Reason Classification

WHEN classifying an `LlmError` into an `LlmAttemptReason`
THE SYSTEM SHALL map the generic retryable `LlmErrorKind` variants and the dedicated overload classification:

- `LlmErrorKind::RateLimit` -> `LlmAttemptReason::RateLimit`
- `LlmErrorKind::ServerError` -> `LlmAttemptReason::ServerError`
- `LlmErrorKind::Network` -> `LlmAttemptReason::Network`
- `LlmErrorKind::TimedOut` -> `LlmAttemptReason::TimedOut`
- `LlmErrorKind::ServerOverloaded` -> `LlmAttemptReason::ServerOverloaded`

WHEN an `LlmError` outside the generic retryable set and `ServerOverloaded` arrives
THE SYSTEM SHALL NOT emit `LlmAttempt`

WHEN the generic policy schedules a retry
THE SYSTEM SHALL emit `max_attempts = 3` and use nominal waits of 2 and 4 seconds

WHEN a failed attempt is a silent stall (REQ-LRV-009)
THE SYSTEM SHALL NOT schedule a retry or emit `LlmAttempt` for it

WHEN selected-model overload schedules a retry
THE SYSTEM SHALL emit reason `ServerOverloaded`, `max_attempts = 5`, and the persisted remaining backoff

**Rationale:** The reason and maximum are carried per event because generic transient failures and selected-model capacity use different bounded policies.

---

### REQ-LRV-003: Cross-Spec Contract with Working-Phase Visibility

WHEN `specs/working-phase-visibility/`'s `TurnRetryContext` entity is
populated
THE SYSTEM SHALL source the population from a received `LlmAttempt`
event (one rule, owned by this spec, that creates or updates
`TurnRetryContext{view}` on each arrival)

WHEN the consumer's `render_retry_modifier_for(view)` helper produces
its `(retry K/N <reason>)` suffix
THE SYSTEM SHALL source `K` from `LlmAttempt.attempt`, `N` from
`LlmAttempt.max_attempts`, and `<reason>` from `LlmAttempt.reason`
formatted by a shared helper owned here (`reason_text(reason) ->
String`)

**Rationale:** This producer spec owns the canonical `RetryContext`; `working-phase-visibility.allium` imports it as a consumer, preventing a circular dependency or parallel representation.

---

### REQ-LRV-004: Sub-Agent Retries Stay Local

WHEN a sub-agent conversation's state machine schedules a retry
THE SYSTEM SHALL emit `LlmAttempt` on the **sub-agent's** SSE stream
only — NOT on the parent's

WHEN a user views the parent conversation while a sub-agent is
retrying
THE SYSTEM SHALL display the parent's own retry context (which may be
absent) in the parent's StateBar, NOT a roll-up of the sub-agent's retries

WHEN a pending sub-agent schedules a retry or changes state
THE SYSTEM SHALL carry that child's retry and phase to the parent only as
the per-child `sub_agent_activity` projection defined by
`specs/subagents/requirements.md` REQ-SA-013, rendered on that child's
pending card and never in the parent's retry context

**Rationale:** Phoenix sub-agents run as independent conversations with their own SSE streams and state machines. A parent's StateBar describes the parent's own request; mixing a child's backoff into it would misstate what the parent is doing. A child's retry still matters to someone watching the parent, so it appears on that child's own pending card. A cross-conversation view of stuck agents remains a separate aggregate-dashboard concern (see the
`AggregateActivityDashboard` deferred entry in
`working-phase-visibility.allium`).

---

### REQ-LRV-005: Cancellation and Close Retire Retry Visibility

WHEN the user cancels during a retry backoff window (the executor's
spawned `RetryTimeout` task is sleeping)
THE SYSTEM SHALL transition the conversation to a `Cancelling`
variant via the existing state-machine cancel path, and the
ScheduledRetry task's eventual `RetryTimeout` event SHALL be filtered
by the state machine as stale
AND the retry countdown SHALL be cleared

WHEN Close settles a conversation during overload wait or dispatch
THE SYSTEM SHALL clear the retry countdown and retire the timer and provider admission
AND a stale retry event SHALL NOT recreate retry visibility

WHEN the conversation is in any `Cancelling*` variant with a
`TurnRetryContext` populated
THE SYSTEM SHALL continue to display the retry suffix until either
(a) the turn reaches a terminal state (`AgentDone` clears it per the
working-phase-visibility spec) or (b) a fresh `LlmAttempt` arrives

**Rationale:** Cancellation and Close are authority-retirement operations, not additional retry outcomes. Clearing their visibility with the same generation prevents a stale timer or provider completion from presenting work that can no longer commit.

---

### REQ-LRV-006: Post-Hoc Retry Badge on Assistant Message

WHEN an assistant message is persisted after a turn that retried at
least once
THE SYSTEM SHALL record the final retry count on the persisted
message's `display_data` as a typed `retry_count: u32` field
(reusing the typed display_data side-channel pattern that
working-phase-visibility uses for `tool_starts: BTreeMap<String,
i64>`)

WHEN the UI renders an assistant message whose `display_data.retry_count`
is greater than zero
THE SYSTEM SHALL display a `(retried Nx)` badge on the message
header

**Rationale:** During the turn, the retry context appears in the
StateBar as a live modifier. After the turn completes, the StateBar
clears (per
`TurnRetryContextClearedOnAgentDone` in working-phase-visibility)
and the audit trail of "this answer took 2 retries" would
otherwise vanish. The typed field on the persisted message is
the long-lived record. Keying it on `display_data` mirrors the typed `duration_ms` and `tool_starts` presentation metadata conventions — the same side-channel and shape.

---

### REQ-LRV-007: LlmAttempt and RateLimitSnapshot Are Distinct

THE SYSTEM SHALL emit `LlmAttempt` and `RateLimitSnapshot` as
distinct SSE wire variants, with non-overlapping lifecycles:

- `RateLimitSnapshot` is emitted mid-call (on a successful turn from
  parsed `x-codex-*` headers, or on a terminal 429 replayed from
  `UsageLimitReached.details`). It carries the full `QuotaDetails`.
  Like all `send_seq` broadcasts it **is appended to the replay ring**
  and whitelisted in `sse_wire.allium` (`EphemeralEventAppendedToReplayRing`),
  but its semantics are **point-in-time**: a reconnecting client treats
  a replayed snapshot as possibly-stale quota data (the live quota may
  have moved since), so dropping or ignoring a replayed snapshot is
  acceptable.
- `LlmAttempt` is emitted at retry-schedule time (from
  `Effect::ScheduleRetry`). It carries only the per-attempt context
  needed to render the retry modifier on the StateBar. It is **also in
  the replay ring**, and unlike `RateLimitSnapshot` it is
  **load-bearing on reconnect**: a mid-backoff reconnect must replay it
  to reconstruct the in-flight retry display.

**Rationale:** Both events involve rate-limit data, but they answer
different questions ("what is the current quota?" vs "what is the
current retry context?") and have different staleness properties on
reconnect — `RateLimitSnapshot` is informational/point-in-time while
`LlmAttempt` is load-bearing for reconstructing the retry suffix.
Unifying them would mean attaching retry context to the QuotaDetails
carrier (which structurally implies a quota snapshot exists, and it
doesn't for non-codex providers) or coercing the load-bearing retry
event into the point-in-time staleness contract. Keeping them distinct
preserves both contracts.

---

### REQ-LRV-008: Selected-Model Overload Countdown

WHEN a selected-model overload retry is waiting
THE SYSTEM SHALL display reason `server overloaded`, target attempt, maximum attempts, and a live countdown derived from the persisted retry time

WHEN the overload retry is restored after reconnect or process restart
THE SYSTEM SHALL reconstruct the same target attempt, maximum attempts, and remaining countdown from persisted state

WHEN an over-30-second `Retry-After` hint, attempt exhaustion, or the absolute overload deadline stops automatic retry
THE SYSTEM SHALL replace the countdown with a visible terminal error or recoverable continuation failure
AND SHALL NOT imply that another retry remains scheduled

**Rationale:** Capacity retry can wait materially longer than the generic path. A countdown distinguishes deliberate backoff from a stalled request, while terminal visibility prevents a rejected long provider hint from becoming silent waiting.

---

### REQ-LRV-009: Silent-Stall Retry Cap

A *silent stall* is a failed conversation-turn LLM attempt that meets all of
these conditions:

- its error kind is `ServerError`, `Network` or `TimedOut`;
- it ended on a streaming transport (HTTP SSE or WebSocket);
- it received zero provider stream events, counting events received on any
  earlier stream of the attempt (a reconnect or a transport fallback) as well
  as on the one it ended on;
- it lasted at least 120 seconds (`SILENT_STALL_THRESHOLD`; the bound is
  inclusive, so 119,999 ms is not a stall and 120,000 ms is).

WHEN a failed attempt is a silent stall
THE SYSTEM SHALL NOT schedule an automatic retry on any path, including a
sub-agent request and a generic transient failure during a selected-model
overload retry
AND SHALL NOT emit `Effect::ScheduleRetry` or `LlmAttempt` for it
AND SHALL move the request to its terminal state (`Error` for a conversation,
`Failed` for a sub-agent) with the attempt's own `ErrorKind`, which remains
user-resumable

WHEN an attempt ended on a non-streaming transport
THE SYSTEM SHALL NOT treat it as a silent stall, because such a transport
reports zero provider events whether or not the provider responded

WHEN a continuation-summary request fails
THE SYSTEM SHALL NOT judge it for a silent stall, whatever its transport,
event count or duration
AND SHALL apply the continuation retry policy for its error kind

WHEN an attempt fails with `RateLimit`, `InvalidResponse`, `ServerOverloaded`,
or a kind with no automatic retry policy
THE SYSTEM SHALL apply that kind's own policy regardless of elapsed time or
event count

WHEN a failure of a generic auto-retryable kind (`RateLimit`, `ServerError`,
`Network`, `TimedOut`, `InvalidResponse`) ends automatic retry, including
a silent stall that ends a selected-model overload retry
AND the executor observed the failed streaming attempt's timing
THE SYSTEM SHALL report it as
`Failed after N attempt[s] (<elapsed> elapsed, M provider event[s]): <provider message>`
where N is the attempt that failed, `<elapsed>` spans from the first
attempt's dispatch to this failure including backoff, and M sums provider
events across those attempts, each counted as in the silent-stall definition
AND SHALL use the singular `attempt` / `provider event` for a count of one
AND SHALL format each duration as `42s` under a minute, `15m 04s` under an
hour, and `1h 02m` otherwise

WHEN the failed attempt was a silent stall
THE SYSTEM SHALL append
` Automatic retry skipped: the last attempt received no provider events for <attempt elapsed>, so an identical request is likely to stall again.`
where `<attempt elapsed>` is that attempt's own duration

WHEN no attempt timing was observed
THE SYSTEM SHALL report `Failed after N attempt[s]: <provider message>`

Examples:

- `Failed after 3 attempts (15m 04s elapsed, 7 provider events): Server error 500: boom`
- `Failed after 1 attempt (5m 01s elapsed, 0 provider events): Server error 503: … Automatic retry skipped: the last attempt received no provider events for 5m 01s, so an identical request is likely to stall again.`

**Rationale:** An attempt that receives nothing for two minutes most likely
hit an idle limit for that model and request, so resending identical bytes
most likely stalls again and costs minutes per try. Stopping costs one user
resume or a parent choosing a different model. The decision needs no
persisted state: the reducer judges each failure from its own observation,
so the generic maximum and waits stay unchanged for fast failures. The
telemetry in the failure text lets the user, and a parent model reading a
child's failure, see that the request stalled rather than failed fast.
See ADR-368.

---

### REQ-LRV-010: Retryable Attempt Failure Logging

WHEN a provider request for a conversation turn or a continuation summary
returns an error whose kind has an automatic retry policy (`Network`,
`TimedOut`, `RateLimit`, `ServerError`, `InvalidResponse`,
`ServerOverloaded`)
THE SYSTEM SHALL emit at most one WARN log event per failed attempt,
`Retryable LLM attempt failed`, under the `phoenix_ide::runtime::executor`
target, which the default log filter keeps, and SHALL emit it for every such
attempt except one whose timeout races a user cancellation, which may log none
AND SHALL include the fields `conversation_id`, `model`, `access_plan`,
`attempt`, `error_kind`, `elapsed_ms`, `provider_event_count`,
`silent_stall` and `error`
AND SHALL leave `elapsed_ms` and `provider_event_count` empty when the
attempt's metrics were not finalized
AND SHALL report in `provider_event_count` the events received on every
stream the attempt used, including ones a reconnect or fallback replaced
AND SHALL set `silent_stall` true exactly when a conversation-turn attempt
meets the REQ-LRV-009 silent-stall definition, and false for every
continuation-summary attempt
AND SHALL bound `error` to its first 500 bytes, cut back to a UTF-8
character boundary and followed by `…` when truncated

WHEN the error's kind has no automatic retry policy
THE SYSTEM SHALL NOT emit this event

**Rationale:** Retryable failures are the ones that otherwise leave no
trace: the turn may recover, or fail minutes later with only the last
message. One line per failed attempt, with its duration and event count,
lets an operator tell a fast 5xx from a silent stall. The line records the
attempt, not the retry decision; that stays with the state machine, and
`silent_stall=true` records why no retry followed.

---

## Out of Scope

- Provider-specific retry budgets beyond the semantic distinction between generic transient failures and selected-model overload.
- A server-pushed countdown clock; clients derive remaining time from persisted retry timing and elapsed time.
- A retry-events query API ("show me all retries for conversation X").
  The `display_data.retry_count` badge (REQ-LRV-006) plus
  server-side logs (REQ-LRV-010) cover diagnostics needs.
- Cross-conversation retry rollups (a parent's StateBar or an
  aggregate view summarizing child retries). Each pending child's own
  retry appears only on its pending card (REQ-LRV-004, REQ-SA-013).
- Per-tool retry badges (a tool widget showing "this tool's
  underlying LLM turn retried 2x") — deferred per
  `working-phase-visibility.allium`'s `PerArtifactRetryBadge`
  deferred entry.
