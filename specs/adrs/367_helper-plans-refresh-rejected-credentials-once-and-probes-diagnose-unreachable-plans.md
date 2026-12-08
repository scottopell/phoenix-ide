# ADR-367: Helper plans refresh a rejected credential once; connectivity probes diagnose unreachable plans

- **Status:** Accepted
- **Date:** 2026-12-08
- **Affects:** REQ-CREDHELPER-004, REQ-CREDHELPER-007, REQ-CREDHELPER-009, REQ-CREDHELPER-010, REQ-LLM-006, REQ-LLM-015, REQ-LLM-018, REQ-LLM-019, REQ-BED-006; Allium `CredentialHelper.origin`, `RejectedCredentialRefreshes`, `RefreshedCredentialRejected`, `StaleRejectionKeepsNewer`, `HelperRunDeadlineElapsed`, `HelperFailureReportsConnectivity`, `NetworkFailureDiagnosed`, `ConnectivityCheckRequested`, `CredentialFailureCause`

## Context

Access plans whose `auth` is a credential helper reach their provider or
gateway with a token the helper prints. Four failures share one root: when
something goes wrong on such a plan, Phoenix does not know why, so it either
gives up or guesses.

- **A rejected token is never refreshed.** A provider can revoke a token
  before its TTL. A 401 on a streaming request ends the turn in
  `Error{auth}`; the user must find the sign-in flow and retry by hand.
- **A stale rejection can discard a fresh token.** The helper's plain
  `invalidate()` clears any cached token, so a late 401 on an old token
  wipes the token another conversation just obtained.
- **A hung helper wedges its plan.** A helper run has no deadline. Every later
  request and sign-in joins the hung run until Phoenix restarts.
- **A disconnected private network looks like something else.** A plan
  reached through a VPN or other private network fails with an opaque
  connection error (three automatic retries, then `Error{network}`), and a
  helper that cannot reach its identity provider fails as
  `Error{auth}`. Neither names the real fix.

Constraints: a streaming request cannot be retried inline without risking
duplicated tokens; recovery must never replay a tool call; healthy requests
must not pay latency for diagnosis; Phoenix stays generic and cannot know any
particular network's topology, so diagnosis has to be user-declared.

## Options considered

1. **Retry a rejected streaming request inline.** Re-resolve the credential
   and resend inside `complete_streaming`. Simple, but tokens already sent on
   the chunk channel would be duplicated, and an interactive helper can run
   for minutes inside a provider attempt.
2. **Refresh through the existing awaiting-recovery state, bounded to once.**
   The helper records why each credential was obtained
   (`CredentialOrigin::Ordinary` or `AfterRejection`). A rejection of an
   ordinary credential starts one refresh and returns the auth error with
   recovery in progress, so the state machine waits in `AwaitingRecovery`
   and re-sends the failed request when the helper settles. A rejection of a
   refreshed credential is terminal. The result is typed as
   `RejectionRecovery { Terminal(RejectionTerminal), RetryNow, AwaitSettlement }`
   instead of a bool.
3. **A configurable helper timeout** (`auth.timeout_ms`) versus **a fixed
   15-minute deadline** for every helper, including `LLM_API_KEY_HELPER`.
4. **Probe every plan proactively** before each request or on a timer, and
   report probe status in `/api/models`.
5. **Probe only after a failure,** with a user-declared
   `[access.<name>.connectivity_probe]` of kind `http`, `tcp`, or `command`,
   and classify an unreachable plan's failure as a new error kind.
   Alternatively offer only `http` and `command`, since an `http` probe that
   accepts any response already proves the TCP and TLS path.
6. **Wait for connectivity on the server** in a new
   `AwaitingRecovery{connectivity}` recovery kind: the executor re-checks the
   probe and resumes with no browser open.
7. **Resume from the browser:** the error banner re-checks the plan and
   resumes, gated on window focus so several open windows do not each resume.

## Decision

Choose options 2, the fixed deadline from 3, 5 with all three probe kinds,
and 7.

- **Bounded refresh (2).** It reuses `AwaitingRecovery` and its existing
  transitions and persisted shape, so no state is added. Re-sending only the
  failed LLM request preserves the guarantee that no tool call runs twice,
  because tools run only after a complete response. Comparing the rejected
  credential with the cached one keeps a newer token; awaiting recovery then
  settles at once. The `AfterRejection` origin bounds each user action to at
  most two helper runs and two provider requests. Only helper sources return
  `AwaitSettlement`, so the executor's settlement wait is never reached for
  Codex or environment-key plans. Option 1 is rejected because it duplicates
  streamed tokens.
- **Fixed 15-minute run deadline (`HELPER_RUN_DEADLINE`).** It fits
  interactive device flows and removes the wedge without a new
  configuration field. A configurable timeout is rejected as unneeded
  surface until a real helper needs longer.
- **Failure-triggered probes (5).** A probe runs only after a network error
  on its plan, after its plan's helper fails, or on an explicit
  `POST /api/access-plans/{plan}/connectivity-check`. Healthy requests pay
  nothing, startup cannot block, and checks of one probe share a single run
  (`ConnectivityChecker`, with `CheckFreshness::ReuseRecent` reusing an
  outcome for 5 seconds so many failing sub-agents cause one probe). A probe
  carries no credential, header, or request tag and logs only a display
  target. All three kinds ship: `tcp` covers targets that speak no HTTP, and
  `command` covers a local VPN client's status command. An unreachable
  result reclassifies the failure as `ErrorKind::ConnectivityUnavailable`
  (`connectivity_unavailable`): never retried automatically, user-resumable.
  A helper failure during recovery carries `CredentialFailureCause`, which
  selects that kind for every resume target. Option 4 is rejected because
  it adds latency to every request, and a stored probe result goes stale
  quickly and would mislead the model picker.
- **Browser-driven resume (7).** The banner offers "Check connection &
  retry" and re-checks every 5 seconds for up to 10 minutes. A reachable
  result resumes at once when the window has focus, otherwise on the next
  focus; every resume goes through `resumeAfterRecovery` and its guards
  (Retry, Dismiss, plan switch, or a send since the banner appeared). The
  same path resumes after a successful sign-in from the banner.
  Option 6 is more robust, since it needs no open browser, but needs a new
  recovery kind with a persisted deadline, new transitions for three resume
  targets, and restart handling. It is recorded as the upgrade path if
  unattended recovery is needed.

## Consequences

- **Positive:** A revoked helper token recovers without user action, at a
  bounded cost. A late rejection cannot discard a fresh token. A hung helper
  frees its plan after 15 minutes. A plan behind a down network reports a
  named, user-written remediation instead of an opaque network or auth error,
  and resumes from the banner once the network returns.
- **Negative:** A legitimate helper that runs longer than 15 minutes now
  fails. Connectivity recovery needs an open browser window; a conversation
  with no viewer stays in error until someone opens it. A `command` probe
  runs user-configured shell code after failures. A new error kind must be
  handled by every consumer (web, iOS, metrics, which map it to the existing
  network-error outcome).
- **Neutral:** Plans without a probe, and synthesized legacy plans, behave
  exactly as before. `/api/models` is unchanged. The plain
  `/api/credential-helper/invalidate` still clears the cached token.

## References

- ADR-362 (access plans separate catalog, access, and routing).
- Code: `CredentialSource::on_rejected`, `RejectionRecovery`,
  `RejectionTerminal`, `CredentialOrigin`, `HELPER_RUN_DEADLINE`
  (`phoenix_llm::credential_helper`, `phoenix_llm::registry`);
  `ConnectivityChecker`, `CheckFreshness`, `ProbeOutcome`, `REUSE_WINDOW`
  (`phoenix_llm::connectivity`); `LlmService::classify_network_failure`;
  `CredentialFailureCause`, `credential_failure_kind`;
  `check_plan_connectivity`, `ConnectivityCheckResponse`;
  `ErrorBanner` `resumeAfterRecovery`, `ConnectivityRecheck`.
- Specs: `specs/credential-helper/`, `specs/llm/requirements.md`
  (REQ-LLM-019), `specs/bedrock/` (REQ-BED-006), `docs/agents-config.md`.
