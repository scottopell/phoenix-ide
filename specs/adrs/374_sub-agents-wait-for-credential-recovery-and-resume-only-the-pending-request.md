# ADR-374: Sub-agents wait for credential recovery and resume only the pending request

- **Status:** Accepted
- **Date:** 2026-12-10
- **Affects:** REQ-SA-013, REQ-SA-014, REQ-BED-006, REQ-CREDHELPER-011; Allium `SubAgentAuthErrorWithActiveRecovery`, `SubAgentCredentialRecoverySucceeded`, `SubAgentCredentialRecoveryFailed`, `SubAgentCredentialRecoveryExpires`, `SubAgentCancelledDuringCredentialRecovery`, `SubAgentLlmError` (bedrock)

## Context

A foreground conversation whose request meets a recovering credential enters
`AwaitingRecovery`, waits for the credential helper to settle and re-issues the
request. A sub-agent has no such state: `retry_policy(Auth)` is empty, so its
reducer fails the child with an authentication error and notifies the parent.
The parent then respawns the child, which loses its context, or reports the
failure. A credential refresh is normally a short interruption, so the child
dies for a condition that clears by itself.

Forces:

- A streaming request cannot be retried inline without duplicating streamed
  tokens (ADR-367); only the reducer may re-issue it.
- Recovery must never replay a tool call.
- A child has no Retry button and no sign-in surface of its own. A wait with no
  end would hold its parent.
- A helper that exits non-zero says nothing about why. Only a source that knows
  its own state can say a human must sign in.
- `ConvState::AwaitingRecovery` is persisted, on the wire as `awaiting_recovery`
  and rendered by the UI, so a sub-agent that reuses it needs no new wire kind.

## Options considered

1. **Intercept in the executor and keep `LlmRequesting`.** Smallest diff. The
   wait would be invisible to persistence, the reducer and its tests, and
   "waiting for a credential" would exist in two places.
2. **A new `ConvState` variant for sub-agents.** Explicit, but it adds a wire
   kind and about 20 exhaustive-match sites for a meaning `AwaitingRecovery`
   already has.
3. **A sub-agent-only `SubAgentState::AwaitingRecovery`, mapped to the existing
   `ConvState::AwaitingRecovery`.** The child variant fixes the recovery kind to
   credential and the resume target to its own turn, so it cannot represent a
   parent resume target. Conversion from `ConvState` rejects any other target.
4. **Retry the request inline in `phoenix-llm`.** Rejected by ADR-367.

For the sign-in prompt: infer it from hint text (fragile and a helper failure
would trip it), treat every helper failure as sign-in required (misdirects the
user on a network or helper bug), or carry an explicit typed signal from the
source. The third is chosen.

## Decision

Option 3. A sub-agent whose request fails with an auth error that is marked as
recovering moves to `AwaitingRecovery`. The runtime reuses the foreground
settlement path:

- A usable credential re-issues `RequestLlm` for the same history at attempt 1.
- A settled helper without a credential fails the child with the kind
  `credential_failure_kind` gives the foreground (authentication, or
  connectivity when the plan's probe is unreachable). The text is generic and
  does not mention signing in.
- A wait of `SUB_AGENT_CREDENTIAL_RECOVERY_BOUND` (10 minutes) fails the child
  as timed out. The bound is shorter than the helper's 15-minute run deadline
  so the child reports its own bound first. It is armed from the persisted
  `state_updated_at`. The parent sees a failure, not the REQ-SA-006 timed-out
  outcome, and the helper's run is left alone.
- Parent cancellation and the REQ-SA-006 deadline end the child as they do in
  any other state. A later settlement is absorbed by the terminal state.

`CredentialSource::sign_in_required` is a typed signal with default `false`.
`LlmAuth::resolve` turns it into an auth error that is not marked recovering,
so the child fails at once with the sign-in text and never waits. The credential
helper keeps the default. The ChatGPT credential reports it for the failures
whose own hint already says to sign in, from typed state instead of text.

The child's activity gains `reconnect: {deadline_at}` while it waits, so the
parent's card shows a bounded countdown. A restart resets a child's interrupted
wait like any other transient state; the wait is not resumed.

## Consequences

- A child survives a credential refresh with its history and run identity, and
  no tool runs twice.
- The parent distinguishes four outcomes: recovered (no event), helper failure,
  timeout, and cancellation, plus an immediate sign-in failure.
- `SubAgentActivity` on the wire has a new required nullable field, so
  generated TypeScript and the valibot schema change together.
- Only sources that report `sign_in_required` can produce the sign-in message.
  A helper-backed child never does; if a helper later gains an explicit sign-in
  contract it can opt in without changing the reducer.
- The 10-minute bound is a judgment: long enough for an interactive sign-in, short
  enough to release a parent. It is a constant, not a setting.
