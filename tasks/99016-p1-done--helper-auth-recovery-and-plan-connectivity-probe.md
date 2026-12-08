# Helper-plan auth auto-recovery and per-plan connectivity probe

Two fixes for helper-backed or VPN-gated access plans (`[access.<name>]`):

1. **Auth auto-recovery.** An expired helper token rejected with 401/403 refreshes once on its own and the turn retries, with no Retry click. A sign-in finished from the error banner resumes the conversation.
2. **Connectivity probe.** An optional per-plan check (`[access.<name>.connectivity_probe]`). When a request to the plan fails at the network level, the check decides whether a prerequisite such as a VPN is down. If it is, the user sees their own remediation text instead of a generic network error. The banner then re-checks and resumes once the plan is reachable again.

Phoenix stays generic. No product or company names in source. Docs and tests use `example.com` hosts and a made-up `vpn-cli`.

## Current behavior (verified at `52c373353`)

- **Streaming turns never self-heal after a 401.** `LlmServiceImpl::complete_streaming` (`crates/phoenix-llm/src/service.rs`) invalidates the helper token (Valid → Idle) and returns a plain auth error.
  - The state machine moves to `Error{auth}`.
  - Only the user's Retry reaches `CredentialHelper::get()`, which starts the helper.
  - Then the existing `AwaitingRecovery` → `CredentialBecameAvailable` → `RequestLlm` path works.
  - Non-streaming `complete()` already reaches `AwaitingRecovery`: its retry calls `resolve()` and the helper's `get()` returns `recovery_in_progress = true`.
- **There is no loop bound today**, because a person drives every rerun. Making refresh automatic needs one. Otherwise a helper that issues tokens the gateway rejects would loop: refresh → 401 → refresh.
- **A stale rejection can wipe a fresh token.** `CredentialHelper::invalidate()` clears any Valid token. So conversation B's late 401 on old token T1 clears token T2, which conversation A's refresh just obtained. Codex already compares the rejected credential (`invalidate_rejected`); the helper does not.
- **A hung helper wedges its plan.** A helper run has no deadline. Every later run joins the hung one, so the plan stays stuck until Phoenix restarts.
- **Helper sign-in from the error banner never resumes.** `<CredentialHelperPanel>` has no completion callback, and `CodexLoginPanel` has none either. Only `CodexResetAction` resumes, via `resumeAfterRedemption`, guarded by `actedRef` and `userActionSeq`.
- **Network errors carry no useful cause.** Every reqwest failure becomes `LlmErrorKind::Network` (`"Connection failed: error sending request for url (…)"`). DNS, refused connection and TLS failures are not told apart.
  - The error gets 3 generic retries over about 6s, then `Error{network, "Failed after 3 attempts: …"}`.
  - A helper that fails because the VPN is down shows up as `Error{auth, "Authentication failed — click Retry to try again"}`.
- **The macOS config editor needs no change.** `macos/…/UserConfigToml.swift` already skips and keeps every `[access.*]` sub-table unchanged.

## Part 1: Bounded automatic refresh after a rejected helper token

### Credential-helper changes (`crates/phoenix-llm/src/credential_helper.rs`)

Each cached token and each running helper records why it was obtained:

- `Ordinary`: an automatic run from `get()` on Idle or Failed, or a user-started run (`run_and_stream`).
- `AfterRejection`: a run started because the provider rejected the previous token.

`CredentialSource` replaces `invalidate_rejected(&str) -> bool` with a typed result. Callers no longer infer meaning from a bool:

```rust
pub enum RejectionRecovery {
    /// Surface the error: nothing can refresh it automatically.
    Terminal,
    /// The cached credential was cleared; resolving again yields a fresh one now (Codex).
    RetryNow,
    /// A refresh is running or a newer credential is cached; wait for settlement, then retry (helper).
    AwaitSettlement,
}
```

- `StaticCredential` returns `Terminal`.
- Codex keeps its current behavior, expressed as `RetryNow` or `Terminal`.
- The helper handles a rejection of token `r` by its current state:

| Helper state | Change | Returns |
|---|---|---|
| Valid, token == r, `Ordinary` | → Running(`AfterRejection`); starts the helper now | `AwaitSettlement` |
| Valid, token == r, `AfterRejection` | → Failed (refreshed token rejected) | `Terminal` (**loop bound**) |
| Valid, token ≠ r (another request already refreshed) | none; the newer token is kept | `AwaitSettlement` |
| Running | none; joins the run | `AwaitSettlement` |
| Idle (expired or cleared by hand) | → Running(`AfterRejection`) | `AwaitSettlement` |
| Failed | none | `Terminal` |

The plain `invalidate()` behind `/api/credential-helper/invalidate` stays as it is.

**Loop bound.** A token obtained after a rejection is never refreshed automatically when it is rejected too. Each user action (Retry, a sent message, or a helper run from a panel) therefore costs at most two helper runs and two provider requests before an `Error{auth}` that names the cause: "the credential helper's refreshed credential was also rejected (HTTP 401)".

**Run deadline.** Each helper run is limited to 15 minutes, so interactive logins fit. On timeout Phoenix kills the helper (`kill_on_drop`) and the helper goes to Failed with stderr `credential helper did not finish within 15 minutes`. Before this, a hung helper blocked its plan until restart. Tests shorten the deadline through a `#[cfg(test)]` constructor.

### Service changes (`service.rs`)

- **`complete_streaming`:** on a rejected auth error, `AwaitSettlement` returns the original auth error with `recovery_in_progress = true` and the message `Provider rejected the cached credential; refreshing it with the credential helper`.
  - Phoenix does not retry the stream inline, so `chunk_tx` can never get duplicate tokens.
  - `Terminal` returns the error unchanged.
- **`complete`:** keeps its inline retry for `RetryNow` (Codex). For `AwaitSettlement` it returns the same error with recovery in progress.
- **Helper sources only** return `AwaitSettlement`. That keeps the executor's settlement wait, which needs `self.credential_helper`, from ever waiting on a Codex or env plan.

### State machine and executor

- **No new states and no change to the persisted shape.** The existing rules move `LlmRequesting`, `ServerOverloadRetrying` and `AwaitingContinuation` to `AwaitingRecovery` when an auth error arrives with `recovery_in_progress`.
- **When the helper already holds a newer token,** the executor's `wait_for_settlement()` returns at once. Settlement then sees Valid and emits `CredentialBecameAvailable`, which makes a fresh `RequestLlm`. This already avoids the check-then-wait race (the wait is registered before the state is checked).
  - The `AwaitingRecovery` entry rules in Allium require "credential recovery pending" (helper running, or a newer token cached) instead of "helper running".
- **No side-effecting tool call is sent twice.** Recovery only re-sends the LLM request that failed. Tools run only after a complete `LlmResponse`, which a rejected request never produced. This is the same guarantee the generic network retry relies on.
- **Interactive refresh:** the `awaiting_recovery` UI already shows `CredentialHelperPanel` with the helper's instructions (for example a device URL), and Cancel moves to Idle. The run deadline bounds the wait.

## Part 2: Error-banner sign-in resumes the conversation

- `CredentialHelperPanel` gets `onComplete?: () => void`. Each panel instance calls it once, when it receives a `complete` event.
- `CodexLoginPanel` gets `onSignedIn?: () => void`, called from `handleSuccess`. By then the server has already run `reload_codex_credential()`.
- **Wiring in `ErrorBanner`:** `resumeAfterRedemption` is renamed `resumeAfterRecovery`. It is passed to `CodexResetAction.onRedeemed`, to `CredentialHelperPanel.onComplete` and to `CodexLoginPanel.onSignedIn`.
- **Guards (unchanged):**
  - `actedRef`, set by Retry, Dismiss or a plan switch.
  - `userActionSeq`, which changes on any send or dismissal.
  - The banner is keyed by `[conversation.id, pinnedPlan]`, so switching conversation or plan remounts it and drops pending callbacks.
  - Closing or dismissing the sign-in panel never resumes; only success does.
  - The existing test `opens Codex sign-in … waits for an explicit retry or switch` still holds.
- **The banner does not start the helper on its own.** After Part 1, an `auth` error on a helper plan appears only when the helper itself failed or its refreshed token was rejected. Running it again unasked would repeat a failure the user has not acted on, and the panel already retries up to 3 times inside. So recovery is one click: Run sign-in helper → automatic resume.
- **The resume cannot loop.** A resume moves the conversation out of `error` and unmounts the banner. A later error mounts a new banner with the panel closed, so every further resume needs another click.

## Part 3: Connectivity probe

### TOML schema

```toml
[access.gateway.connectivity_probe]
kind = "http"                                   # "http" | "tcp" | "command"
url = "https://gateway.internal.example.com/health"
expect_status = [200, 204]                      # http only, optional
timeout_ms = 3000                               # optional
message = "Corporate VPN appears disconnected. Connect the VPN, then retry."   # optional

# kind = "tcp":     address = "gateway.internal.example.com:443"
# kind = "command": command = "vpn-cli status --connected"   # exit 0 = reachable
```

The serde type is internally tagged (`tag = "kind"`) with `deny_unknown_fields`, the same pattern as `auth`. The inline-table form works too.

**Validation** (errors name the full field path, e.g. `access.gateway.connectivity_probe.url`):
- `http`:
  - `url` must parse and use `http` or `https`, with a host.
  - It must not contain `user:password@`, because a probe must not carry a secret.
  - `expect_status`, if present, must be non-empty, without duplicates, each value in 100–599.
- `tcp`: `address` is `host:port` (`[v6]:port` allowed), with port 1–65535 and a non-blank host.
- `command`: must not be blank.
- `timeout_ms`: 100–10,000, default 3,000.
- `message`: must not be blank, at most 500 characters.
- Allowed on every auth kind, including `codex_oauth`. Absent means no probe, so existing configs behave exactly as before.
- Legacy `[llm]` and env-var setups have no probe.
- `--validate-user-config` checks all of this. The macOS editor keeps the table untouched (a test covers it).

### What a check does (`crates/phoenix-llm/src/connectivity.rs`, new)

- **`http`:** a bare `GET`.
  - No credential, no plan `headers`, no `request_tags`, no redirects followed.
  - The body is not read.
  - It uses the same system proxy settings as LLM requests.
  - Reachable means any HTTP response arrived, or a listed status when `expect_status` is set. TLS, DNS and connect failures are unreachable.
- **`tcp`:** resolve the host, then connect. Reachable means connected.
- **`command`:** `sh -c` with stdin, stdout and stderr all set to null. Exit 0 means reachable. The process is killed on timeout (`kill_on_drop`). Its output is never captured or logged.
- **Timeout:** each check is bounded by `timeout_ms`. Hitting it counts as unreachable ("timed out after 3s"). A broken check can only fail; it cannot hang.
- **One checker per distinct probe config,** stored next to `plan_credentials` in `LlmConfig`, so it survives route rebuilds.
  - Simultaneous checks share a single run.
  - Checks triggered by a failure reuse a result less than 5s old, so many failing sub-agents cause one probe.
  - Checks the user triggers always start a fresh run, or join one already in progress.
- **It runs only:**
  - (a) after a network error on that plan,
  - (b) after that plan's helper run fails,
  - (c) on an explicit API call.

  Never at startup and never before a request, so it adds no latency and cannot block boot.
- **Logging:** results are logged at debug level with a reason category and a display target only: `scheme://host[:port]`, `host:port`, or the word `command`. URL paths, query strings and command text are never logged or shown.

### Error classification and wire

- **New `ErrorKind::ConnectivityUnavailable` and `LlmErrorKind::ConnectivityUnavailable`**, wire value `"connectivity_unavailable"`.
  - Never retried automatically; the user can resume.
  - Explicit match arms everywhere (the compiler enforces this).
  - Its attempt metric maps to the existing `NetworkError` outcome, so the metric schema is unchanged. This follows the `OutputTokensExhausted` precedent.
- **(T1) Network error on a request.** A `Network` error from `complete` or `complete_streaming` on a service whose plan has a probe triggers a check. This also covers the Codex WebSocket path, through `codex_service`.
  - If the plan is unreachable, the error becomes `ConnectivityUnavailable`. Its message is the configured `message` (or a default) followed by a detail line, e.g. `Connectivity check: https://gateway.internal.example.com timed out after 3s`. The original error is logged at warn.
  - If the plan is reachable, the `Network` error is left alone and the normal 3 retries apply.
  - Default message: `Access plan 'gateway' can't be reached. Check your network or VPN connection, then retry.`
- **(T2) Helper fails during recovery.**
  - `Event::CredentialHelperFailed` gets `cause: CredentialFailureCause { HelperFailed, ConnectivityUnavailable }`.
  - When the helper settles Failed and the plan has a probe, `handle_credential_settlement` checks it. The check is bounded by `timeout_ms` ≤ 10s, and a cancel arriving meanwhile is processed right after.
  - Unreachable gives `cause = ConnectivityUnavailable` with the probe's message.
  - The transitions turn the cause into the terminal `error_kind`: Error, `RecoverableContinuationFailure`, or `overload_terminal`. `HelperFailed` keeps today's kind (`auth`).
- **(T2b) Helper panel.** When a run started from `/api/credential-helper/run?plan=` fails and that plan's probe says unreachable, the SSE `error` event gets `connectivity_message`. The panel shows that message and skips its 3 automatic reruns.
- **New endpoint `POST /api/access-plans/{plan}/connectivity-check`.**
  - Returns `ConnectivityCheckResponse { status: "reachable" | "unreachable" | "not_configured", message: Option<String> }`, with ts-rs codegen.
  - Unknown plan returns 404.
- **`/api/models` is unchanged.** A remembered probe result goes stale fast and would mislead the model picker.

### Banner UX (`ErrorBanner`)

Shown for `connectivity_unavailable` when the user can resume:

- **Text:** title "Can't reach access plan", the existing "Access plan **gateway**" line, and the server's message. The kind joins `PLAN_SWITCH_ERROR_KINDS`, so switching to a plan that does not need the VPN is offered.
- **Buttons:** "Check connection & retry", next to the existing Retry and Dismiss. A reachable result resumes through `resumeAfterRecovery`; otherwise the banner shows `✗ Still unreachable · checked 14:02:31` inline.
- **Background re-check:** every 5s, never overlapping, for up to 10 minutes.
  - Muted status `… Checking again every 5s`; when the time is up, `Stopped checking automatically`.
  - Stops on unmount, Retry, Dismiss, plan switch, a change in `userActionSeq`, success, or `not_configured`.
- **Focus gate (prevents duplicate "continue" from several tabs).** When a background check comes back reachable:
  - If the window has focus (`document.hasFocus()`), the banner resumes at once.
  - Otherwise it shows `✓ Connection restored` and resumes on the next window `focus` event, with the same guards. Only one window can have focus, and the others unmount once the server's `state_change` arrives.
  - A click on the button resumes without the focus gate.

**Considered and rejected:** waiting in a server-side `AwaitingRecovery{connectivity}`, where the executor re-checks and resumes with no browser open. It is more robust, but it needs a new recovery kind with a persisted deadline, new transitions for 3 resume targets, and restart handling. That is too much state-machine change for this need. The ADR records it as the upgrade path.

## Specs, ADR, docs and clients

- **`specs/llm/requirements.md`:**
  - REQ-LLM-015: list `connectivity_probe` as a plan field.
  - New REQ-LLM-019 "Access Plan Connectivity Probe": schema, when checks run, secret-free behavior, error classification, the re-check endpoint and the banner's resume guards.
  - REQ-LLM-018: a sign-in completed from the error resumes through Retry, unless the user has acted since.
- **`llm.allium`:** add `ConnectivityProbe` on `AccessPlan`, plus rules `NetworkFailureDiagnosed` and `ConnectivityCheckRequested`.
- **`specs/credential-helper/`:**
  - Rewrite REQ-CREDHELPER-007 as a bounded refresh after rejection, ignoring stale rejections.
  - Add REQ-CREDHELPER-009 (run deadline) and REQ-CREDHELPER-010 (connectivity message on failure).
  - Allium: add `origin`, plus rules `RejectedCredentialRefreshes`, `RefreshedCredentialRejected`, `StaleRejectionKeepsNewer` and `HelperRunDeadlineElapsed`.
  - Fix stale text in sections I touch: "exactly one instance", the `REQ-BED-030` → REQ-BED-006 labels, and "automatic re-auth: out of scope".
  - Refresh `executive.md` rows. Do not add to the v1 `design.md`.
- **`specs/bedrock` (REQ-BED-006 and the Active Recovery section of `bedrock.allium`):** the recovery-pending entry condition, `CredentialHelperFailed.cause`, and `connectivity_unavailable` in the error-kind policy lists.
- **ADR-367:** "Helper plans refresh a rejected credential once; connectivity probes diagnose unreachable plans". Record the alternatives: an inline stream retry, a server-side connectivity wait, and probing before every request. Add a README row.
- **`docs/agents-config.md`:** plan-fields table row, an example, and a short troubleshooting note.
- **Codegen:** `ErrorKind.ts` and `ConnectivityCheckResponse.ts`. `ERROR_KIND_OPTIONS` in `sseSchemas.ts` and `getErrorPresentation` change by hand.
- **iOS:** add `ConversationErrorKind.connectivityUnavailable` (resumable). Without it the iOS app would show the error as non-resumable `unknown`.
- **macOS:** extend the existing `[access.gateway.*]` round-trip test in `ConfigurationTests.swift` with a probe table. No code change.

## Test plan

- **`credential_helper.rs`:** one test per row of the rejection table; that a refreshed token rejected again ends in Failed and `Terminal`; that a stale rejection keeps the newer token; and that a hung helper is killed at the (test-shortened) deadline and settles Failed.
- **`service.rs`, with a mock HTTP server that counts requests:**
  - A streaming 401 on a helper plan returns `recovery_in_progress` after exactly one request and sends nothing on `chunk_tx`.
  - Once the refreshed token is also rejected, the error is no longer recoverable.
  - Static and Codex behavior is unchanged.
  - Network error with an unreachable probe becomes `ConnectivityUnavailable` with the configured message. With a reachable probe, or no probe, it stays `Network`.
- **`connectivity.rs`:**
  - `http`: reachable, `expect_status` mismatch.
  - `tcp`: connection refused.
  - `command`: exit 0 and exit 1.
  - A timeout that kills the process.
  - Single-flight: N simultaneous calls cause one run (counted through a temp file).
  - The 5s reuse window for failure-triggered checks, and fresh runs for user checks.
  - Logs and messages contain no URL path, query or command text.
- **`access/tests.rs`:** each probe kind parses; unknown fields are rejected; each validation bound has a test; `codex_oauth` accepts a probe. Plus a `--validate-user-config` case in `tests/user_model_config.rs`.
- **State machine:** `ConnectivityUnavailable` goes straight to Error, without auto-retry, from both the turn and continuation paths. Map `CredentialHelperFailed.cause` for all 3 resume targets, and update the proptest event generators.
- **Executor:** a streaming 401 reaches `AwaitingRecovery`, the helper settles Valid, and `RequestLlm` is sent again. The exhausted case ends in `Error{auth}`. A helper failure with an unreachable probe ends in `Error{connectivity_unavailable}`.
- **Handlers:** the connectivity-check endpoint returns reachable, unreachable, not configured, and 404. The SSE `error` event includes `connectivity_message`.
- **Vitest:**
  - Helper and Codex success each resume exactly once.
  - No resume after Retry, Dismiss, a plan switch, a `userActionSeq` change, a helper error, or closing the panel.
  - Connectivity banner: copy; button reachable and unreachable; with fake timers, the background check resumes when focused, waits for focus when not, stops after a user action, after 10 minutes, and on `not_configured`.
  - `CredentialHelperPanel`: `onComplete` fires once, and `connectivity_message` suppresses the automatic reruns.
- **Final gate:** `./dev.py check` green, then the PR, hosted CI green on the final head, and adversarial and Codex reviews until clean.

## Decisions for Ember

1. **Probe kinds:** all three (`http`, `tcp`, `command`) as commissioned, or only `http` and `command`? `http` with "any response counts" already proves a TCP and TLS path.
2. **Helper run deadline:** fixed at 15 minutes, applying to legacy `LLM_API_KEY_HELPER` too, or a configurable `auth.timeout_ms`?
3. **Connectivity resume:** the focus-gated banner resume described above, or the server-side `AwaitingRecovery{connectivity}` alternative?
