# LLM Retry Visibility — Executive Summary

## Current Reality

Phoenix exposes retry scheduling through the typed, replay-eligible `LlmAttempt` SSE event. The event carries `attempt`, `max_attempts`, `reason`, `backing_off_ms`, and optional `resets_at`; clients maintain per-conversation retry context and clear it at turn completion or terminal failure.

Two bounded policies feed that event:

- Generic transient failures (`RateLimit`, `ServerError`, `Network`, `TimedOut`) retain 3 total attempts with nominal 2-second and 4-second waits.
- A silent stall is never retried: a `ServerError`, `Network` or `TimedOut` attempt on a streaming transport with zero provider events for at least 120 seconds (`SILENT_STALL_THRESHOLD`). The request ends in `Error` (or `Failed` for a sub-agent) with the same user-resumable kind, and no `ScheduleRetry` or `LlmAttempt` is emitted. The same check applies to a generic transient failure inside an overload retry. Provider events count across every stream the attempt used, including ones a reconnect or transport fallback replaced. Continuation-summary requests are never judged for a silent stall: the reducer's continuation retry arms receive no observation.
- Selected-model capacity uses `ServerOverloaded`, 5 total attempts, nominal 4/8/16/32-second waits with deterministic ±25% jitter, and an absolute 120-second window. A valid `Retry-After` of at most 30 seconds is a floor; a larger hint stops automatic retry visibly.

The overload retry state is durable. Its logical target, target attempt, waiting `retry_at`, first-overload time, deadline, and waiting/in-flight phase survive process restart. Startup rearms a future wait once, dispatches a due or in-flight target once, or expires the operation without dispatch when its original deadline has elapsed.

The StateBar renders `server overloaded`, the target attempt and maximum, and a live remaining-backoff countdown. Restart and reconnect reconstruct the same visible retry from persisted state and the rebroadcast remaining wait. Exhaustion clears the countdown and settles an ordinary request as `Error` or a continuation-summary request as `RecoverableContinuationFailure`.

Cancellation and Close retire retry-timer and provider-admission authority; stale timeout or provider outcomes cannot recreate retry visibility. Automatic continuation opening consumes the request's single overload loop rather than creating another loop.

When automatic retry ends for a generic transient kind and the executor observed the attempt, the error text carries the episode telemetry: `Failed after 3 attempts (15m 04s elapsed, 7 provider events): …`. A silent stall adds ` Automatic retry skipped: the last attempt received no provider events for 5m 01s, so an identical request is likely to stall again.` Without an observation the text stays `Failed after N attempts: …`. Sub-agent summaries print that text without a second `Failed:` prefix.

Every provider error of a kind with an automatic retry policy logs at most one WARN per failed attempt, `Retryable LLM attempt failed`, under `phoenix_ide::runtime::executor`, with `conversation_id`, `model`, `access_plan`, `attempt`, `error_kind`, `elapsed_ms`, `provider_event_count`, `silent_stall` and the error bounded to 500 bytes; `silent_stall` is always false for a continuation summary. An attempt whose timeout races a user cancellation may log none. Logs from extracted crates such as `phoenix_llm` are still dropped by `DEFAULT_LOG_FILTER`; that filter is unchanged.

Assistant messages retain `display_data.retry_count` for the post-turn `(retried Nx)` badge. `LlmAttempt` stays on its own conversation's stream, and a parent's StateBar shows only the parent's retry context. A pending child's retry and phase reach the parent as the per-child `sub_agent_activity` event, rendered on that child's pending card (REQ-SA-013).

## Status

| Requirement | Status | Current evidence |
| --- | --- | --- |
| REQ-LRV-001 Retry context wire event | Complete | `SseWireEvent::LlmAttempt`, `SseEvent::LlmAttempt`, `Effect::ScheduleRetry` |
| REQ-LRV-002 Retry reason classification | Complete | `LlmAttemptReason` includes generic reasons and `ServerOverloaded`; event carries policy-specific maximum |
| REQ-LRV-003 Working-phase projection | Complete | Per-conversation `TurnRetryContext` drives StateBar retry presentation |
| REQ-LRV-004 Sub-agent locality | Complete | `LlmAttempt` is emitted on the owning conversation broadcaster; the parent receives only `SseWireEvent::SubAgentActivity` (REQ-SA-013), which the atom keeps in `subAgentActivity`, separate from `turnRetryContext` (`atom.test.ts` "never feeds the parent turnRetryContext") |
| REQ-LRV-005 Cancellation and Close retirement | Complete | Retry generation and provider generation invalidate stale outcomes |
| REQ-LRV-006 Persisted retry badge | Complete | Assistant message `display_data.retry_count` |
| REQ-LRV-007 Distinct quota and retry events | Complete | `RateLimitSnapshot` and `LlmAttempt` remain separate wire variants |
| REQ-LRV-008 Overload countdown | Complete | `ServerOverloaded` retry context renders attempt/max and remaining wait |
| REQ-LRV-009 Silent-stall retry cap | Implemented | `LlmAttemptTiming::is_silent_stall`, `ErrorKind::is_silent_stall_failure`, `ErrorKind::auto_retry_policy_after`, `retry_policy(kind, observation)`, `retry_terminal_message`, `format_elapsed_ms`; executor `LlmRetryEpisode` (reset when an attempt-1 request is dispatched; response attempts add their events), `streaming_attempt_timing`, `LlmAttemptCapture::earlier_stream_provider_events`. Tests: `silent_stall_threshold_is_inclusive`, `silent_stall_terminalizes_server_network_and_timeout_without_retry`, `silent_stall_threshold_boundary_and_events_decide_retry`, `silent_stall_observation_does_not_change_other_retry_policies`, `mixed_transient_silent_stall_terminalizes_overload_incident`, `sub_agent_silent_stall_fails_and_notifies_parent_with_enriched_text`, `continuation_errors_keep_generic_retry`, `exhausted_retry_reports_episode_telemetry`, `retry_terminal_message_formats_durations_and_counts`, `prop_silent_stall_never_schedules_retry`, `episode_sums_events_and_spans_backoff_across_attempts`, `events_before_a_transport_fallback_rule_out_a_silent_stall`, `replaced_streams_keep_their_events_counted`, `malformed_response_attempts_keep_their_telemetry`, `non_streaming_transports_yield_no_observation`, `silent_streaming_attempt_metrics_stop_automatic_retry` |
| REQ-LRV-010 Retryable attempt failure logging | Implemented | `RetryableFailureLog`, `warn_retryable_llm_failure` (turn and continuation request tasks; `FailedLlmRequest::ContinuationSummary` always logs `silent_stall=false`), `RETRYABLE_FAILURE_LOG_ERROR_BYTES`. At most one line per failed attempt; an attempt whose timeout races a user cancellation may log none. Tests: `silent_streaming_server_error_is_flagged`, `fast_or_eventful_or_non_streaming_failures_are_not_silent_stalls`, `non_retryable_kinds_are_not_logged`, `long_errors_are_truncated_on_a_char_boundary`. The emitted log line itself is not captured in a test |

## Boundaries

- `specs/llm/` owns error taxonomy and retry policy.
- `specs/sse_wire/` owns event envelopes and replay-ring admission.
- `specs/working-phase-visibility/` consumes retry context for StateBar composition.
- This spec owns the retry event payload, client retry-context lifecycle, countdown semantics, and persisted retry-count badge.
