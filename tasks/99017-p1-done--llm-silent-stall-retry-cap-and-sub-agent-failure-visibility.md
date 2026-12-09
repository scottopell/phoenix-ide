# Stop retrying silent LLM stalls; show child retries and failure details to parents

## Problem

A sub-agent on a model that thinks silently, behind a proxy with a 300s idle cutoff, failed its turn with 0 provider events after ~301s. Phoenix retried it 3 times (~15 min) with the same policy as a 100ms 503. During that time:

- Phoenix logged no warning for the retryable failure.
- The parent's pending card showed only "running".
- The parent model got a failure text with no duration or event count, so it respawned the identical call.

Findings from the code (base `7e12f4f05`):

- **Retry policy.** `retry_policy(kind)` in `phoenix-state-machine/src/transition.rs` decides retries from `ErrorKind` alone. `Event::LlmError` carries no timing. The attempt's `LlmAttemptMetrics` (`total_duration_ms`, `stream.provider_event_count`) are finalized in the executor request task, then go only to `llm_request_metrics`.
- **Why there was no log line.** The only failure log is `tracing::error!("LLM streaming request failed")` in `phoenix-llm` `LoggingService`. `DEFAULT_LOG_FILTER` (`phoenix-ide/src/logging.rs`) enables only `phoenix_ide`, so every `phoenix_llm` log is dropped. `prod.log` has zero such lines.
- **Sub-agent failure text.** The child's failure text is `ConvState::Failed.error`. Every route to the parent (live `NotifyParent`, `terminal_sub_agent_outcome` rebuild, `continue_subagent`) and all three renderers print that string. Enriching the string at the reducer therefore reaches every path with no schema, wire, TS or Swift change.
- **Parent view of children.** The parent learns nothing about a child until its terminal result. `PendingSubAgent` is `{agent_id, child_id, task, mode}` inside the persisted `conversations.state` blob. The web pending card (`SubAgentActivityCard`) shows a spinner and "running". iOS shows counts only.

## Decisions

### 1. Silent-stall cap: no automatic retry

**Rule.** A *silent stall* is a failed attempt that meets all three conditions:

- the kind is `ServerError`, `Network` or `TimedOut`;
- `provider_event_count == 0`;
- the attempt's elapsed time is ≥ `SILENT_STALL_THRESHOLD = 120s`.

A silent stall is never automatically retried, on any path. The conversation (or child) goes straight to the terminal error with the same `ErrorKind`, so it stays user-resumable.

**Why 120s.** It is well above normal time to first event, which is seconds, even for slow first tokens. It is below common idle cutoffs at or above 120s, such as the 300s proxy above and Phoenix's own 600s attempt deadline. One constant in `phoenix-core/src/domain/retry_policy.rs`.

**Why no retry rather than one retry:**
- A request that got nothing back for 2+ minutes most likely exceeds an idle limit for that model and effort. Sending the same bytes again most likely stalls again.
- The costs are lopsided. A wrong retry costs another 2–10 minutes; a wrong stop costs one user resume, or the parent choosing a different model.
- It stays stateless. `LlmRequesting` keeps only `attempt`, and no cap has to persist across attempts. A silent stall emits no `ScheduleRetry` or `LlmAttempt`, so the invariant `LlmAttempt.max_attempts = max_attempts_for(reason)` and the 2s/4s waits stay unchanged.
- A one-retry cap would change N part-way through an episode (3 → 2), and would need persisted state to stay consistent.

**Not affected:**
- `RateLimit` and `InvalidResponse`: a 429 has its own semantics, and an invalid response means bytes arrived.
- `ServerOverloaded`: has its own policy.
- Auth, `credential_rejected` (#1446) and the connectivity probe (`ConnectivityUnavailable`): these reclassify before the reducer.
- Continuation requests: they use the non-streaming `complete()`, where the event count is always 0 and says nothing. They get no observation, so the rule cannot fire there.
- Mixed-transient errors during an overload incident: these are already bounded by the 120s absolute overload deadline. The rule is still applied there through the same helper, so the invariant does not depend on two constants happening to agree.

**Mechanism:**
- **New types** in `phoenix-core`:
  - `LlmAttemptTiming { elapsed_ms: u64, provider_event_count: u32 }`
  - `LlmFailureObservation { attempt: LlmAttemptTiming, episode: LlmAttemptTiming }`, with `is_silent_stall()`.
  - `episode` covers attempt 1's dispatch to this failure, backoff included, with events summed across attempts.
- **Event field.** `Event::LlmError` and `CoreEvent::LlmError` gain `observation: Option<LlmFailureObservation>`. These events are in-memory only. Existing literals get `None`.
- **Executor side:**
  - Takes the finalized metrics from `active_llm_attempt` before dropping it in `process_generation_tagged_llm_outcome`.
  - Keeps an in-memory episode accumulator, reset when an attempt-1 request is dispatched.
  - Builds the observation only for streaming transports (`HttpSse`, `Websocket`).
  - Passes it to `llm_outcome_to_event` as an argument, so the `LlmOutcome` variants stay unchanged.
- **Reducer side.** `retry_policy(kind, observation)` becomes the single decision point. All six call sites must agree: core retry, core exhausted, the two continuation sites, the sub-agent exhausted guard, and mixed-transient.

### 2. Failure text

One formatter in the reducer, used by the core `Error` arm and the sub-agent `Failed` arm:

- **Exhausted:** `Failed after 3 attempts (15m 04s elapsed, 0 provider events): Server error 503: …`
- **Silent stall:** `Failed after 1 attempt (5m 01s elapsed, 0 provider events): Server error 503: … Automatic retry skipped: the last attempt received no provider events for 5m 01s, so an identical request is likely to stall again.`
  - The trailing sentence follows the existing "Automatic overload retry attempts exhausted." pattern.
- **No observation:** today's text, unchanged.

The telemetry goes into the string, not a typed field. A typed field on `SubAgentOutcome::Failure` would also have to go on `ConvState::Failed` and `SubAgentState::Failed`, or the rebuild path from `terminal_sub_agent_outcome` drops it. Nothing needs it as structured data. This choice keeps the `ErrorKind`, wire, TS and Swift shapes unchanged.

The implementer confirms which reducer arm produces the bare `Failed: Server error …` reported above, and routes every arm that terminates an automatic retry through the formatter.

### 3. WARN log

One `tracing::warn!("Retryable LLM attempt failed")` in the executor request task for every auto-retryable failure, in both the streaming and continuation tasks. It uses target `phoenix_ide::runtime::executor`, which the default filter already keeps. All values are already local there.

Fields:
- `conversation_id`, `model`, `access_plan`, `attempt`, `error_kind`
- `elapsed_ms`, `provider_event_count`
- `silent_stall`
- `error`, truncated to 500 characters on a char boundary

Whether a retry is actually scheduled stays the reducer's decision. `silent_stall=true` records why one wasn't.

I am **not** changing `DEFAULT_LOG_FILTER` here. The filter drops all logs from every extracted crate (`phoenix_llm`, `phoenix_db`, …), and fixing that needs a per-crate volume review. I'll file it as a follow-up task.

### 4. Live child activity on the parent

Nothing volatile goes into `PendingSubAgent` or the parent's persisted state. Its wire shape is unchanged, and old rows still decode.

**New ephemeral SSE event on the parent's stream**, `SubAgentActivity`, ts-rs exported:

```
{ sequence_id, agent_id, child_id,
  state: <child public_conversation_state, opaque like StateChange.state>,
  state_updated_at,
  retry: Option<{ attempt, max_attempts, reason: LlmAttemptReason, retry_at }> }
```

**Producer: the child executor.**
- `retry` is set from `ScheduleRetry`, with `retry_at = now + backing_off_ms`. It is cleared once the child leaves the request and retry states.
- On each `NotifyStateChange`, the child writes its activity to a `watch` on its own `ConversationHandle`. If it has a parent address, it also asks the `RuntimeManager` to broadcast the activity on the live parent's stream. This is a new non-reducer method next to `dispatch`.
- `ScheduleRetry` is always followed by `notify_state_change`, so the retry data arrives in the same update.

**Init snapshot.**
- The parent's `Init` gains `sub_agent_activity: Vec<SubAgentActivity>`.
- It is read from the watches of the children listed as pending in the parent's current state. That watch is the one source for both paths, so there is no parent-side cache to clear.
- Without this, a backoff with no other events could be lost when the replay ring overflows.
- The new event goes on the `sse_wire.allium` replay-ring whitelist and is allowed for `SharedTranscript`.

**Web** (the pending `SubAgentActivityCard`): a status line on the existing ticking clock.
- `retry 2/3 server error in 3s` before `retry_at`.
- `attempt 2/3 (server error) · 4m 10s` after it.
- Otherwise the child's compact phase plus time since `state_updated_at`, e.g. `thinking · 42s` or `running bash · 12s`.
- Reuses `getCompactStateDescription` and the shared retry `reason_text`.
- The parent's StateBar keeps showing only the parent's own retry context.

**iOS:**
- `SSE.swift` decodes `sub_agent_activity` and the optional Init field. Older builds ignore the unknown event and key.
- `StateDetail` shows one status line per pending child.

## Spec / ADR updates

- **`specs/llm-retry-visibility/`:**
  - New REQ-LRV-009, silent-stall cap: threshold, kinds, no retry, failure-text suffix.
  - New REQ-LRV-010, retryable-failure WARN log.
  - REQ-LRV-004 amended: `LlmAttempt` stays on the child's stream, but the parent gets a per-child activity projection, and its StateBar stays its own. Out-of-scope section narrowed to match.
  - Allium rule `SilentStallSkipsAutomaticRetry`, plus an invariant that no `ScheduleRetry` follows a silent stall.
  - `executive.md`.
- **`specs/bedrock/requirements.md` REQ-BED-006:** add the silent-stall exception to "3 total attempts".
- **`specs/subagents/`:**
  - REQ-SA-004 clause: the failure text carries attempts, elapsed time and event count when known.
  - New REQ-SA-013, live pending-child activity.
  - `subagents.allium` where the pending-child surface is modelled; `executive.md`.
- **`specs/sse_wire/sse_wire.allium`:** the new event and the Init field.
- **ADR 368:** why no-retry over one retry, why 120s, why streaming-only, why string telemetry over a typed field, why a child-owned watch plus push. Index it in `specs/adrs/README.md`.

## Tests

- **Reducer unit tests:**
  - Silent stall for each of `ServerError`/`Network`/`TimedOut` → terminal with no `ScheduleRetry`.
  - Boundary: 119_999 ms retries; 120_000 ms does not.
  - `provider_event_count = 1` retries.
  - `observation: None` gives today's behaviour.
  - `RateLimit`, `InvalidResponse` and `ServerOverloaded` are unaffected.
  - The sub-agent arm emits `NotifyParent` with the enriched text.
  - Continuation path is unaffected.
  - Mixed-transient overload path.
  - 2s/4s waits and `max_attempts = 3` are unchanged for fast failures.
- **Proptest:** a silent-stall `LlmError` never yields `ScheduleRetry`.
- **Formatter tests:** duration text (`42s`, `15m 04s`, `1h 02m`), singular/plural, exact strings.
- **Executor tests:**
  - Observation is built from the finalized metrics, and the episode sums across retries.
  - Non-streaming transport gives `None`.
  - The WARN fields are present, using the existing log-capture pattern if there is one; otherwise the truncation helper is tested directly.
- **SSE:**
  - Wire parity and serialization tests for `SubAgentActivity`.
  - Init snapshot built from pending children.
  - Activity is cleared when the retry ends.
  - `./dev.py codegen` output committed.
- **UI:** Vitest for the atom reducer (event plus Init) and the card status line, covering backoff, in-flight retry and normal phase.
- **iOS:** decode tests for the event and the Init field; `StateDetail` test.
- **Full check:** `./dev.py check`.

## Delivery

- Branch from `origin/main` `7e12f4f05` with logical commits:
  1. retry cap, observation and failure text;
  2. WARN log;
  3. child activity (server, web, iOS);
  4. specs and ADR.
- Run `./dev.py check`, push, and open a PR against `scottopell/phoenix-ide`.
- Get hosted CI green on the final head SHA.
- Get independent adversarial and Codex reviews to 0 actionable findings and 0 unresolved threads.
- No merge, deploy or release.
- Follow-up tasks to file:
  - the default log filter dropping logs from extracted crates;
  - the three duplicated sub-agent summary renderers, which already disagree on line order, print `Failed: Failed after …`, and print `agent_id` for both `Child` and `Run`.
