# Credential Helper -- Requirements

## Background

A credential helper is a shell command that emits an API key or token to
stdout. It is configured either globally through `LLM_API_KEY_HELPER` or per
access plan through `auth = { kind = "helper", command = ... }` (REQ-LLM-015).
Plans whose helper has an identical command and TTL share one helper
instance; every other helper is independent.

Simple helpers (`echo $TOKEN`) print one line and exit. Interactive helpers
(OIDC device flow, SSO):
1. Emit a URL and a device code to stdout and block
2. Wait for the user to complete auth in a browser
3. Emit the token on the final line and exit

The user can complete such a flow only if Phoenix surfaces the instructions.

---

### REQ-CREDHELPER-001: Last-Line Credential Extraction

WHERE `LLM_API_KEY_HELPER` is configured
THE SYSTEM SHALL treat the last non-empty line of the helper's stdout as the
credential
AND treat all preceding lines as instruction/progress output

**Rationale:** Interactive helpers emit URLs, device codes, and progress messages
before the final token. Capturing all stdout as a blob fails as an API key.
Simple one-line helpers (`echo $TOKEN`) are unaffected since their sole output
line is also the last.

---

### REQ-CREDHELPER-002: Credential Status in Models Response

THE SYSTEM SHALL include a `credential_status` field in `GET /api/models`:

- `not_configured`: no helper configured, no static key, no env key
- `valid`: a credential is available (static, env, or cached helper result)
- `required`: helper configured but no valid cached credential
- `running`: helper is currently executing
- `failed`: last helper run exited non-zero or produced no output

**Rationale:** The UI already polls `/api/models` for gateway and model
availability. Credential status belongs in the same response so the UI can
present a unified "LLM inaccessible" state with a contextual CTA — Authenticate
for `required`/`failed`, spinner for `running`, vs. check config for
`not_configured`.

---

### REQ-CREDHELPER-003: Auth Execution Endpoint

THE SYSTEM SHALL expose `GET /api/credential-helper/run` that:
- Selects the helper of access plan `<name>` when called with `?plan=<name>`,
  and otherwise the only configured helper, rejecting the call when several
  plans use different helpers
- Starts the helper subprocess if status is `required` or `failed`
- Joins the existing run if status is `running` (no duplicate spawn)
- Returns an SSE stream of events until the helper exits:
  - `{ "type": "line", "text": "..." }` — each stdout line as it arrives
  - `{ "type": "complete" }` — helper exited 0, credential cached
  - `{ "type": "error", "exit_code": N, "stderr": "..." }` — non-zero exit

**Rationale:** The user clicks Authenticate in the Phoenix UI. Phoenix runs the
helper and streams its output in real-time so the user can see the URL and code,
open the browser link, and complete OIDC auth — all without leaving Phoenix.

---

### REQ-CREDHELPER-004: Single Concurrent Execution

THE SYSTEM SHALL run at most one process per helper instance at a time.

WHEN `GET /api/credential-helper/run` is called while that helper instance is
already running, the new connection SHALL receive all output lines emitted
since the run started (replay) followed by live lines, with no new subprocess
spawned.

**Rationale:** Multiple browser tabs or concurrent conversation starts should
not spawn multiple auth processes for one helper. The first caller drives the
auth; others observe. Helpers of different access plans authenticate
different accounts, so they run independently.

---

### REQ-CREDHELPER-005: Failure Surfacing

WHEN the helper exits non-zero OR emits no non-empty stdout lines
THE SYSTEM SHALL:
- Emit a `{ "type": "error", "exit_code": N, "stderr": "..." }` SSE event
- Set credential status to `failed`
- NOT cache any credential

**Rationale:** Silent failure is indistinguishable from a hang. The user needs
to see the error to know whether to retry or fix the command.

---

### REQ-CREDHELPER-006: TTL-Based Caching

THE SYSTEM SHALL cache the obtained credential for `LLM_API_KEY_HELPER_TTL_MS`
milliseconds (default: 7 200 000 ms / 2 hours).

WHEN the TTL elapses, credential status SHALL return to `required` on the next
`/api/models` poll.

**Rationale:** Tokens from OIDC device flows typically expire in hours, not
minutes. The existing TTL mechanism is the right knob; the default should match
common token lifetimes (~2 hours for short-lived JWTs, configurable up to 24h
for longer ones).

---

### REQ-CREDHELPER-007: Bounded Refresh After a Rejected Credential

WHEN the LLM provider rejects a request's helper credential as an
authentication failure
AND that credential is still the helper's cached credential
AND it was obtained by an ordinary run (an automatic run on demand or a
user-started run)
THE SYSTEM SHALL start one helper run, recorded as a refresh after rejection
AND SHALL end the request with an authentication error marked as recovery in
progress, so the conversation waits in awaiting-recovery (REQ-BED-006) and
retries the request once the helper settles

WHEN the provider rejects a credential that was itself obtained by a refresh
after rejection
THE SYSTEM SHALL NOT run the helper again automatically
AND SHALL mark the helper failed
AND SHALL end the request with a terminal authentication error stating that
the helper's refreshed credential was also rejected

WHEN the provider rejects a credential that is no longer the helper's cached
credential, because another request already refreshed it
THE SYSTEM SHALL keep the newer credential
AND SHALL treat the request as awaiting recovery, which resumes at once with
the newer credential

WHEN the provider rejects a helper credential while the helper is running
THE SYSTEM SHALL join that run instead of starting another

WHEN the provider rejects a helper credential while the helper has no valid
cached credential (expired or cleared)
THE SYSTEM SHALL start one helper run, recorded as a refresh after rejection,
unless the rejected credential is an expired credential that was itself
obtained by a refresh after rejection, which ends the request with a terminal
authentication error like any other rejected refreshed credential

WHEN the provider rejects a helper credential while the helper is failed
THE SYSTEM SHALL end the request with a terminal authentication error and
SHALL NOT start a run

THE SYSTEM SHALL NOT retry a streaming request inline after a rejection,
so tokens already streamed are never duplicated
AND SHALL send nothing again but the rejected LLM request when recovery
resumes, so no tool call executes twice

**Rationale:** Tokens may be revoked before their TTL (server-side
revocation, clock skew), and one refresh usually fixes that without user
action. Bounding the refresh at one helper run per user action stops a
helper that keeps producing rejected tokens from looping. Comparing the
rejected credential with the cached one stops a late rejection of an old
token from discarding a token another conversation just obtained.

---

### REQ-CREDHELPER-008: UI Auth Panel

THE SYSTEM SHALL display an auth status indicator in the global header:
- `AUTH ✓` (green) when credential status is `valid`
- `AUTH ...` (muted) when status is `running`
- `AUTH ✗` (red) when status is `required`, `failed`, or `not_configured`
  with a helper configured

WHEN the user clicks the auth indicator with status `required` or `failed`
THE SYSTEM SHALL open an auth panel showing:
- The helper command (redacted to first word for security)
- A scrolling output box streaming lines from `GET /api/credential-helper/run`
- A success or error state when the run completes

**Rationale:** The user should never need to fall back to the CLI to complete
auth. The auth panel brings the terminal-style OIDC flow into the browser.

---

### REQ-CREDHELPER-009: Helper Run Deadline

THE SYSTEM SHALL bound every helper run, for every helper configuration, by a
fixed 15-minute deadline

WHEN a helper run reaches the deadline
THE SYSTEM SHALL kill the helper process and every process it started,
without waiting for descendants that still hold its output
AND SHALL set credential status to `failed` with the error `credential helper
did not finish within 15 minutes`
AND SHALL settle every waiter as failed, so the next run can start

**Rationale:** Interactive sign-in can take minutes, so the deadline is
generous. Without one, a hung helper would hold its instance in `running`
until restart, and every later request and sign-in would join the hung run.

---

### REQ-CREDHELPER-010: Connectivity Message on Helper Failure

WHEN a helper run fails on an access plan that declares a connectivity probe
(REQ-LLM-019)
AND the plan's check reports the plan unreachable
THE SYSTEM SHALL end any conversation waiting on that recovery with a
`connectivity_unavailable` error whose message is the plan's connectivity
message, instead of an authentication error
AND SHALL add that message as `connectivity_message` to the `error` event of
a `GET /api/credential-helper/run?plan=<name>` stream, or of a plan-less run
of the only helper, using the first of that helper's plans that declares a
probe

WHEN the auth panel receives an `error` event carrying `connectivity_message`
THE SYSTEM SHALL show that message
AND SHALL NOT rerun the helper automatically

**Rationale:** A helper that cannot reach its identity provider because the
network or VPN is down fails like any other helper. Naming the network cause
sends the user to the actual fix, and rerunning the helper before the network
returns would only repeat the failure.

---

### REQ-CREDHELPER-011: Explicit Sign-In Requirement

THE SYSTEM SHALL let a credential source report that a human must sign in
before it can supply a credential, as a typed signal separate from any hint
text

WHEN a source reports that signal AND supplies no credential
THE SYSTEM SHALL fail the request with an authentication error that names the
sign-in requirement and is not marked as recovering

THE SYSTEM SHALL report the signal only for conditions that only a sign-in
repairs (for the ChatGPT credential: missing or wrong-mode credentials, a
missing refresh token, and a rejected refresh token)
AND SHALL NOT report it for transient, superseded or I/O failures

THE SYSTEM SHALL NOT report the signal for a credential helper, whose failure
means only that the command finished without a credential

**Rationale:** A prompt to sign in is only right when sign-in is the fix. A
helper that exited non-zero may have hit a network error or a bug, so telling
the user to sign in would misdirect them. Only a source that knows its state
can say so.
