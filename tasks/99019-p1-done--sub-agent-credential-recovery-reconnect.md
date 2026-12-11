# Sub-agent credential recovery: keep the child alive and resume its pending request

## Problem

When a sub-agent's LLM request hits a credential that is being refreshed
(`LlmError { kind: Auth, recovery_in_progress: true }`, set by
`LlmAuth::resolve` / `unretried_rejection` in `phoenix-llm`), the sub-agent
state machine treats it like any non-retryable error. `retry_policy(Auth)` is
`None`, so `transition_sub_agent` moves the child to `Failed { Auth }` and
notifies the parent. The parent sees a failure and tends to respawn the child,
losing its context. Foreground conversations do not have this problem: they
enter `ConvState::AwaitingRecovery`, the executor waits on
`CredentialHelper::wait_for_settlement`, and `CredentialBecameAvailable`
re-issues the request.

## Scope

Make a sub-agent do what the foreground does, plus a bound the foreground does
not need.

1. **State machine (`phoenix-state-machine`, `phoenix-core`).** Let
   `SubAgentState` carry `AwaitingRecovery` (reuse `ConvState::AwaitingRecovery`
   / `RecoveryKind::Credential` / `RecoveryResumeTarget::ConversationTurn`;
   no new `ConvState` variant, so persistence, wire kind `awaiting_recovery`
   and TS `ConvStateKind` already exist). New sub-agent transitions:
   - `LlmRequesting` + `LlmError { Auth, recovery_in_progress: true }` ->
     `AwaitingRecovery`.
   - `CredentialBecameAvailable` -> `LlmRequesting`, effect `RequestLlm`
     only. The conversation history is unchanged, so no tool is re-run and no
     checkpoint is rewritten.
   - `CredentialHelperFailed` (helper settled without a credential) ->
     `Failed` via the same `credential_failure_kind` the foreground uses
     (`Auth`, or `ConnectivityUnavailable` when the plan probe is unreachable).
     The message is the generic "Authentication failed" text. It **never**
     asks the user to sign in: a helper failure is not a sign-in request.
   - `LlmError { Auth }` where the credential source **explicitly** reports
     that human sign-in is required -> immediate `Failed { Auth }` with the
     sign-in message. The child never enters `AwaitingRecovery` and no wait
     starts.
   - Reconnect bound elapsed -> `Failed` with `ErrorKind::TimedOut` and a
     message naming the bound (**timeout**), reported to the parent as a
     `Failure`, not as `SubAgentOutcome::TimedOut` (that one means the
     sub-agent's own REQ-SA-006 deadline).
   - `UserCancel` (parent cancel, or the REQ-SA-006 deadline with
     `CancelCause::Timeout`) -> the existing `Failed { Cancelled }` /
     `TimedOut` outcomes (**cancellation**).
   `LlmError { Auth, recovery_in_progress: false }` without the explicit
   sign-in signal stays an immediate `Failed { Auth }` with the generic text.
   **Sign-in signal.** Add a typed `CredentialSource::sign_in_required()`
   (default `false`) and carry it on the error as a typed field/cause (not by
   matching hint text). `LlmAuth::resolve` sets it from the source.
   `CredentialHelper` has no sign-in contract and keeps the default `false`,
   so helper-backed children never get sign-in wording. Sources that already
   know sign-in is needed set it from their typed state: the Codex credential
   does so from the `CodexAuthError` variants that already say "sign in with
   Codex from Phoenix". Foreground transitions and messages do not change,
   so the new field must be ignored by the foreground reducer. Do not invent a
   helper exit-code or output protocol and do not change real auth.
2. **Executor (`phoenix-ide/src/runtime/executor.rs`).** The select loop
   already waits on helper settlement when `awaiting_recovery`. Enable it for
   sub-agent runtimes and arm `self.deadline` on entering the state for a
   sub-agent. Derive it from the persisted `state_updated_at` so a restart does
   not extend the bound. `handle_deadline_expiry` gets a sub-agent
   `AwaitingRecovery { ConversationTurn }` arm that feeds the timeout event.
   Use the helper already wired by `runtime.rs` for the child's access plan
   (`credential_helper_for_plan`), so connection selection is unchanged.
   Do not retry inline: the streaming request is re-issued only through
   `RequestLlm` from the state machine (ADR-367).
3. **Activity.** `SubAgentActivity` already carries the child's
   `ConvStateKind`, so `awaiting_recovery` reaches the parent's stream through
   `publish_sub_agent_activity`. Add `reconnect: Option<SubAgentReconnect {
   deadline_at }>` next to `retry` so the UI can show a bounded "reconnecting"
   state. This is a wire change: update `wire.rs`, run `./dev.py codegen`, and
   update the valibot schema in `ui/src/sseSchemas.ts` and any renderer that
   switches on `state`.
4. **Bound.** One named constant for the sub-agent reconnect bound, with a
   `with_...` override on the runtime for tests. Pick a value no larger than the
   helper's own run deadline (`HELPER_RUN_DEADLINE`). Record the value and
   reason in the ADR.
5. **Specs and ADR.** Update `specs/subagents/requirements.md` and
   `subagents.allium`, plus the sub-agent part of REQ-BED-030 /
   `specs/credential-helper`, as timeless statements. Add a new ADR in
   `specs/adrs/` for the decision, the rejected alternatives, and the bound.
   Update `executive.md` for the touched specs. Follow `specs/AUTHORING.md`.

## Alternatives rejected

- **Intercept in the executor and keep `LlmRequesting`.** Smaller diff, but the
  waiting state would be invisible to persistence, restart recovery and the
  state machine's proptests. That is a second representation of "waiting for a
  credential".
- **New `ConvState` variant for sub-agents.** Adds about 20 exhaustive-match
  sites and a wire kind for no new meaning.
- **Retry the HTTP request inline in `phoenix-llm`.** Duplicates streamed
  tokens (ADR-367).

## Non-goals and invariants

- Foreground `AwaitingRecovery` behaviour, `RecoveryResumeTarget` handling and
  overload-retry interplay are unchanged. Run the existing foreground
  credential tests unmodified.
- No change to real auth, the helper, Codex login or credential storage.
- No tool replay: assert in tests that the child's message count and tool
  executions are identical before and after recovery.
- No respawn: the child conversation id, sub-agent run id and executor task
  are the same before and after.
- Retry safety: only the `ConversationTurn` request is re-issued, once per
  settlement. A second `LlmError` in the same state does not stack a second
  wait or timer.

## Tests (deterministic, fake helper only)

Use `CredentialHelper::new("<sh script>", ttl)` with a controlled script,
as the `executor.rs` credential tests do. No network. Use tokio paused time
or an injected short bound for the timeout case.

State machine (`transition.rs`, plus `proptests.rs` cover for the new state):
- Auth+recovering -> `AwaitingRecovery`; Auth not recovering -> `Failed`.
- `CredentialBecameAvailable` -> `LlmRequesting` + `RequestLlm` and no tool
  or history-persistence effects.
- Helper settled failed -> `Failed` with the generic text, which does not
  contain the sign-in wording; explicit sign-in signal -> immediate `Failed
  { Auth }` with the sign-in text, and no `AwaitingRecovery`; bound ->
  `Failed { TimedOut }`; cancel -> `Failed { Cancelled }`; REQ-SA-006 cancel ->
  `TimedOut` outcome.
- Foreground reducer output is identical with and without the new signal.

Executor (sub-agent runtime, fake helper):
1. **Recovery:** a helper that settles `Valid` after a gate resumes the same
   child, which completes. Assert the same run id and conversation id, exactly
   one extra `RequestLlm`, zero extra tool executions, an activity update with
   `awaiting_recovery` and a deadline, then the cleared activity.
2. **Timeout:** a helper that stays `Running` past the bound fails the child
   with `TimedOut` and a bound message. The parent outcome is a `Failure`.
3. **Cancellation:** a parent cancel during recovery ends the child
   `Cancelled`. A later helper settlement does not resurrect the child.
4. **Generic helper failure (not sign-in):** a helper that exits non-zero
   during recovery fails the child with `Auth`. The text is the generic
   authentication failure, distinct from the timeout text, and asserted to
   contain no sign-in prompt.
5. **Explicit sign-in required:** a fake `CredentialSource` whose
   `sign_in_required()` is `true` fails the child immediately with `Auth` and
   the sign-in text. No wait, no deadline armed, no helper run started, and
   the activity never shows `awaiting_recovery`. This is a separate test from
   case 4, and each asserts the other's text is absent.
6. **Foreground parity:** the existing foreground credential tests pass
   unchanged.

## Process

Read the `phoenix-development` and `phoenix-adversarial-review` skills first.

1. **Kache preflight before any expensive build.** `./dev.py doctor` reports
   `selected=kache`. `./dev.py` sets `RUSTC_WRAPPER` itself for its own Cargo
   subprocesses, with a private local-only config (ADR-225/289). Raw `cargo`
   has no wrapper, by design. Run `./dev.py check` and other `./dev.py`
   commands, not raw `cargo build`, for anything slow. If a run prints a kache
   fallback warning ("kache unavailable", "compiler caches unavailable"), stop
   and report it instead of continuing uncached.
2. Create a branch from `origin/main` (the worktree is on detached HEAD).
3. Implement and commit in logical splits: state machine; executor;
   wire/UI; specs/ADR.
4. `./dev.py check`, including the codegen-stale guard. Run
   `phoenix-adversarial-review` against the exact HEAD and fix findings.
5. Push the branch and open a PR with `prs-for-busy-folks`. Wait for CI to be
   green. **Do not merge or deploy.**

## Done when

- The five fake-source regressions (recovery, timeout, cancellation,
  generic helper failure, explicit sign-in required) plus the state-machine
  tests pass.
- `./dev.py check` and CI are green, and the PR is open and unmerged.
- The PR states the chosen bound, the wire change, and the review outcome.
