# ADR-368: Silent LLM stalls skip automatic retry; children push live activity to their parent

- **Status:** Accepted
- **Date:** 2026-12-09
- **Affects:** REQ-LRV-002, REQ-LRV-004, REQ-LRV-009, REQ-LRV-010, REQ-LLM-006, REQ-BED-006, REQ-SA-004, REQ-SA-013; Allium `LlmAttemptFailure`, `SilentStallSkipsAutomaticRetry`, `ExhaustedRetryReportsObservedTelemetry`, `RetryableAttemptFailureLogged`, `SilentStallNeverSchedulesRetry`, `SilentStallMatchesDefinition` (llm-retry-visibility); `SubAgentActivity`, `InitSnapshot.sub_agent_activity`, `SubAgentActivityBroadcast` (sse_wire)

## Context

A sub-agent ran on a model that thinks silently before its first output
event, behind a proxy that cuts idle connections after 300 seconds. Its
turn failed after about 301 seconds with zero provider events. Phoenix
retried it three times, about 15 minutes in total, under the same generic
policy it applies to a 100 ms 503. During that time:

- **No server warning.** The only failure log was
  `tracing::error!("LLM streaming request failed")` in the `phoenix_llm`
  crate. `DEFAULT_LOG_FILTER` keeps only `phoenix_ide`, so it was dropped.
- **The parent saw "running".** A parent learns nothing about a child
  until the child's terminal result. The pending card showed a spinner.
- **The parent model got a bare failure.** The child's failure text had no
  duration or event count, so the parent respawned the identical call.

The code shape at the time bounded the options:

- `retry_policy(kind)` in the state machine decided retries from
  `ErrorKind` alone. `Event::LlmError` carried no timing. The attempt's
  duration and provider event count existed only in the executor's
  finalized `LlmAttemptMetrics`, which went to `llm_request_metrics`.
- `LlmRequesting` keeps only `attempt`. The emitted `LlmAttempt` must carry
  `max_attempts = max_attempts_for(reason)`, with 2 s / 4 s generic waits.
- Continuation summaries use non-streaming `complete()`, whose metrics
  report zero provider events whether or not the provider answered.
- The child's failure text is `ConvState::Failed.error`. Every route to
  the parent (live `NotifyParent`, the `terminal_sub_agent_outcome`
  rebuild, `continue_subagent`) and all three summary renderers (core,
  executor, `phoenix-db` fan-in) print that string after a `Failed: `
  prefix, so a text that already began `Failed after …` would read
  `Failed: Failed after …`.
- `PendingSubAgent` is `{agent_id, child_id, task, mode}` inside the
  parent's persisted `conversations.state` blob.

## Options considered

### Silent-stall retry policy

1. **Keep the generic policy.** No change. A stall costs up to three full
   idle timeouts per request, and nothing tells the user or parent why.
2. **Allow one retry after a silent stall.** It covers a one-off stall. But
   it needs state that persists across attempts so the cap holds after the
   first stall, and it changes N mid-episode (3 → 2), breaking
   `LlmAttempt.max_attempts = max_attempts_for(reason)`.
3. **No automatic retry after a silent stall.** The reducer judges each
   failure from its own observation. No new persisted state. Costs one user
   resume when the stall was a one-off.

### Threshold

1. **A low threshold (about 30 s).** Catches stalls sooner but overlaps
   slow first tokens on long prompts or high reasoning effort.
2. **120 s, inclusive.** Far above normal time to first event (seconds) and
   below common idle cutoffs at or above 120 s, including this proxy's
   300 s and Phoenix's own 600 s attempt deadline.
3. **Per-model or per-plan thresholds.** More precise, but adds
   configuration nobody has asked for.

### Where timing is observed

1. **Every transport.** Non-streaming responses report zero events by
   construction, so every slow continuation would be misjudged as a stall.
2. **Streaming transports only (HTTP SSE, WebSocket).** Non-streaming
   attempts carry no observation and keep their existing policy.

### Carrying telemetry to the parent

1. **A typed field on `SubAgentOutcome::Failure`.** Structured, but it must
   also live on `ConvState::Failed` and `SubAgentState::Failed`, or the
   rebuild path from the child's state drops it. That means schema, wire,
   TypeScript and Swift changes for data nothing reads structurally.
2. **Telemetry in the failure string.** One reducer formatter writes
   attempts, elapsed time and event count into `ConvState::Failed.error`,
   which already reaches every path.

### Live child activity on the parent

1. **Add volatile fields to `PendingSubAgent`.** Changes the persisted
   parent state blob and its wire shape for data that is stale after a
   restart.
2. **Parent-side cache fed by child events.** The parent would need to
   clear it on every child exit path.
3. **Child-owned watch plus push.** Each child writes its current activity
   to a `watch` on its own runtime handle and asks `RuntimeManager` to
   broadcast it on the live parent's stream. The parent's `init` reads the
   watches of the children in its current pending list.

### Retryable-failure logging

1. **Widen `DEFAULT_LOG_FILTER`** to the extracted crates. Fixes the
   whole class, but needs a per-crate log-volume review.
2. **One WARN under the executor's target**, which the default filter
   already keeps, with every field already local there.

## Decision

**No automatic retry after a silent stall** (option 3). A silent stall is a
`ServerError`, `Network` or `TimedOut` attempt on a streaming transport with
zero provider events that lasted at least 120 s. A request that got nothing
for two minutes most likely hit an idle limit for that model and request,
so resending identical bytes most likely stalls again. The costs are
lopsided: a wrong retry costs another 2–10 minutes; a wrong stop costs one
user resume, or the parent choosing a different model. Unlike one retry,
this needs no persisted state, emits no `ScheduleRetry` or `LlmAttempt`, and
leaves `max_attempts` and the waits unchanged. The request goes to its
terminal state with the same user-resumable `ErrorKind`. `RateLimit`,
`InvalidResponse` and `ServerOverloaded` keep their own policies. The same
check applies to a generic transient failure inside an overload retry, so
the result does not depend on the overload deadline and the threshold
happening to agree.

**120 s, inclusive**, as one constant `SILENT_STALL_THRESHOLD`.

**Streaming transports only.** The executor builds an
`LlmFailureObservation` (attempt and episode timing) from the finalized
metrics of streaming attempts and passes it with `Event::LlmError`.
`retry_policy(kind, observation)` is the single decision point.

**Telemetry in the failure string** (option 2):
`Failed after N attempt[s] (<elapsed> elapsed, M provider event[s]): <message>`,
plus a fixed sentence when the retry was skipped for a stall. All three
renderers call one shared `render_sub_agent_failure`, which prints a text
that already begins `Failed ` unchanged and prefixes any other text with
`Failed: `, so no renderer prints `Failed: Failed`.

**Child-owned watch plus push** (option 3). A new ephemeral SSE event,
`sub_agent_activity`, carries the child's full current activity (state,
time of the last state change, latest scheduled retry). It is appended to
the parent's replay ring and allowed on shared-transcript streams. `init`
gains `sub_agent_activity`, read from the pending children's watches, so a
backoff whose event fell out of an overflowed ring is still shown. The
watch is the only source for both paths, so there is no parent cache to
clear and nothing is added to the parent's persisted state.
`PendingSubAgent` is unchanged. The parent's StateBar still shows only the
parent's own retry.

**WARN under the executor target** (option 2): one
`Retryable LLM attempt failed` line per auto-retryable provider error, in
both the turn and continuation request tasks, with duration, event count
and a `silent_stall` flag. Whether a retry follows stays the reducer's
decision. The default log filter is left as is; its gap for extracted
crates is a separate follow-up.

## Consequences

- **Positive:** A silent stall now costs one idle timeout instead of three.
  The failure text tells the user and a parent model that the request
  stalled rather than failed fast. Operators see one WARN per failed
  attempt with its duration and event count. A parent's pending card shows
  each child's phase, countdown to the next attempt, or in-flight retry.
  Wire, TypeScript and Swift types for errors and parent state are
  unchanged.
- **Negative:** A one-off stall that would have succeeded on retry now
  needs a user resume. A slow model that legitimately emits nothing for
  two minutes on a streaming transport is treated as stalled. Telemetry in
  a string cannot be queried structurally; a future consumer that needs it
  structured must parse the text or add a typed field. Activity is
  in-memory: after a restart, a parent shows nothing for a child until the
  child's next state change. A user cancel that loses a race to an attempt
  timeout produces no WARN. Logs from `phoenix_llm` and other extracted
  crates are still dropped by default.
- **Neutral:** Continuation summaries are never judged as stalls. The
  generic maximum (3) and waits (2 s, 4 s) are unchanged for fast
  failures. Older iOS builds ignore the new event and `init` key.

## References

- `specs/llm-retry-visibility/requirements.md` REQ-LRV-004, REQ-LRV-009,
  REQ-LRV-010; `specs/subagents/requirements.md` REQ-SA-004, REQ-SA-013;
  `specs/bedrock/requirements.md` REQ-BED-006;
  `specs/llm/requirements.md` REQ-LLM-006; `specs/sse_wire/sse_wire.allium`.
- Code: `SILENT_STALL_THRESHOLD`, `LlmAttemptTiming::is_silent_stall`,
  `ErrorKind::auto_retry_policy_after`, `retry_policy`,
  `retry_terminal_message`, `LlmRetryEpisode`, `streaming_attempt_timing`,
  `RetryableFailureLog`, `render_sub_agent_failure`,
  `LiveSubAgentActivity`, `RuntimeManager::publish_sub_agent_activity`,
  `RuntimeManager::sub_agent_activity_snapshot`,
  `SseWireEvent::SubAgentActivity`.
