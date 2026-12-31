# MCP Client -- Executive Summary

## Overview

Phoenix is an MCP client. It connects to MCP servers, discovers their tools,
and exposes them to the conversation runtime as `{server}__{tool}`. Servers are
reached over **stdio** (child process) or **HTTP (Streamable HTTP)**. The HTTP
transport adds an OAuth 2.1 authorization concern absent from stdio.

The stdio transport, tool exposure, reload reconciliation, and enable/disable
are established. The HTTP transport and its authorization are the build-out this
spec set scopes; the value driver is reaching OAuth-protected remote servers
natively, without the `mcp-remote` subprocess bridge.

## Status

### Native first sign-in for a public client

A native HTTP slot can require sign-in even if its provider offers an anonymous catalog. Set `requireSignIn = true` under the slot's `oauth` table and supply the provider-issued public `clientId`. Use the provider's exact registered loopback `callbackUrl` and required `scopes` where applicable. Then open **Settings → MCP connections → Sign in**. No tool invocation is needed to start authorization.

```toml
version = 1

[mcp_servers.example]
type = "http"
url = "https://mcp.example.invalid/mcp"

[mcp_servers.example.oauth]
requireSignIn = true
clientId = "your-public-client-id"
callbackUrl = "http://127.0.0.1:8765/oauth-return"
scopes = "example.read"
```

This is a public-client flow, not client-secret support or evidence of compatibility with a particular provider. Without the opt-in, discovery and authentication retain their existing behavior.

### Share one tool selection with Ember

Sign in once using the existing native HTTP OAuth slot. Set `share_ember_tools = true`
directly under `[mcp_servers.<slot>]` in the trusted user `config.toml`, not in its
`.oauth` table. Configure [Ember's exact grant reference](../coordinator-extensions/executive.md#ember-native-http-oauth-reference)
in the trusted user `coordinator-extensions.toml`, then restart Phoenix. Choose
exact provider tool names only in that reference's `tools` list. To add or remove
a tool, change that list and restart; do not replace the login. To disable all tools
for the shared slot, remove the pin and restart while keeping the flag enabled.

The flag alone does not activate Ember. With the flag set, a missing pin, changed
grant, endpoint mismatch, or unavailable catalog withholds shared tools. With it
omitted or false, ordinary tools and Ember's independent pin behave as before,
except that a saved Gmail Desktop management grant never permits unshared ordinary
access. A tool-name selection does not restrict arguments or enlarge provider OAuth scopes.

### Google Gmail Desktop client

Native Phoenix TOML can opt in with `[mcp_servers.<slot>.oauth]`, `gmailDesktop = true`, `requireSignIn = true`, an explicit Desktop `clientId`, the exact read-only `scopes` set below, and either a loopback `callbackUrl` or `callbackPort`. This selects only `https://gmailmcp.googleapis.com/mcp/v1`, the Google Accounts issuer and authorization endpoint, and `https://oauth2.googleapis.com/token`. Phoenix does not follow redirects, substitute endpoints, or fall back to DCR for this mode. PKCE and explicit first sign-in remain required. This does not establish live interoperability.

Local configuration shape (placeholders only; this does not authorize a real account):

```toml
[mcp_servers.gmail]
type = "http"
url = "https://gmailmcp.googleapis.com/mcp/v1"

[mcp_servers.gmail.oauth]
requireSignIn = true
clientId = "placeholder-client-id.apps.googleusercontent.com"
gmailDesktop = true
callbackUrl = "http://127.0.0.1:8765/oauth-return"
scopes = "https://www.googleapis.com/auth/gmail.messages.readonly https://www.googleapis.com/auth/gmail.labels.readonly"
```

Only that opt-in reads `gmail-desktop-client.json` beside `$XDG_CONFIG_HOME/phoenix-ide/config.toml` (if `XDG_CONFIG_HOME` is absolute) or `~/.config/phoenix-ide/config.toml` (if unset or empty). The JSON shape is `{"installed":{"client_id":"placeholder-client-id.apps.googleusercontent.com","client_secret":"placeholder-secret"}}`; the ID must exactly match `oauth.clientId`. The config and sidecar must be effective-user-owned, singly linked regular files with mode `0600` or `0400`. The ancestry must not be symlinked or writable by group/other. On macOS both files must be ACL-free, but checked directories may have assessable, non-inheriting ACLs limited to non-mutating rights (including `deny delete` and `allow search`). Do not change or remove system ACLs to make a path eligible. A relative, nonempty `XDG_CONFIG_HOME` is rejected, not treated as unset. Do not put a real secret in TOML, the environment, documentation, or fixtures. Without `gmailDesktop = true`, Phoenix does not open the sidecar. A missing or invalid sidecar does not fall back to another client.

If Google does not return a refresh token, the grant is usable only until the access token expires. Use **Sign in** on the Gmail slot when prompted to recover; the initial consent is not a promise of unattended refresh.

A grant from this path is only eligible while its stored nonsecret binding matches the native slot's current config and the sidecar revision observed for the attempt. The contract makes no claim about detecting changes while Phoenix is stopped. Such grants are not eligible for broker use. Ember uses the existing generic native OAuth pin; there is no Gmail-specific Ember permission or UI. Existing public-client and DCR behavior for other grants is unchanged.

#### Gmail Desktop management: synthetic workflow only

Use an isolated synthetic OAuth/MCP fixture, disposable Phoenix configuration and
store, placeholder credentials, and fake tool names. Do not apply this procedure to
Google or a real mailbox.

1. Complete first sign-in with the exact two configured read-only scopes. Check
   that management remains unavailable on first sign-in even with its separate
   opt-in. Use the native user source's management opt-in; leave `oauth.scopes`
   unchanged. Enable `share_ember_tools` separately if exercising ordinary calls.
2. As the direct credential-verified local owner, use **Settings → MCP Connections → Sign in again**
   and confirm the exact ready read-only predecessor. The separate consent asks
   for the same two read-only scopes plus
   `https://www.googleapis.com/auth/gmail.messages.modify` and
   `https://www.googleapis.com/auth/gmail.settings.filters.readonly`. An abandoned
   or failed attempt must not replace the old local login. A successful exact
   replacement saves one grant with a fresh ID; do not expect the old grant or pin
   to work afterward.
3. Compare the exact-save receipt with eligible direct same-host `ember_grant`
   inspection. If they match, replace the ID in the existing trusted Ember pin,
   keep only reviewed synthetic names in its existing `tools` list, and restart
   for the pin edit. Verify Ember and the ordinary shared path against their
   current catalog; neither may send an unselected or unadvertised name. No
   second allowlist or broad ordinary fallback is available.
4. Withdraw the management opt-in or stale the pin and verify that the affected
   tools are unavailable. Restart with management opted out and verify local
   inspection and explicit removal still work without advertising or using that
   grant. Removing local credentials does not revoke OAuth at the provider.

Phoenix cannot compare provider accounts or keep a provider from revoking,
rotating, or superseding the older authorization during consent. The fixed scope
pair and its two management additions are Phoenix's requested sets, not evidence
that Google accepts them, issues or renews a refresh token, or exposes any
particular MCP tool. No live interoperability, tool effects, or hosted
qualification is established by this workflow.

| Requirement | Title | Status | Notes |
|---|---|---|---|
| REQ-MCP-001 | Transport-Tagged Config Discovery | Complete | `read_all_configs` merges native `config.toml` MCP entries before the four JSON sources; `classify_config_entry` tags each as `Stdio` (a `command`) or `Http` (`type: "http"` + `url`, with generic `headers` and an optional `auth` credential), validates an optional positive `timeoutSeconds`, and defaults `tools/call` to five minutes. Reload restarts a server when this config value changes. |
| REQ-MCP-002 | Transport-Agnostic JSON-RPC Protocol | Complete | Protocol (initialize / paginated `tools/list` / `tools/call` / notification handling via `ServerMessageSink`) lives on `McpServer` over the `McpTransport` trait; a bounded per-server supervisor mailbox owns lifecycle state and epochs. Stdio calls execute sequentially in the supervisor; HTTP calls run concurrently and return epoch-tagged completions. |
| REQ-MCP-003 | Stdio Transport | Complete | `StdioTransport::spawn` / `McpServer::initialize` / `list_tools`; crash detection (`is_alive`, `TransportError::Disconnected` classification) + `respawn` in `mcp.rs`. Single-attempt calls retain late cancellation outcomes for connection recovery without tool replay; a paused-clock regression distinguishes invalidating and cancellation-safe transports. |
| REQ-MCP-004 | Streamable HTTP Transport | Complete | `HttpTransport` (`mcp/http.rs`): POST with the dual `Accept` pair, unary-JSON and SSE-stream response handling (`SseFramer`), `MCP-Protocol-Version` echoed after `initialize`, 202-with-empty-body accepted for notifications. |
| REQ-MCP-005 | HTTP Session Lifecycle | Complete | `Mcp-Session-Id` captured at initialize and echoed on later requests; one bounded best-effort DELETE on local retirement. Non-DELETE session 404 reinitializes. |
| REQ-MCP-006 | Server-Initiated Stream and Resumability | Complete | `ServerStream` (`mcp/http.rs`): a detached GET (`Accept: text/event-stream`, bearer + session + protocol-version) opened once `initialize` negotiates, feeding server-initiated messages to the shared `NotificationSink`; reconnect resumes via `Last-Event-ID` with capped backoff; aborted on `shutdown`/`Drop`. |
| REQ-MCP-007 | HTTP Connection Recovery | Partial | Process-local paced connection/handshake and refresh recovery implemented; validation below. Live fault-injection acceptance remains open. |
| REQ-MCP-008 | Static Token / Header Authentication | Complete | `HttpAuth::Static` (bearer or designated auth headers) attached to every request; generic `headers` ride every request without classifying the server. The 401-versus-OAuth routing distinction becomes observable when the OAuth flow exists (M3). |
| REQ-MCP-009 | OAuth 2.1 Authorization Discovery | Complete | `mcp/oauth.rs`: 401 challenge parsing → PRM (`resource_metadata` or the path-aware/root well-knowns, RFC 9728) → AS metadata via both RFC 8414 and OIDC discovery forms. A resource-advertised authorization server's self-declared issuer is accepted even when it differs from the fetch URL (`IssuerTrust::ResourceAdvertised`); a directly-named issuer is held to exact equality. |
| REQ-MCP-010 | Client Identity Acquisition | Complete | Cached registrations keyed by authorization server are reused; a pre-configured public client (Claude Code's top-level `oauth.clientId`, no secret — PKCE only) seeds the registration once discovery resolves the issuer; RFC 7591 DCR is the fallback. Phoenix hosts no Client ID Metadata Document, so that step resolves to nothing (logged at `debug`) and falls through to DCR. |
| REQ-MCP-011 | Authorization Code Flow with PKCE | Complete | Native flow in `phoenix-mcp` (`begin_oauth_flow` / `complete_oauth_authorization`): S256 PKCE (refused when not advertised), unguessable `state` bound to the pending flow, `iss` validation, RFC 8707 `resource` on both requests, and callback at `GET /api/mcp/oauth/callback`. `OAuthConfig` preserves Claude Code-compatible `oauth.scopes`; configured and challenge-required scopes are unioned, Protected Resource Metadata is the fallback when neither is present, and ordinary recovery retains prior scopes. Ready login replacement uses the saved scope ceiling in REQ-MCP-022. Fixed callback diagnostics distinguish the stage and recognized authorization or token errors without echoing provider fields. |
| REQ-MCP-012 | Token Storage, Refresh, Invalidation, and Step-Up | Partial | Stored grants, rotation and owned authorization retained. Remote cleanup no longer requests credentials. Scope plans survive retired transports; transient lifecycle failures resume automatically. |
| REQ-MCP-013 | Authorization Status Surfaced to the UI | Partial | Connecting/recovering, last error, next retry and owned sign-in URL exposed; diagnostics polling covers background recovery. Settings → MCP connections uses the same owner APIs, identifies loopback callbacks, and distinguishes server enablement from connection status. It presents Phoenix-authored failure guidance rather than raw provider diagnostics; it does not revoke provider credentials or manage Coordinator permissions. |
| REQ-MCP-014 | Tool Exposure and Live Resolution | Complete | `tool_definitions` / `create_mcp_tool_by_name`; live resolution via `ToolRegistryExecutor`. Schema-bound calls retain the selected supervisor and recheck its serving catalog before dispatch and recovery retry. Queued-call and respawn regressions verify rejection without replacement I/O. |
| REQ-MCP-015 | Config Reload Reconciliation | Complete | `reload_from_actor_configs` sends reconfigure/remove commands to per-server supervisors; epoch checks discard stale connect/recovery completions. The `PartialEq` comparison spans the `Stdio | Http` config variants and `timeoutSeconds`. |
| REQ-MCP-016 | Per-Server Enable/Disable | Complete | `disable_server` / `enable_server`; persisted in `mcp_disabled_servers` (`crates/phoenix-db/src/lib.rs`). |
| REQ-MCP-017 | Tool Call Cancellation and Error Surfacing | Complete | `McpTool::run` passes cancellation into `McpClientManager`; the per-server supervisor returns cancellation independently for each waiter and requires a new recovery epoch before stdio serves another call. `tools/call` honors `isError`. |
| REQ-MCP-018 | Connection Failure Visibility | Complete | Each supervisor snapshot retains `Failed` with `last_error` until a current-epoch publish succeeds or the server is removed. A server still awaiting auth is represented by a recovering snapshot with `pending_oauth_url`, not failed. `McpStatusPanel` renders the operator-facing states distinctly. |
| REQ-MCP-019 | Legacy HTTP+SSE Not Natively Supported | Complete | By decision; `legacy_sse_native = false`. Such servers use the `mcp-remote` stdio bridge. |
| REQ-MCP-020 | OAuth Redirect Origin Resolution | Complete | The redirect base is the canonical external origin: `PHOENIX_EXTERNAL_URL` override, else derived from the TLS host config (`ConfigSource::external_host`, first non-loopback host in order) + scheme + bind port (`resolve_external_origin`). Derived from trusted config, not request headers. A cached DCR client registered with a different `redirect_uri` is re-registered (`acquire_client_registration`; registrations carry the redirect_uri, phoenix-db migration 23). An all-interfaces bind that still resolves to loopback warns at startup and on every `unauthorized` status entry (`auth_redirect_warning`). A pre-configured client pinning a loopback `callbackPort` (its app allowlist Phoenix can't edit) uses an `http://localhost:<port>/callback` redirect and a loopback listener (`bind_loopback_listeners`/`run_loopback_redirect`, `OAuthRuntime::loopback_listeners`) — bound synchronously before the URL is surfaced (bind failure fails the flow), on both IP families, accepting until the flow resolves or 25 minutes expire — that 302-bounces the callback to the real route. An accepted callback with exactly one matching nonce retains thirty seconds for redirect completion without accepting new connections (`oauth_callback_near_deadline_retains_only_a_bounded_nonce_matched_grace`). |
| REQ-MCP-021 | Explicit Environment for Stdio Servers | Implemented; local focused tests | `StdioTransport::spawn` builds its command with `env_clear`, the shared `phoenix_core::child_env::child_env` passthrough set, then the server's configured `env`. A spawn test asserts no test-process variable outside that set reaches the child and that configured entries do. Not yet deployed. ADR-310. |
| REQ-MCP-022 | Owner Sign-In Again for a Ready Native OAuth Slot | Legacy path verified with a synthetic provider; bound replacement qualification pending | A direct credential-verified local owner confirms the exact saved predecessor for a bound login. Phoenix privately validates the candidate, rechecks the source before committing, then installs under the same supervisor. Status drops an exact stale attempt and distinguishes a temporary per-slot store failure. The no-store result lookup reports the outcome of one exact ready attempt, not connection health or a grant ID. Synthetic coverage includes same-tab link recovery after a failed store read, a source change before callback, and a refused commit with the predecessor retained. ADR-388, ADR-396, ADR-399. |
| REQ-MCP-023 | Opt-In Google Gmail Desktop OAuth Client | Implemented; synthetic macOS coverage; hosted qualification and live interoperability unverified | Native TOML opt-in, exact endpoints, protected fixed sibling sidecar, current-config/file-revision binding, broker exclusion, and the exact read-only default. See REQ-MCP-025 for the separate management path. |
| REQ-MCP-024 | Use Ember's Native OAuth Tool Selection in Ordinary Conversations | Implemented; hosted verification required | `McpClientManager::shared_ember_binding`; parser, shared discovery/dispatch, and first-sign-in browser fixtures. |
| REQ-MCP-025 | Explicit Gmail Desktop Management Replacement | Synthetic workflow documented; validation not established | Explicit owner replacement, single saved grant, and current opt-in and exact Ember pin at ordinary and Ember boundaries. No live-provider qualification. |

Explicit loopback callbacks support `oauth.callbackUrl` for preconfigured and
dynamically registered public clients, including a root path. Dynamic
registration and cached-client selection use the exact configured URI. Persisted
grants use that same client for refresh. The setting is
mutually exclusive with `callbackPort`, whose `http://localhost:<port>/callback`
shape remains supported. Both use the same listener and code exchange; literal
IP callbacks require that address family to bind. ADRs 251 and 372 record the
decisions. Validation covers malformed and nonlocal URLs, root and custom paths,
exact URI matching at registration and code exchange, the Slack port shape, and
occupied-port failure.
Live Snowflake sign-in and token renewal remain unverified.

## OAuth scope evidence

New code exchanges record the effective request and inputs to scope selection
on the existing grant row (migration 237). Old rows have no request evidence.
Refresh preserves the original request and updates evidence for the current
issued permissions in the same write, including for staged broker rotation.
The exact-grant evidence reader exposes fixed diagnostic guidance without
credential fields. No consumer uses the new evidence for admission; existing
owner receipts, approval files and status are unchanged.

The comparison-only evaluator separates saved expiry, recorded renewal details,
issued-scope evidence, and review matching. A named or Ember reference compares
its endpoint, grant and selected tool; a broker review also compares the entire
literal scope set. Independent ordinary use does not require either review;
ordinary sharing uses the Ember selection. A match is not permission to
send: the existing caller, serving-session, catalog, input and result checks
remain at their respective boundaries. The owner status uses the comparison;
dispatch does not.

The offline recovery planner requires the original explicit request and
checks it against the reviewed ceiling and current proven grant. It distinguishes
missing intent from omitted/provider-default scope. Account verification,
target, lineage, provider-reported lifetime, and the provenance of a refresh
credential are separate inputs: a saved timestamp does not prove lifetime and
a retained refresh token is not a newly issued one. The status projection
translates a consumer's local check and established recovery options into fixed
next-step copy. An expired grant with unverified renewal does not imply a
missing refresh token, and Connected is not an input to this judgment.

In **MCP connections → Check local tool access**, a same-host owner can pick an
ordinary or named Coordinator operation. The check uses local metadata and a
cached catalog; it never fetches provider tools, starts sign-in or changes
access. Broker clients still use their own local check. The planner is not wired
into live recovery: current OAuth exchanges do not establish a trustworthy
account subject and tenant for the same-account check.

## Native OAuth grant inspection and Coordinator references

On the canonical Phoenix origin, a direct same-host native sign-in callback can
link to **Review this sign-in's saved grant**. The callback does not display the
grant ID or add it to the redirect URL. Open the link from that page in an
owner-authenticated browser; the short-lived receipt shows the exact save, even
if the slot is later replaced. Compare it with current `ember_grant` inspection
before approving a pin. If the receipt is missing, expired, or does not match,
do not pin the grant. Removing the slot and reloading deletes ordinary saved
credentials; re-adding it is not recovery. The direct same-host owner's MCP
Settings inventory distinguishes saved Gmail Desktop management from blocked
legacy Gmail Desktop login. Either requires explicit local removal with its
current identity and kind, even if no configuration is loaded or the slot is
disabled. Removal does not revoke access at Google. After removing a blocked
legacy login, reload the enabled configuration and sign in read-only.
Ordinary refresh preserves the saved grant lineage
but does not issue a sign-in receipt.

The owner-only same-host `ember_grant` status selector inspects an exact
native-user HTTP OAuth slot without involving a Coordinator activation or the
broker. It serves both pinning workflows in REQ-CEXT-010 — Ember's reference
and a named Coordinator's reference — through the same query, response shape
and `Cache-Control: no-store` handling; nothing about the named workflow changes
the inspection or its projections.
`native_mcp_oauth_grant_candidate` reads the saved grant ID and whether it
has refresh provenance, without returning credentials from SQL. The manager
also checks source provenance, pending state and the grant of the installed
OAuth bearer, then repeats the binding checks at catalog and dispatch boundaries.
A legacy grant's lookup returns `native_oauth_reauthorization_required` without
the grant ID; ordinary access does not require this provenance. See the [operator procedures](../coordinator-extensions/executive.md#ember-native-http-oauth-reference).
The existing ordinary and broker status projections remain distinct. This is
not a live provider account or interoperability check.

### Replace a working login from Settings

In **Settings → MCP Connections**, find the connected server and select
**Sign in again**. On a ready bound login, this is a direct local owner action
for that exact slot and saved grant. **Prepare replacement link** confirms
that a successful sign-in replaces the login ordinary conversations use,
without moving any grant-pinned approvals. Phoenix cannot compare accounts.
The existing legacy path also requires an eligible matching saved grant. **Connected** can describe a session that does not have a usable login.
If the row says **The saved login expired**, choose **Sign in again**; do not
delete the connection. On reconnect, Phoenix can retain that exact expired
legacy row for replacement without sending its bearer. The expired grant is
not usable by named Coordinators or the broker. Sign-in reuses a compatible saved client registration; it will not create
or overwrite one. `native_oauth_reauthorization_required` means the grant lacks
the original exchange details; `native_oauth_grant_unavailable` does not mean
you should sign in again. Only the direct credential-verified local owner sees
the bound predecessor ID for confirmation. Status never exposes the consent
URL for a ready sign-in. If the provider's authorization
endpoint already specifies `scope`, Phoenix refuses to open consent and leaves
the connection alone.

Select **Prepare replacement link** for a bound login, or **Prepare sign-in
link** for a legacy login. Neither opens the provider or signs you in.
Then select **Continue to** the provider shown on the server’s row.
Use the intended account: Phoenix cannot tell whether it is the same one. For
a loopback callback, use a browser on the computer running Phoenix. Connection
health and sign-in progress are separate: the old connection can keep working
while the new sign-in is pending. **Check sign-in status** does not open consent
or start another request. If the provider tab didn’t open, **Reopen** uses the
same link while it is still current. If this tab has no link, finish in the
original tab if it still has the link or is already at the provider.
Otherwise let the request expire (about 25 minutes) and try again when **Sign in
again** returns. When the attempt ends, Settings checks its exact result. A
missing result does not say whether a save occurred; **Connected** alone does
not confirm it. The provider tab's callback page can be checked separately.
Phoenix does not remove the old login if you
cancel or if the replacement fails before saving, but the provider can revoke,
rotate, or supersede the old authorization or session during sign-in. Phoenix
cannot restore provider-revoked access.

If the provider returns an error before issuing a code, the callback page shows
what it can safely tell you: sign-in was refused, the permissions or app settings
were rejected, browser interaction is required, or the provider reported a
service problem. An unrecognized code stays generic. No code exchange or local
grant replacement ran. Report the displayed message, not the callback URL.

For a legacy login, **Sign in again** uses first-login permission discovery
instead of turning old granted permissions into a new request. It opens no
consent unless the connector supplies an explicit request within the saved
permissions. You do not need to enter scopes. If no supported request is found,
ask the connector administrator what permissions the exact connector and client
can request; do not retry with defaults. Phoenix does not replace the saved
login on refusal. A successful replacement gets a new grant ID and does not
transfer approvals. A verified proxy can opt into the two Google identity
scope equivalences for its exact native slot, issuer, endpoints, and client.
Ordinary admission and consumer pins still compare literal scope strings.
See [provider and broker limits](../../docs/design/mcp-recovery-provider-boundaries.md).

An ordinary 401-driven connection can restore or refresh its saved login after
you add `oauth = true` to the same native slot. Reconnect can contact the provider;
refresh preserves the grant ID but cannot add missing authorization-code exchange
details or provide a fresh exact-save receipt. An inspection saying
`review_required` is not proof of a particular consent. If you need a fresh
receipt for a working slot, do not remove or disconnect it. Use explicit
replacement if the local owner is offered that action.

Phoenix tests the new login privately, then saves it with a **new grant ID**.
Replacing a bound grant requires a fresh refresh token from the provider;
legacy replacement can instead yield an access-only grant that expires. Once the connection is ready,
ordinary chats use the new login. If the callback
reports **Authorization saved; connection not ready**, use **Reload
configuration** to reconnect with the saved login; it is not a failed save.
Old pins and retained selections do not carry over, and no earlier call is
replayed. To restore access, inspect and review the new grant before explicitly
repinning [Ember](../coordinator-extensions/executive.md#ember-native-http-oauth-reference),
a [named Coordinator](../coordinator-extensions/executive.md#named-coordinator-native-http-oauth-reference),
or a [broker client](../mcp-broker/requirements.md#req-mcpb-003-inspect-one-saved-grant-as-local-owner).

Local qualification uses the owner HTTP routes with a loopback OAuth/MCP
provider and separate Settings component tests. It covers an unchanged
comma-bearing scope token over 128 bytes with no configured scopes, denial and
provider revocation, a surplus scope response, failed candidate initialization,
duplicate and superseded callbacks, and explicit repinning after a successful
cutover. A separate start check in the same fixture covers literal and encoded
pre-existing `scope` keys and preservation of unrelated provider query
parameters. A subprocess exits after the saved write while the old tool call
and session retirement are interrupted; restart restores the replacement
without replaying the tool. Separate supervisor and SQLite tests cover the queued
recovery race and failed conditional saves. The existing native and broker pin
regressions also passed. No live provider was tested.

## Automatic HTTP recovery implementation

ADR-240 is accepted following the owner's simplification decision. Local transport
activity must stop before replacement; remote DELETE is one bounded best-effort
attempt and never starts credential recovery. Connection timers are process-local.
Durability for credentials, local credential-removal intent and accepted Slack
work remains unchanged. No database schema changes are introduced.

Implementation validation covers:

| Scenario | Required observation |
|---|---|
| Initial HTTP outage | Recovery reaches ready without a caller, status reader, reload or process restart. |
| DELETE 401/403/404/405/429/5xx | One attempt; local retirement succeeds; no cleanup-only OAuth. |
| Token endpoint throttle or connection throttle | Preserve Retry-After, publish retry status; unchanged reload joins the same deadline. |
| Refresh succeeds, later handshake fails | Reuse the grant; rejected fresh grant requests owned authorization. |
| Rotated grant persistence fails | Retry the retained response without another grant exchange. |
| Reconfiguration/removal races with scheduled recovery | Cancel obsolete retries and reject stale callbacks/completions. |
| Denied/unstartable authorization | Explicit unchanged-config retry retains scope union and challenge independently of old transport. |
| Local credential deletion fails | Keep durable removal intent and finish it on reconstructed startup. |
| Uncertain dispatched one-shot call | Restore service for later operations; never replay the original operation. |
| Slack connection outage | Report current connection state separately from prior scan success. |

The specification-only [review record](../../docs/reviews/2026-11-06-http-recovery-spec-review.md)
records the initial draft and the subsequent simplification. Local qualification evidence
is recorded there: 180 MCP, 54 application Slack, 27 Slack database and 16 UI
regressions pass, along with Clippy, TypeScript, lint, formatting and spec checks. Live fault injection and
production deployment are separate, unperformed gates; process startup alone
cannot establish acceptance or authorize a database-lineage conversion.

## Milestones

The fixed-port local sign-in window is 25 minutes. Callback/status handling
expires stopped listeners, clears their authorization URLs, and retains the
supervisor's reload retry plan. Regression tests cover callbacks after five
minutes, retries within the window, expiry, and removal of dead sign-in links.
This deadline does not alter provider code or token expiry.

This spec set is M0 of the native HTTP MCP build-out. The milestones:

- **M1** (done) -- Extract the `McpTransport` trait; turn `McpServerConfig`
  into a `Stdio | Http` enum. No behavior change (REQ-MCP-002, REQ-MCP-015).
- **M2** (done) -- Streamable HTTP transport substrate with static/no auth
  (REQ-MCP-001, -004, -005, -007, -008). Prerequisite for OAuth, not an
  independent release.
- **M3** (done) -- OAuth 2.1, the value driver. First releasable unit = M2 + M3
  (REQ-MCP-009 .. -013).
- **M4** (done) -- Server-initiated SSE stream + resumability (REQ-MCP-006).
- **M5** (done) -- UI / config / ops polish: connection-failure visibility
  (REQ-MCP-018) and the consolidated OAuth redirect origin (REQ-MCP-020).

## Design Decisions

- **Legacy HTTP+SSE is not implemented natively** (REQ-MCP-019). Streamable HTTP
  only; `mcp-remote` covers legacy servers during their decline.
- **OAuth tokens are stored plaintext in SQLite** (REQ-MCP-012), consistent with
  existing operator-state storage; the database file's on-disk protection is the
  trust boundary.
- **`mcp-remote` is retained as a transition fallback.** Native HTTP does not
  remove the stdio path; an HTTP server can still be configured as
  `npx mcp-remote <url>`.
- **Static auth is not an independent milestone.** It costs nothing on top of
  the M2 transport, but OAuth (M3) is the deliverable users feel.
- **The OAuth redirect origin is derived from the TLS host config, not request
  headers** (REQ-MCP-020). The reachable domain an operator already sets for the
  certificate is the single source of truth for the callback origin, so a
  self-hosted remote deployment needs no separate knob. Deriving from trusted
  config rather than the `Host`/`Forwarded` headers removes the redirect-target
  injection surface, so no trusted-proxy or origin-allowlist machinery exists.
  `PHOENIX_EXTERNAL_URL` overrides for proxy-terminated TLS or manual certs.

## Allium Spec

`mcp.allium` models the supervisor ownership, process-local HTTP recovery episode,
credential transitions and uncertain-dispatch boundary. Scope/challenge plans
belong to the server recovery owner independently of transport retirement.
`HttpSessionDeletedOnShutdown` models attempted remote retirement, not guaranteed
server deletion. Browser-flow failure remains an explicit-action boundary.

Strict cleanup-only authorization, deferred removal authorization, queued
configuration waiting for remote cleanup and the associated UI were removed.
Their regression retirement and replacement coverage are recorded in the review
record. Ordinary epoch/schema fencing, local quiescence, rotating-token persistence,
callback nonce checks and local removal-intent tests remain.
