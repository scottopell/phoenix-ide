# Working-Phase Visibility — Executive Summary

## Requirements Summary

A reliable conversation UI must always answer "what is the agent doing right
now?" with specificity. Today the StateBar conflates every working phase
(`llm_requesting`, `tool_executing`, `awaiting_sub_agents`, ...) into a
generic spinner with a phase-name label; only `tool_executing` has an
elapsed-time counter, and connection-state messaging masks agent state
entirely during reconnects. This spec adds:

- A **server-authoritative state-entry timestamp** — the existing
  `Conversation.state_updated_at: DateTime<Utc>` (already bumped on every
  transition, `db.rs:676`) is added to the `StateChange` wire event and
  already exposed on `Init.conversation` via `#[serde(flatten)]`, so
  elapsed times survive reconnect, page reload, and multi-tab observation
  with no new field on the conversation row.
- **Inline elapsed-time indicators on in-flight artifacts** (tool widgets;
  a placeholder assistant bubble during `llm_requesting`), so the activity
  signal is at the point of expectation rather than only in a header.
- A **StateBar derivation rule**: one base reason from the phase + optional
  retry-modifier from `specs/llm-retry-visibility/`, with exactly one live
  timer on screen at a time. The collapsed compact row uses labels of up to
  14 characters. The expanded runtime section shows the full reason, retries
  and frozen activity during reconnect.
- A **heartbeat watchdog**: if no SSE event of any kind (including
  server-typed `ping` events) arrives for 35 seconds during a working phase,
  surface `"no signal from server for Ns"` so wedged-server hangs become
  visible.
- **Connection-state does not mask agent state**: during reconnect, display
  both the connection chip AND the last-known agent activity with elapsed
  frozen at disconnect (`reconnecting (2) — last: awaiting LLM response 12s`).
- A **first-byte sub-phase split**: `llm_requesting` displays as
  `awaiting LLM response Ns` until the first token arrives, then transitions to
  `streaming` (no counter, since the stream itself is the progress signal).

## Technical Summary

Wire format changes are additive:

- `SseWireEvent::StateChange` gains `state_updated_at: DateTime<Utc>`,
  serialised as RFC3339 on the wire — the same shape as the existing
  Init carrier so both arrive in the same form. Client converts to ms
  once at the SSE-handler boundary.
- No new field on `Init.conversation`: the existing flattened
  `Conversation.state_updated_at` is already at the top level of the
  Init payload.
- New `SseWireEvent::LlmFirstByte { request_id, sequence_id }` emitted from
  the forwarder task in `executor.rs`, exactly once per LLM
  request, immediately before the first `Token` event for that request.
- The assistant message's `display_data` gains a typed
  `tool_starts: BTreeMap<String, i64>` map (keyed by `tool_use_id`,
  unix-ms values), populated by `dispatch_tool_execution` and propagated
  via `MessageUpdated` — message-level rather than tool-use-block-level
  because `ContentBlock::ToolUse` is `{id, name, input}` with no
  display_data field and is persisted/cross-provider (a typed field
  there would require schema migration for a UI-side value). Mirrors the
  duration_ms-on-tool-result-display_data convention; no new wire
  variant.
- SSE keep-alive switches from a comment line to a typed `event: ping`
  payload (small change in `api/sse.rs:69-73` and `handlers.rs:3355-3359`)
  so the client `EventSource` observes it for the watchdog. Forward-
  compatible: legacy clients that don't listen for `ping` ignore it.

Client-side, a shared `useElapsedSeconds(startedAt)` hook (extracted
from the existing `toolElapsedSeconds` pattern in `StateBar.tsx`)
feeds both the StateBar and the inline indicators. The conversation atom gains
`phaseEnteredAt`, `toolStartedAt` (per tool-use-id), and `lastSseEventAt`
fields. The StateBar's display string is derived from a single function
that takes `(connectionState, convState, phaseEnteredAt, lastKnownActivity,
retryContext, degradedSignal, hasFirstByte)`.

No database schema changes. All persistence concerns for retry context live
in the sibling spec `specs/llm-retry-visibility/`.

## Status Summary

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-WPV-001:** Server-authoritative state-entry timestamp | ✅ Complete | `StateChange` carries `state_updated_at` from the runtime's server-authoritative phase timestamp; generated TS and SSE parity coverage are present. |
| **REQ-WPV-002:** Inline elapsed-time on in-flight artifacts | ✅ Complete | Tool widgets read `display_data.tool_starts[tool_use_id]` and render live in-flight elapsed time; the LLM pre-first-byte affordance is surfaced in the StateBar. |
| **REQ-WPV-003:** StateBar derivation rule | ✅ Complete | `StateBar.tsx` composes one phase-derived base reason with the retry modifier from `turnRetryContext` and degraded-signal precedence. |
| **REQ-WPV-004:** Heartbeat watchdog | ✅ Complete | Server keep-alive is a typed `ping` event; `useConnection.ts` observes it and `StateBar.tsx` surfaces `no signal from server` after the 35s watchdog threshold. |
| **REQ-WPV-005:** Connection state does not mask agent state | ✅ Complete | Reconnecting/offline display preserves the last-known working activity with frozen elapsed text alongside the connection state. |
| **REQ-WPV-006:** REMOVED | — | Originally specified a pending assistant placeholder bubble. Removed: text duplicated the StateBar (a fixed-position chrome element always visible). See requirements.md REQ-WPV-006 note |
| **REQ-WPV-007:** First-byte sub-phase distinction | ✅ Complete | Runtime emits `LlmFirstByte`; client reducer records first-byte state and the StateBar changes from awaiting-LLM elapsed text to `streaming`. |
| **REQ-WPV-008:** Display continuity across reload | ✅ Complete | Init/StateChange phase timestamps, replayed `LlmAttempt`, typed pings, and StateBar tests cover reload/reconnect continuity for working indicators. |

**Progress:** 7 of 7 active requirements implemented. REQ-WPV-006 was
removed before implementation. Task 58001 is complete; implementation
evidence lives in `runtime/executor.rs`, `api/{wire,sse,handlers}.rs`,
`ui/src/hooks/useConnection.ts`, `ui/src/conversation/atom.ts`,
`ui/src/components/{StateBar,MessageComponents}.tsx`, and generated SSE types.

## Cross-Spec Dependencies

- **`specs/llm-retry-visibility/`** — sibling spec. Owns the canonical
  `value RetryContext` and the `entity TurnRetryContext` (keyed by
  `conversation_id`). This spec imports it via `use
  "../llm-retry-visibility/llm-retry-visibility.allium" as llm_retry`
  and references `llm_retry/TurnRetryContext{conversation_id:
  view.conversation_id}` in the helpers backing REQ-WPV-003's retry-
  modifier composition. The producer-side `LlmAttempt` SSE event and
  its replay-ring eligibility are also owned there.

- **`specs/sse_wire/`** — wire-format authority; new variants (`LlmFirstByte`,
  `state_updated_at` on `StateChange`) and the keep-alive typed-event switch are
  changes that the sse_wire invariants must continue to hold (replay ring
  semantics, sequence_id monotonicity, etc.). The `parity_*` tests in
  `api/sse.rs` enforce byte-for-byte parity.

- **`specs/connection_machine/`** — owns `connectionState` transitions.
  REQ-WPV-005 reads `connectionState` but does not modify it. The Allium
  spec imports `connection_machine.allium`.

## Behavioural Specification

The corresponding Allium spec is
`specs/working-phase-visibility/working-phase-visibility.allium`. It models:

- `WorkingPhase` enum (the subset of conversation phases that are
  "working"), and the implicit `IdlePhase` complement.
- `DisplayedActivity` entity: the composition of `(phase, connection_state,
  retry_context, degraded_signal, first_byte_received)` into a single
  rendered text + dot-class. Transitions track the StateBar's derivation
  rules.
- `LastKnownActivity` value: captured on the `connected → reconnecting`
  edge, frozen until the next `Init` lands; carries phase, base reason
  text, and the elapsed value at the moment of disconnect.
- `HeartbeatWatchdog` state: `fresh → stale` after
  `HEARTBEAT_WATCHDOG_SECONDS` without an SSE event; transitions back to
  `fresh` on any event. Invariant: `stale` is reachable only from
  `connected` (a reconnecting/offline socket already conveys the same
  information).
- Invariants: exactly one live timer in the StateBar at a time; the
  inline per-tool timer is independent and may coexist;
  `LastKnownActivity` is set iff `connectionState != connected` and we
  transitioned from a working phase.
- Surface `ConversationActivityFeed` facing the UI, exposing the derived
  `DisplayedActivity` (and the per-artifact elapsed values) without
  exposing the underlying composition machinery.

The deferred entry `MultipleParallelToolsInOneAssistantMessage` documents
the assumption that tool execution is sequential within a turn. If parallel
dispatch arrives, the per-tool `started_at` carrier (REQ-WPV-002) already
supports it; only the StateBar's tool-name rendering needs revisiting.

Open questions: none. Decisions resolved during the elicitation session
dated 2026-05-25 — see the `Open questions` block at the bottom of
`working-phase-visibility.allium` for the full list.
