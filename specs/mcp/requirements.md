# MCP Client -- Requirements

## Background

Phoenix is an MCP (Model Context Protocol) **client**. It connects to MCP
servers, discovers the tools they expose, and surfaces those tools to the
conversation runtime as ordinary Phoenix tools named `{server}__{tool}`.

A server is reached over one of two transports:

- **stdio** -- Phoenix spawns the server as a child process and exchanges
  JSON-RPC 2.0 messages over its stdin/stdout.
- **HTTP (Streamable HTTP)** -- Phoenix is an HTTP client of a server that
  exposes a single MCP endpoint, exchanging the same JSON-RPC 2.0 messages
  over POST (and an optional server→client SSE stream over GET).

The two transports differ only below the JSON-RPC layer: the handshake
(`initialize`), tool discovery (`tools/list`), invocation (`tools/call`), and
server notifications (`notifications/tools/list_changed`) are identical across
both. HTTP additionally carries an authorization concern -- remote servers are
frequently protected by OAuth 2.1 -- which stdio servers never have.

## User Stories

### Story 1: Use a remote OAuth-protected MCP server

As a developer, I want to add a remote MCP server (e.g. an Atlassian, Slack, or
Linear endpoint) by URL and authorize it through my browser once, so that its
tools are available to my agent without standing up a local subprocess bridge
or re-authorizing on every reload.

### Story 2: Use a remote server behind a static token

As a developer with an internal MCP server gated by an API key, I want to
supply that token (or arbitrary headers) in config so the server's tools are
available with no interactive auth.

### Story 3: Trust the connection state

As a developer, I want to see which MCP servers are connected, which need
authorization, and which failed and why, so I can tell a misconfigured server
from one that is merely waiting on me.

---

### REQ-MCP-001: Transport-Tagged Config Discovery

THE SYSTEM SHALL read MCP server definitions from the known config files in a
fixed priority order, merging by server name (first usable definition wins):

1. `[mcp_servers]` in the version 1 Phoenix user `config.toml`
2. `mcpServers` in `~/.claude.json`
3. `mcpServers` in `~/.cursor/mcp.json`
4. `mcpServers` in `.mcp.json` in the Phoenix process working directory
5. `mcpServers` in `~/.config/mcp/mcp.json`

The native TOML table SHALL accept the same server fields and values as the
JSON object, including transport, environment, headers, static authentication,
OAuth settings, and timeouts.

For each server entry THE SYSTEM SHALL select a transport:

- an entry with a `command` field is a **stdio** server
- an entry with `"type": "http"` and a `url` field is an **HTTP** server

Each entry MAY set `timeoutSeconds` to a positive integer to override the
five-minute `tools/call` deadline for that server. A changed timeout SHALL take
effect through config reload reconciliation like any other server config change.

WHERE an entry declares neither a usable `command` nor an HTTP `url`
THE SYSTEM SHALL skip it and record the reason at `debug` level in a JSON source.
An unusable native entry SHALL reject the MCP configuration load.

WHEN validating the user config file without starting Phoenix
THE SYSTEM SHALL apply the same native MCP validation as startup and reload.

Coordinator extension servers use the same entry validation but come only from
operator-owned roots; see [`../coordinator-extensions/requirements.md`](../coordinator-extensions/requirements.md).

**Rationale:** The config schema already distinguishes transports via `type`
and `command`/`url`. Discovery is the single place transport selection happens,
so the rest of the system is transport-agnostic above the JSON-RPC layer.

---

### REQ-MCP-002: Transport-Agnostic JSON-RPC Protocol

THE SYSTEM SHALL drive every server through the same protocol sequence
regardless of transport:

- `initialize` handshake advertising client capabilities and protocol version,
  followed by the `notifications/initialized` notification
- `tools/list` with cursor-based pagination to discover tools
- `tools/call` to invoke a tool, extracting text content blocks and honoring
  the result-level `isError` flag
- inbound `notifications/tools/list_changed`, which marks the server's tool
  list stale for refresh

**Rationale:** The protocol is identical across transports. Modeling it once,
above a transport boundary, keeps stdio and HTTP from diverging in handshake,
pagination, or error handling.

---

### REQ-MCP-003: Stdio Transport

WHERE a server is stdio
THE SYSTEM SHALL spawn it as a child process with piped stdin/stdout/stderr,
drain stderr to logs, detect process exit, and respawn-and-reinitialize on a
crash-like I/O failure before retrying an ordinary replay-eligible failed call once.

WHEN a durable external-delivery caller selects single-attempt execution,
THE SYSTEM SHALL preserve ready-state and discovered-schema validation but SHALL NOT replay a dispatched call after a transport or authentication failure. The caller SHALL receive the failure so it can retain uncertain delivery evidence; connection recovery for later calls SHALL remain available.

WHEN that caller's response deadline expires, THE SYSTEM SHALL retain the eventual classified cancellation outcome for connection recovery without extending the caller's deadline or replaying its operation. Only cancellation evidence requiring transport reestablishment SHALL trigger that recovery; a queued cancellation or cancellation-safe transport SHALL NOT cause unnecessary replacement.

**Rationale:** A local subprocess can crash; transparent respawn keeps its
tools usable without operator intervention. Stderr drain prevents the child
blocking on a full pipe.

---

### REQ-MCP-004: Streamable HTTP Transport

WHERE a server is HTTP
THE SYSTEM SHALL POST JSON-RPC requests to the server's MCP endpoint with an
`Accept` header listing both `application/json` and `text/event-stream`, and
accept a response that is **either** `application/json` (a single JSON-RPC
reply) **or** `text/event-stream` (a sequence of JSON-RPC messages delivered as
SSE events), parsing both into the same JSON-RPC result.

THE SYSTEM SHALL send the negotiated `MCP-Protocol-Version` header on every
request after the `initialize` response.

WHEN the client POSTs a JSON-RPC **notification** (e.g.
`notifications/initialized`)
THE SYSTEM SHALL treat an HTTP `202 Accepted` with an empty body as success,
not as a parse failure -- a conforming server acknowledges an accepted
notification with `202` and no JSON-RPC body.

**Rationale:** The Streamable HTTP transport lets a server answer a single POST
with either a unary reply or a stream. The client advertises both shapes via
`Accept` so a conformant server or gateway can choose framing rather than
rejecting the request; a client that handles only one shape fails against
servers that choose the other. Notifications carry no response payload, so a
client that insists on a JSON/SSE body would treat the `202` ack as a failure
and never finish initialization.

---

### REQ-MCP-005: HTTP Session Lifecycle

WHEN an HTTP server returns an `Mcp-Session-Id` header on the `initialize`
response
THE SYSTEM SHALL include that session id on the `Mcp-Session-Id` header of every
subsequent request to that server
AND stop local serving transport activity before publication of its replacement or shutdown.

WHEN retiring a known remote HTTP session, THE SYSTEM SHALL attempt DELETE at
most once with a timeout no greater than five seconds, using already available
credentials. Success and 404 mean the session is absent; 405 means remote
termination is unsupported. Other responses, network failure and timeout SHALL
be logged as unconfirmed remote cleanup, without blocking reconnection,
reconfiguration, local credential removal or process shutdown. An expired or
unavailable credential MAY skip that attempt. THE SYSTEM SHALL NOT refresh a
grant, request authorization or retain a retry job solely for remote deletion.

An unpublished validation candidate under REQ-MCP-022 SHALL stop local activity
and discard its remote session identity without DELETE; it cannot establish that
remote cleanup would leave the serving session unaffected.

THE SYSTEM SHALL retire the local session identity after that attempt or skip.
Remote state MAY remain until server-managed cleanup; its lifetime and successful
remote cancellation SHALL NOT be guaranteed. Already dispatched operations retain
their ordinary confirmed/failed/uncertain outcome and replay policy.

WHEN a non-DELETE request to a session-bearing server returns HTTP 404
THE SYSTEM SHALL treat the session as expired and re-initialize before any retry
permitted by the caller's execution policy under REQ-MCP-003. Session expiry SHALL
NOT authorize replay of a dispatched single-attempt operation.
An idle server-initiated GET stream reporting this expiry SHALL wake the existing
connection recovery owner without requiring a tool call, definitions read, reload
or status request. A retired connection's signal SHALL NOT recover its replacement.

WHEN session DELETE returns HTTP 404, THE SYSTEM SHALL treat that session as
already absent and finish cleanup without re-initializing it.

**Rationale:** Session id binds a sequence of requests to server-side state. A
404 is the protocol's signal that the session is gone; silently failing the
call instead of re-initializing would surface as a spurious tool error.

---

### REQ-MCP-006: Server-Initiated Stream and Resumability

WHERE a server is HTTP and supports it
THE SYSTEM SHALL open a server→client SSE stream via GET, with an
`Accept: text/event-stream` header, to receive server-initiated messages,
notably `notifications/tools/list_changed`
AND, on a dropped stream, reconnect supplying the last received event id via
`Last-Event-ID` so the server can replay missed messages.

**Rationale:** Without the GET stream, `tools/list_changed` from an HTTP server
never arrives and the tool list goes stale. The `Accept: text/event-stream`
header is required for the GET; a conforming server or intermediary may reject a
GET that omits it. Resumability avoids losing notifications across a transient
disconnect.

---

### REQ-MCP-007: HTTP Connection Recovery

WHEN an HTTP request fails with a transport error (connection reset, timeout)
THE SYSTEM SHALL retry the connection rather than treating the server as
permanently failed, distinct from the stdio respawn path which restarts a
process.

WHEN a configured HTTP connection cannot finish establishment or recovery because
of a transient network, handshake, token-refresh or recovered-token
persistence failure, THE SYSTEM SHALL retain one recovery owner and retry without
requiring a tool invocation, status-page visit, manual reload or Phoenix restart.
This includes initial connection. A recovery owner SHALL NOT make a replacement callable
before old local transport activity is stopped, including in-flight POST exchanges
and notifications. A retired transport SHALL admit no new exchanges. Stopping a
local exchange SHALL NOT assert remote cancellation or authorize replay outside
the caller's existing policy. Remote DELETE is best effort.

Automatic retries SHALL cover connection loss, network timeouts, HTTP 408,
HTTP 429, and HTTP 500/502/503/504 during those lifecycle operations. Invalid
configuration, unsupported protocol, certificate verification failure,
authorization rejection and failure to quiesce local transport activity SHALL NOT
be classified as transient network failures. Tool-level errors SHALL NOT by
themselves start a connection retry loop. Authentication and scope challenges
SHALL instead follow REQ-MCP-012 where applicable.

THE SYSTEM SHALL schedule failed-attempt retries with exponential delays starting
at five seconds and capped at sixty seconds, with nonnegative jitter of at most
twenty percent inside that cap. A valid server-directed retry deadline SHALL be
a lower bound even when it exceeds that
cap. A deadline in the past SHALL NOT delay recovery; a missing or malformed
deadline SHALL use ordinary backoff. HTTP delay-seconds and HTTP-date forms
SHALL both be recognized. Each lifecycle network operation SHALL retain its
transport timeout and cancellation boundary. An unchanged reload or another caller SHALL use the same
recovery owner rather than bypass its deadline or create another retry worker.
A caller encountering a scheduled background retry SHALL receive current
unavailability instead of waiting through that timer; background recovery SHALL
continue independently without replaying that caller's operation. The admitted
invocation's configured tool timeout SHALL bound readiness, active recovery and
any replay together; expiration SHALL cancel only that invocation, retaining
owned connection recovery and any active browser authorization for later calls.
Successful connection SHALL end recovery and reset its backoff.

A retry SHALL resume the first unfinished lifecycle step. If replacement
initialization created a session before the handshake failed, that session SHALL
also receive best-effort retirement before another replacement is initialized. While awaiting an
owned browser authorization, THE SYSTEM SHALL wait for that flow rather than
schedule connection attempts. Transient initial OAuth metadata discovery before
publication of a browser flow SHALL use the same automatic connection retry
policy and preserve server-directed retry delays. Denial, expiry, permanent
metadata failure, client-registration or local callback setup failure, and failed
setup of an owned re-authorization attempt SHALL
retain an actionable failure until explicit retry.

Recovery attempts SHALL preserve structured failure category, lifecycle phase,
authorization challenge and server-directed retry deadline until the next action
has been selected. Human-readable error text SHALL NOT determine retry policy.
Every asynchronous completion SHALL verify its recovery ownership before changing
credentials, publishing authorization or exposing tools. Configuration changes,
removal and shutdown SHALL supersede or transfer ownership through their existing
lifecycle contracts; obsolete retries SHALL NOT reconnect removed configuration.

This automatic connection/handshake retry guarantee applies to establishing or
restoring configured HTTP connections. It SHALL NOT add automatic removal retries,
stdio restart loops, process restarts or durable retry schedules. Local credential-removal durability remains governed by REQ-MCP-012. A Phoenix
restart SHALL reconstruct connections from configuration and stored credentials;
it SHALL NOT restore volatile HTTP sessions or retry timers.

Connection recovery SHALL NOT extend an originating tool call's deadline, convert
an uncertain result into success, or add operation replay beyond REQ-MCP-003.

**Rationale:** HTTP has no process to respawn; recovery is reconnection. The
recovery trigger and mechanism differ from stdio and must not be conflated.

---

### REQ-MCP-008: Static Token / Header Authentication

WHERE an HTTP server config supplies an explicit auth credential -- a bearer
token or one or more designated auth headers (e.g. an API-key header)
THE SYSTEM SHALL attach it to every request to that server, and treat a 401
against it as a hard failure rather than entering the OAuth flow.

Generic non-auth headers (an org id, a beta flag) are NOT an auth credential:
they are attached under any scheme and SHALL NOT classify the server as static
or preempt OAuth discovery.

**Rationale:** Many internal and enterprise servers gate access with a static
API key rather than OAuth. This auth scheme falls out of the transport's header
plumbing and requires no interactive flow. Conflating a generic header with an
auth credential would route an OAuth server that merely needs an org header down
the static-rejected path instead of the OAuth flow.

---

### REQ-MCP-009: OAuth 2.1 Authorization Discovery

WHEN an HTTP request returns HTTP 401 with a `WWW-Authenticate` header
THE SYSTEM SHALL discover the authorization server by:

- locating the **Protected Resource Metadata** (RFC 9728): the
  `resource_metadata` URI from the `WWW-Authenticate` challenge when present,
  otherwise the well-known PRM document at both the endpoint path and the host
  root, to learn the protected resource's authorization server(s)
- fetching the **Authorization Server Metadata** via both OAuth Authorization
  Server Metadata (RFC 8414, `.well-known/oauth-authorization-server`) and
  OpenID Connect Discovery (`.well-known/openid-configuration`) well-known
  endpoints, to learn the authorization, token, and registration endpoints

When an authorization server is located via the protected resource's advertised
`authorization_servers` list, THE SYSTEM SHALL accept the fetched metadata's
self-declared `issuer` as authoritative even when it differs from the URL the
metadata was fetched from, and SHALL use that declared issuer as the
registration key and flow issuer. THE SYSTEM SHALL reject metadata that
declares no issuer. An authorization server named directly (a pre-configured
issuer, not reached through a resource's advertised list) SHALL be held to
exact issuer equality (RFC 8414 §3.3).

**Rationale:** OAuth 2.1 for MCP is discovery-driven; the client is not
pre-configured with endpoints. A 401 is the entry point. A server may signal
its metadata via `resource_metadata` or rely on the well-known locations, and
its authorization server may expose only OIDC discovery -- a conformant client
handles all of these rather than assuming one. RFC 8414 §3.3 requires the
advertised issuer to equal the metadata URL, a mix-up defense for a
directly-named issuer; but a provider may legitimately serve its authorization
server metadata from the resource host while issuing under a parent domain. The
resource's own advertised `authorization_servers` list is a trusted hop -- the
resource already determines where tokens are sent -- so the metadata's declared
issuer is accepted there. The `iss` callback check (REQ-MCP-011) remains the
mix-up defense at code-exchange time, against that declared issuer.

---

### REQ-MCP-010: Client Identity Acquisition

THE SYSTEM SHALL obtain a client identity for the authorization server,
preferring in order:

- a cached client registration previously obtained for that authorization
  server
- a pre-configured **public** client supplied in config: a `clientId` only. The
  authorization server is not named in config; once discovery resolves its
  issuer, the pre-configured client is seeded as the registration under that
  issuer, authenticating at the token endpoint with no client secret (PKCE
  alone).
- a Client ID Metadata Document, where the authorization server supports it
- Dynamic Client Registration (RFC 7591) as the fallback, where the
  authorization server advertises a registration endpoint

A newly obtained registration is persisted and reused across sessions. The
system shares an issuer-wide registration among MCP servers using that issuer.
For dynamic registration with an explicit loopback URL, it shares registrations
only among MCP servers using the same issuer and exact callback URL.

WHERE a native user HTTP server in `config.toml` supplies the boolean
`oauth.requireSignIn = true` together with a public `oauth.clientId`, THE SYSTEM
SHALL use that public client and SHALL initiate discovery without first probing
`initialize`, listing tools, or invoking a tool if the slot has no usable grant.
It SHALL present authorization through the existing MCP Connections sign-in
link. It SHALL reject this opt-in on native stdio or static-auth entries or
without a public client ID, and SHALL reject a non-boolean setting. Imported
configuration SHALL NOT opt into this behavior. Omission and `false` preserve
the ordinary connection path.

**Rationale:** The MCP authorization model prefers pre-registered or
metadata-document client identity and treats DCR as the fallback. Keying the
registration by the authorization server -- not the MCP server -- lets multiple
resources behind one authorization server share a single client identity. The
pre-configured client matches the config shape operators already use for the
same servers in other MCP clients, so a server with a pre-registered app (no
DCR) needs only its `clientId` in config. THE SYSTEM SHALL NOT accept or store a
pre-configured client secret: the flow is OAuth 2.1 authorization-code with
PKCE, which authenticates a public client without one, and keeping a long-lived
app credential out of the system removes it as something to protect. A server
that mandates confidential client authentication for a pre-configured client is
out of scope.

---

### REQ-MCP-011: Authorization Code Flow with PKCE

THE SYSTEM SHALL complete the OAuth 2.1 authorization code flow with PKCE:
verify the authorization server advertises `code_challenge_methods_supported`
(and refuse to proceed if it does not), generate a code verifier/challenge,
generate an unguessable `state` value bound to the pending server, surface the
authorization URL for the user to open in a browser, receive the redirect on a
local callback, reject the callback unless its `state` matches the pending flow
**and** -- when the authorization server returns an `iss` parameter or
advertises `authorization_response_iss_parameter_supported` -- its `iss`
matches the issuer of the validated authorization-server metadata, and only
then exchange the code (plus verifier) for an access token at the token
endpoint.

WHEN sign-in fails at the OAuth callback, THE SYSTEM SHALL report the failure
stage using fixed diagnostics: malformed redirect, unmatched state, missing or
mismatched issuer, transport failure, token endpoint rejection, unusable token
response, grant validation, or persistence. For an authorization-error redirect,
Phoenix SHALL validate the state and issuer before showing a fixed message for
recognized error codes: refusal, rejected permissions, client registration,
request settings, required browser interaction, or provider service failure.
It SHALL use a generic message for unknown codes. For token endpoint rejections,
Phoenix SHALL report the HTTP status class and MAY classify a bounded error
response using an allowlist of OAuth error codes and exact known conditions.
The diagnostic SHALL NOT include callback values, URLs, credentials, or raw
provider response fields. A failed callback SHALL NOT resolve or alter a
replacement or unrelated pending flow.

THE SYSTEM SHALL include the MCP server's canonical URI as the `resource`
parameter (RFC 8707 Resource Indicators) on both the authorization request and
the token request, so the issued token is audience-bound to that server.

WHERE an OAuth server config supplies a whitespace-delimited `scopes` string
THE SYSTEM SHALL normalize and deduplicate that configured set and request it
on the initial authorization. Challenge-required scopes SHALL be unioned with
configured scopes. WHERE neither configured nor challenge-required scopes are
present, THE SYSTEM SHALL request the protected resource metadata's advertised
scope set as the fallback. Any prior grants carried into re-authorization SHALL
be unioned with that resulting set. Owner-requested replacement of a ready
native login uses the narrower scope policy in REQ-MCP-022 instead.

THE SYSTEM SHALL perform this flow natively, without delegating to an external
process such as `mcp-remote`.

**Rationale:** PKCE is mandatory under OAuth 2.1; a server that omits
`code_challenge_methods_supported` cannot be used safely, so the client refuses
before the browser round trip rather than failing after it. The `state` nonce
binds the redirect to the flow that started it: without it, a code injected by
another tab, process, or pending server could be exchanged and its token
persisted under the wrong MCP server. The `iss` check defends against
authorization-server mix-up: a `state`-valid callback delivered from a
different authorization server is rejected before the code reaches the token
endpoint. Resource Indicators bind the token's
audience to the MCP server, which compliant authorization and resource servers
require. An explicit scope set is necessary for providers whose application
registration and authorization endpoint require the client to name its initial
permissions; challenge and prior-grant unions prevent that configured baseline
from suppressing resource-required permissions or losing access during step-up.
Metadata remains the fallback so discovery-driven servers need no redundant
configuration. Performing the flow natively removes the npm/subprocess
dependency and the browser-popup-on-every-reload behavior of the external
bridge.

---

### REQ-MCP-012: Token Storage, Refresh, Invalidation, and Step-Up

THE SYSTEM SHALL persist OAuth access tokens, refresh tokens, and expiry to the
database, bound to the MCP server's canonical resource URI
AND attach the access token as an `Authorization: Bearer` header on **every**
HTTP request to that server -- `initialize` and its retries, `tools/*`, the GET
stream, and the session `DELETE`
AND, on startup and on reload, load a stored token that is unexpired **or**
still carries a refresh token, and resume the connection from it -- attaching an
unexpired access token to the `initialize` handshake, or taking the silent
refresh path on the first 401 when the access token has expired offline -- in
neither case re-prompting the user, and **only when** its bound resource URI
still matches the server's configured URI; a changed URL (or authorization
server) discards the stored token instead of sending it to the new endpoint. A
fully dead token (expired with no refresh token) is discarded unless retained
only for owner replacement under REQ-MCP-022
AND preserve the saved expiry in the restored bearer for eligibility checks, without changing
whether an optional OAuth connection waits for a 401 before attempting refresh
AND, on expiry or a post-authorization 401, refresh using the refresh token,
persisting any rotated refresh token the server returns; a successful grant
whose local store write fails SHALL retain its response and retry persistence
without repeating the grant with the replaced refresh token
AND, when refresh is definitively rejected, discard the stored token and return the server to an
unauthorized state requiring a new authorization
AND, when a tool call returns HTTP 403 `insufficient_scope` with a
`WWW-Authenticate` challenge, re-authorize requesting the **union** of the
previously granted scopes and the newly challenged scope, then retry, rather
than surfacing a permanent tool failure.

For an `oauth.requireSignIn = true` slot, a usable grant SHALL match the
canonical resource, the configured public client and all configured scopes.
THE SYSTEM SHALL refresh an eligible expired grant before starting the HTTP
handshake; it SHALL NOT fall back to an anonymous or static-auth request when
there is no usable bearer, including on a credential-store failure. It SHALL
publish ready and expose the catalog only after an authenticated handshake.
Recovery SHALL prepare subsequent calls without replaying a failed invocation
for this slot. This opt-in does not grant any additional tool access to Ember.

Each saved authorization grant SHALL carry a distinct, opaque, non-secret
`grant_id`. Saving a new authorization-code grant SHALL replace the saved slot
with a new ID even when the resource and scopes are unchanged. For ready legacy
login replacement, a successful exchange alone does not authorize a save
(REQ-MCP-022). A successful refresh SHALL keep the grant's ID, including when
either token rotates. Writes
of refreshed credentials SHALL be conditional on that predecessor grant still
occupying the slot; late refresh results SHALL NOT restore a deleted row or
overwrite a replacement. A retained refresh response SHALL carry its predecessor
ID and SHALL be discarded when that grant no longer occupies the slot.

WHEN an approved broker acquisition needs an expired grant renewed
THE SYSTEM SHALL route it to the existing OAuth manager as specified in
[REQ-MCPB-009](../mcp-broker/requirements.md#req-mcpb-009-renew-only-the-expired-approved-grant-on-acquisition).
During the save-and-install handoff, the ready supervisor SHALL prevent new dispatch with the
predecessor bearer. It SHALL install a validated rotation on the same actor and advance the serving
epoch, or retire the predecessor without authenticated cleanup if the saved rotation cannot serve.
A failed save may restore admission only when the saved predecessor still matches. A response or
recovery claim from before the new epoch SHALL NOT refresh the new credential or replay its call.
Idle session reset observation SHALL continue for the serving transport; a reset attributed to a
superseded bearer SHALL NOT recover the newly installed bearer. A rejection during temporary
suspension applies if it came from the exact installed bearer, and suspension alone SHALL NOT
terminate the GET retry loop. Broker visibility of a saved rotation is separately fenced until its
exact saved row and registration are accepted after installation.

WHEN a forward schema migration adds grant IDs to saved OAuth rows,
THE SYSTEM SHALL assign a distinct ID to each existing row AND preserve its
credentials, resource, scopes, expiry, registration binding, and any pending
removal. A grant ID identifies a saved authorization lineage, not a verified
upstream account, issuer, or original configuration.

OAuth recovery SHALL stop the old transport's local activity before replacing
it. Remote session deletion SHALL follow REQ-MCP-005's best-effort contract;
DELETE failure SHALL NOT retain a cleanup workflow, block replacement, refresh a
grant or request additional authorization solely for deletion.

Configuration supersession SHALL fence token persistence, token invalidation and
authorization-flow publication, including background refresh retries. A changed
resource or client identity SHALL invalidate incompatible credentials before the
replacement connects. Late completions SHALL NOT restore a removed grant or
publish tools for superseded configuration. Invocation schema and original
configuration binding SHALL remain intact through ordinary replay-eligible recovery.

A fresh, unexpired grant rejected for the same authorization challenge during
replacement handshake SHALL request owned browser
authorization with its discovery challenge and complete required scope union
rather than repeatedly refresh. A retry delayed by a temporary replacement-handshake
failure SHALL reevaluate expiry and scope/resource challenges before choosing
refresh or browser authorization. A denied, expired or unstartable browser flow
SHALL clear its pending URL, retain its cause and permit explicit retry. Failure
to stop local transport activity SHALL remain visible and prevent replacement;
best-effort remote cleanup SHALL NOT mask that local failure.

Removal intent SHALL be persisted before deleting locally stored credentials.
Credential deletion and intent completion SHALL commit atomically. Failed local
deletion SHALL remain visible and retryable through startup/reload for names still
absent from configuration; re-adding a name SHALL cancel removal intent before
reconnecting. Removal SHALL cancel obsolete connection/authorization work and SHALL
NOT refresh or request a grant solely to terminate a remote session. Existing
registrations shared by other resources SHALL remain intact. This durability
covers local credential-removal intent, not remote sessions or reconnect timers.

After successful refresh, transient credential persistence or replacement-handshake
failure SHALL resume the unfinished step without repeating a rotating-grant
exchange solely because a later step failed. A subsequent expiry or a new
credential rejection MAY require normal OAuth recovery. Permanent configuration,
certificate and protocol failures SHALL require explicit correction.

**Rationale:** The whole value of native OAuth is silent reconnect. Tokens
survive restarts; the stored token must be loaded and attached to the very
first handshake or every restart degrades into a fresh browser authorization,
defeating authorize-once. A token is audience-bound to one resource, so reusing
it merely because the config kept the same display name -- after the URL changed
-- would leak a credential to a different endpoint; the binding makes reuse
conditional on the resource matching. A rotating server may issue a replacement
refresh token on each refresh; dropping it forces a needless re-authorization.
The access token must ride every request or protected servers reject calls
despite a successful authorization. A rejected refresh must discard the stale
token so it cannot be reused or duplicated, and is the condition that re-prompts
the user. A `403 insufficient_scope` is a step-up request, not a terminal error;
it must request the union of prior and challenged scopes, or fixing one
scope-gated tool would silently drop another's access and bounce the user
through repeated re-authorization.

#### OAuth scope evidence

WHEN saving a new OAuth grant from a code exchange, THE SYSTEM SHALL record
bounded, versioned evidence of what the outgoing request contained: explicit
scope, deliberate omission, or unproven. The evidence SHALL distinguish the
inputs to scope selection from what the provider granted. An empty planned set
alone SHALL NOT establish omission. Historical rows have unknown request evidence.

WHEN saving an exchange or rotation, THE SYSTEM SHALL update issued scope
evidence atomically with the grant write. A well-formed, unambiguous reported
set is distinct from inherited permissions. An omitted scope MAY inherit the
known explicit request on exchange or the immediate proven predecessor on a
same-target refresh with unchanged scopes. Malformed, ambiguous, or unavailable
evidence is unproven; a subsequent omission SHALL NOT recover earlier proof.
Refresh SHALL NOT change original request evidence. Superseded writes SHALL NOT
modify any evidence.

Evidence is observational; it SHALL NOT change acceptance, dispatch, approval,
provider syntax or account verification. Diagnostic summaries SHALL NOT expose
raw scope values, authorization URLs, callback values or credentials. Model-facing
operator SQL SHALL NOT expose the new exact request text. This does not change
existing access to saved grant metadata.

---

### REQ-MCP-013: Authorization Status Surfaced to the UI

THE SYSTEM SHALL expose, per server, whether it is connected, awaiting
authorization (with the authorization URL),
or failed (with the error), via
`GET /api/mcp/status`.

While automatic recovery is active, status SHALL identify connection recovery,
its most recent failure and next scheduled retry time
when waiting. A pending authorization URL SHALL appear only in the intended
structured status field for an active owned authorization flow. Authorization
URLs and their embedded state, authorization codes, PKCE verifiers, access or
refresh tokens SHALL NOT appear in logs, error strings, model-visible tool
output or diagnostic text. A transient connection failure SHALL NOT be presented
as a request to sign in. Successful recovery SHALL clear its failure and retry
status. These diagnostics SHALL NOT expose credentials, session identifiers or
raw authorization headers, and SHALL NOT require persisted retry history.

A direct owner-authenticated request MAY use the exact query
`GET /api/mcp/status?ember_grant=<URL-encoded-native-server-name>` to inspect one
native user HTTP OAuth slot for a Coordinator's explicit pinning workflow in
[REQ-CEXT-010](../coordinator-extensions/requirements.md) — Ember's reference
and a named Coordinator's reference. This branch SHALL
require a same-host, direct, non-forwarded request in addition to owner
authentication, accept only an inspection selector with an exact server name
valid for the requesting activation, and return `Cache-Control: no-store`.
An eligible slot SHALL return only
`{"status":"review_required","grant_id":"<opaque non-secret grant ID>"}`;
otherwise it SHALL return `{"status":"not_eligible","reason":"<bounded reason>"}`.
For an otherwise eligible slot whose installed grant lacks a recorded refresh
target, the reason SHALL be `native_oauth_reauthorization_required` and the
response SHALL NOT include the legacy grant ID. The inspection SHALL NOT return
the authorization URL, tokens, client secrets, account data, endpoint or scopes.
This is metadata-only inspection, not account attestation or
approval; it SHALL NOT require a configured or running MCP broker. Requests
without an inspection selector SHALL return ordinary MCP status, including the
optional `can_reauthorize` field defined in REQ-MCP-022. The broker inspection
projection SHALL remain separate. Captured request URLs SHALL redact the
`ember_grant` value.

A direct, credential-authenticated same-host owner MAY check a single local
operation using `consumer_slot` and `consumer_tool` on the status endpoint.
An optional `consumer_product` selects an enabled named Coordinator's exact
persisted product; absence selects ordinary chat, including its configured
Ember sharing. This check SHALL be no-store, reject mixed inspection selectors,
and use only saved grant metadata, the active selection and cached serving
state. It SHALL NOT fetch tools, contact a provider, renew, start consent,
change approval, or report provider success or result quality. It SHALL return
only a bounded status, fixed guidance, and separately observed saved expiry.
Broker clients continue to check their own binding through the broker.

**Rationale:** A server blocked on authorization must be distinguishable from
one that failed to connect and from one that is healthy. The authorization URL
is surfaced as structured data, not scraped from a subprocess's stderr.

THE SYSTEM SHALL provide the owner an MCP connections page from Settings on
both desktop and mobile, without requiring an open conversation. The page
SHALL distinguish a failed status read from an empty configuration and SHALL
provide status refresh separately from configuration reload.
The page SHALL report whether a server is enabled independently of its
connection state. WHEN a server fails to connect or is recovering, the page
SHALL show actionable Phoenix-authored guidance without displaying raw provider
diagnostics.

WHEN a server presents an active HTTP OAuth sign-in link, the page SHALL
let the owner initiate sign-in and verify completion from current connection
status. For a loopback callback, the page SHALL identify the computer running
Phoenix as the device on which to open the browser. Signing in SHALL NOT grant
Ember access or toggle conversation tool availability.

---

### REQ-MCP-014: Tool Exposure and Live Resolution

THE SYSTEM SHALL expose each connected, enabled server's admitted tools to the
conversation runtime under the name `{server}__{tool}`, subject to the
per-Coordinator policy in [REQ-CEXT-004/009](../coordinator-extensions/requirements.md)
AND resolve tool definitions live from the manager at LLM-request time, so that
servers finishing connection (or arriving via reload) after a conversation
starts still contribute their tools.

WHEN an invocation carries its admitted tool schema
THE SYSTEM SHALL select and bind one live server supervisor at MCP invocation admission
AND SHALL check that schema against the serving connection's definition immediately before sending each call, including recovery retries
AND SHALL return an unavailable error without sending the call if the definition is absent or changed.

**Rationale:** Snapshotting tools at conversation start makes late-connecting or
reloaded servers invisible. Live resolution keeps the tool list correct without
restarting conversations.

---

### REQ-MCP-015: Config Reload Reconciliation

WHEN MCP config is reloaded
THE SYSTEM SHALL reconcile the running set against the new config: connect added
servers, disconnect removed servers, restart servers whose config changed, and
leave unchanged servers untouched
AND report the per-server outcome (added / removed / restarted / unchanged / failed).

WHEN the native configuration cannot be read, parsed, or classified
THE SYSTEM SHALL report the error and retain the current MCP connections,
configuration, and credentials.

WHEN an equivalent server definition moves between config sources
THE SYSTEM SHALL treat it as unchanged.
Local credential-removal failures SHALL remain visible and retryable without
starting remote cleanup authorization. Changed configurations SHALL supersede
obsolete retries; unchanged configurations in automatic recovery SHALL retain
their existing owner and retry deadline.

**Rationale:** Reload must not tear down healthy connections. Reconciliation
applies the minimum change and reports what happened so the operator sees the
effect of an edit.

---

### REQ-MCP-016: Per-Server Enable/Disable

THE SYSTEM SHALL let a server be disabled so its tools are excluded from
conversations while its connection is retained for instant re-enable
AND persist the disabled set across restarts.

**Rationale:** A user may want to silence a redundant server (e.g. a browser
MCP when Phoenix has built-in browser tools) without losing the connection or
re-authorizing on re-enable.

---

### REQ-MCP-017: Tool Call Cancellation and Error Surfacing

WHEN a `tools/call` is cancelled
THE SYSTEM SHALL not reuse a potentially partial or abandoned stdio exchange:
the stdio transport SHALL reject queued requests and be replaced before serving
another call.

WHEN a server reports a tool error or the call fails
THE SYSTEM SHALL surface it as a tool error to the conversation, not a success.

**Rationale:** Reusing a stream after dropping a partial JSON-RPC write or
abandoning its response desynchronizes request/response framing. Discarding the
transport makes the incomplete stream unreachable. Reporting a failed call as success is the
wrong-state bug class the `ToolOutput` enum exists to prevent.

---

### REQ-MCP-018: Connection Failure Visibility

WHEN a server fails to connect or authorize
THE SYSTEM SHALL retain the failed entry with its error in `GET /api/mcp/status`
rather than dropping it silently
AND clear the error on a successful reconnect.

**Rationale:** A server that vanishes from the status response is
indistinguishable from one that was never configured. Retaining the failure
with its cause is what makes the reload-to-retry loop legible.

---

### REQ-MCP-019: Legacy HTTP+SSE Not Natively Supported

THE SYSTEM SHALL NOT implement the deprecated two-endpoint HTTP+SSE transport
(2024-11-05) natively. Servers speaking only that transport remain reachable by
configuring the `mcp-remote` bridge as a stdio server.

**Rationale:** The Streamable HTTP transport supersedes HTTP+SSE. Native support
for both doubles the HTTP surface for a shrinking set of legacy servers; the
stdio bridge already covers them during their decline.

---

### REQ-MCP-020: OAuth Redirect Origin Resolution

THE SYSTEM SHALL resolve the OAuth callback redirect URI from a single canonical
external origin: an explicit operator override when configured, otherwise the
origin composed from the connection scheme (TLS presence), the reachable host the
operator configures for the TLS certificate, and the bound port.

WHERE no reachable host is configured and the server is bound to all interfaces,
THE SYSTEM SHALL resolve the origin to loopback AND record that the callback is
unreachable from another machine, so the operator can supply the reachable name
rather than discovering a broken authorization round trip only after opening the
authorization URL.

THE SYSTEM SHALL NOT derive the redirect origin from request-controlled headers
(`Host`, `Forwarded`), so a forged header cannot redirect an authorization code
to an attacker-chosen destination.

WHERE a pre-configured public client supplies `oauth.callbackPort`, THE SYSTEM
SHALL use `http://localhost:<port>/callback` as its loopback redirect URI.

WHERE an OAuth server config supplies `oauth.callbackUrl`, THE SYSTEM
SHALL use that exact URI as its loopback redirect URI. The URI SHALL use HTTP,
name `localhost`, `127.0.0.1`, or `[::1]`, and resolve to a nonzero port. It SHALL
contain no credentials, query, fragment, whitespace, control characters, or
backslashes.
The path MAY be `/` or an application-specific callback path.

THE SYSTEM SHALL reject a server entry that supplies both callback settings
or an invalid callback URL. It SHALL NOT silently substitute another callback
for an invalid setting.

WHERE the config supplies `oauth.callbackUrl` without a client ID, THE SYSTEM
SHALL use that exact URI for dynamic client registration. THE SYSTEM SHALL
reuse a cached registration only if its recorded redirect URI exactly matches
and SHALL surface registration failure if no matching client can be acquired.
THE SYSTEM SHALL retain that registration for the resulting token grant and use
it for later refreshes without replacing registrations used by other grants.
Upgrade SHALL preserve existing OAuth registrations and token grants.
If the registration response reports redirect URIs, the list SHALL include
the exact configured URI before Phoenix offers sign-in.

The same redirect resolution and loopback listener rules SHALL apply when
first-sign-in discovery is initiated without an HTTP challenge.

WHERE a client supplies a loopback callback, THE SYSTEM SHALL use that exact
redirect URI in both authorization and code exchange and bind a listener on
its port that bounces each received callback to its real callback route.
THE SYSTEM SHALL bind the
listener before surfacing the authorization URL and fail the flow if the callback
address cannot be bound, so a sign-in URL is never published when its callback
could not be received. Listeners SHALL bind loopback only: both IP families for
`localhost`, and the specified address family for an IP literal. They SHALL accept
callbacks until the flow resolves or the 25-minute local sign-in window expires
(a failed exchange leaves the flow retryable within that window).
A callback accepted before that deadline with exactly one matching state nonce
SHALL retain a bounded thirty-second completion grace for its redirect to Phoenix.
The grace SHALL NOT accept new loopback connections or be extended by unrelated
requests.
Transient callback accept failures SHALL retain the bound sockets and retry
with bounded backoff within the original window, without extending it.
Status and
callback handling SHALL clear authorization URLs whose loopback listener has
stopped and surface a retryable sign-in failure, rather than leave a dead link
visible. This local deadline SHALL NOT extend provider code or token expiry.
A prior listener
for the same server SHALL be cancelled and its port released before a new flow
binds it. A malformed `callbackPort` (non-integer, zero, or out of range)
SHALL make the server config unusable rather than silently falling back to a
redirect the app will reject.

**Rationale:** The redirect URI must name an origin the operator's browser can
reach and that routes back to this instance; the reachable domain already chosen
for the certificate is exactly that origin, so binding the two removes a
redundant, divergence-prone knob. A redirect target taken from a request header
is attacker-influenceable in a way the `state` nonce and `iss` check do not
defend -- they bind the callback to its flow and its authorization server, not
its destination -- so the origin is taken from trusted configuration instead.
An authorization server whose registered redirect allowlist Phoenix cannot edit
(a shared pre-registered app) forces the redirect to a value already on that
list -- a loopback host, port, and path -- which Phoenix cannot
serve from its own bound port; the ephemeral loopback listener receives that
callback on the same machine and bounces it to the real route, so the flow
completes through the existing Phoenix token store. A configured loopback URL
also supports servers that require a loopback redirect for dynamically
registered clients. The browser must run on the same host as Phoenix to reach
the loopback listener.
</content>

---

### REQ-MCP-021: Explicit Environment for Stdio Servers

WHEN a stdio server is spawned
THE SYSTEM SHALL construct its environment from the shared child passthrough
set defined by REQ-BASH-019, including operator passthrough names,
AND the `env` entries of that server's configuration, which take precedence
AND SHALL NOT inherit the Phoenix server process environment

**Rationale:** Stdio servers are third-party code whose output reaches
transcripts and the LLM provider. An inherited server environment hands every
server secret to each configured server. A server that needs a credential gets
it by name in its own configuration.


---

### REQ-MCP-022: Owner Sign-In Again for a Ready Native OAuth Slot

WHEN an enabled, ready, trusted native-user HTTP OAuth slot has a saved grant
for its exact resource without the original authorization-code exchange target
(issuer, token endpoint, client ID), THE SYSTEM SHALL offer owner replacement
only if the current connection has that exact grant installed and not rejected
or suspended, or reconnected without a bearer after retaining that exact expired
legacy grant. It SHALL require no other pending authorization and a valid,
nonempty saved scope set covering all configured scopes. Expiry alone SHALL NOT
bar replacement. A missing, mismatched, removed, or rejected grant SHALL NOT
qualify for this path. Retained expired grants SHALL NOT be sent on reconnect,
influence ordinary startup challenge scopes, or become eligible for native
references or broker dispatch because of retention.

The system SHALL also offer replacement for an eligible ready grant with a
recorded exchange target. In this case the exact predecessor must be installed,
usable, and not rejected or suspended. The attempt SHALL preserve the exact
exchange target and source binding and require a fresh refresh credential.
Neither the predecessor's access token nor its refresh token SHALL be inherited.
Gmail Desktop replacement SHALL use the protected-file checks in REQ-MCP-023
through validation, save and dispatch. REQ-MCP-025 is the sole exception to this
requirement's same-binding and no-scope-expansion rules.

Ordinary owner status SHALL expose `can_reauthorize: true` when available and
`reauthorization_login_expired: true` if that eligible saved login is expired.
`ready_reauthorization_attempt_id` SHALL be present only while the current ready
slot has a pending attempt, differ from the OAuth state, and authorize no action.
For a refresh-bound attempt, status SHALL revalidate the exact attempt against
its source, slot, and saved predecessor, and discard that attempt if no longer
current. Claiming the callback alone SHALL NOT hide the pending attempt.
If the saved predecessor cannot be checked because the store is temporarily
unavailable, status SHALL report `ready_reauthorization_status: "unavailable"`
for that slot without exposing an attempt ID, offering another start, or
discarding the pending attempt on that basis. Other slots SHALL retain their
own status. Status SHALL NOT expose the consent URL. A legacy grant ID SHALL
be disclosed only to a credential-verified direct local owner as the selector
for a separately reviewed fresh request.
`native_oauth_grant_unavailable` SHALL NOT itself be treated as eligibility.

Only a credential-verified direct local owner SHALL see the eligible bound
`replacement_predecessor` in a no-store status response and initiate that
replacement, with `{"replace_predecessor":"…"}` naming that exact saved grant
in a JSON POST for its exact slot. A bodyless request SHALL NOT initiate a
bound replacement. Status never confers dispatch authority.

Only the owner's explicit `POST /api/mcp/servers/{name}/reauthorize` for the
exact slot SHALL start this flow, under the existing owner authentication and
browser-origin protections. A successful start SHALL return only the
`authorization_url` and `attempt_id` in its no-store response, and use the existing OAuth
callback and loopback protections. The attempt SHALL reuse the existing compatible client
registration, including the exact saved loopback registration when present. It
SHALL refuse to proceed rather than create or overwrite a registration for the
working login. When a provider advertises multiple issuers, the ready flow
SHALL skip cached registrations that do not match the configured client and
redirect. A refresh-bound replacement SHALL select only the retained issuer
from the advertised list, regardless of order, and refuse if it is absent.
The conditional write SHALL reject a superseded client registration.
Status, reload, ordinary calls and grant inspection SHALL NOT start this flow. Settings SHALL present
**Sign in again** on the eligible row. Before the owner prepares a replacement
link, Settings SHALL state that this replaces the login used by ordinary
conversations, Phoenix cannot compare provider accounts, the owner must choose
the intended account, and existing grant-pinned approvals do not follow.
The provider may
independently revoke, rotate or supersede the old authorization or session
before Phoenix saves a replacement, even if consent is canceled. Phoenix cannot
restore provider-revoked credentials. The owner must review and explicitly
repin any Ember, named Coordinator or broker permission tied to the old grant.

THE SYSTEM SHALL send an explicit nonempty scope request no broader than the
saved grant and sufficient for configured requirements. It SHALL treat OAuth
scope tokens as space-delimited, case-sensitive strings, preserving each token
without comma splitting or broker-specific limits. For normal legacy replacement,
THE SYSTEM SHALL select the request through ordinary first-login scope discovery
(configured scopes, provider challenge, or protected-resource metadata), with
no prior scope contribution. The selected set SHALL be a nonempty subset
of the exact saved ceiling and meet literal configured requirements. Scope comparison
is literal except for the opt-in below. If discovery yields
no such request, return `no_supported_legacy_request` without publishing consent.
Do not fall back to the saved grant, omit scope, or ask the owner to type scope
strings in Settings. Existing refresh-bound and Gmail Desktop scope selection
is unchanged. Before publishing a
ready sign-in, Phoenix SHALL reject an authorization endpoint with a query key
that decodes to `scope` under ASCII case-insensitive comparison. The refusal
SHALL return `provider_scope_conflict` without a consent URL or raw provider
data; Settings SHALL explain the conflict and that it did not replace the
current login. Other query parameters SHALL be preserved. This check does not
change ordinary sign-in.
An omitted response scope SHALL mean exactly the explicitly requested set.
Phoenix SHALL accept a returned scope set only if valid, nonempty, no broader
than the saved grant and sufficient for configured requirements. A discovered
legacy replacement or separately reviewed request SHALL also stay within its
explicitly requested subset. THE SYSTEM SHALL privately complete a bounded authenticated MCP initialize and initial
tool listing with the usable exchange result. If the candidate reports the same remote session ID as the
serving connection, Phoenix SHALL refuse it before saving, without deleting
that remote session. The candidate SHALL NOT advertise
tools, run calls or start a second authorization if validation fails.
The callback SHALL use the fixed diagnostics in REQ-MCP-011, distinguishing a
failed private handshake from a saved replacement whose connection is not ready.

WHERE a trusted native user slot sets `oauth.legacyGoogleIdentityScopes`,
normal legacy replacement SHALL require protected-resource metadata for the
slot's canonical resource and the exact configured `issuer`, authorization
server metadata for that issuer with the exact configured `authorizationEndpoint`
and `tokenEndpoint`, and a retained registration with the configured `clientId`.
The exchange SHALL NOT follow a redirect and SHALL require an explicit,
valid returned scope set. For this replacement only, Phoenix SHALL compare `email` with `https://www.googleapis.com/auth/userinfo.email`
and `profile` with `https://www.googleapis.com/auth/userinfo.profile` as two
respective equivalences, in both the request and returned-grant subset checks.
Both spellings of a pair may appear together; repeated identical tokens are invalid.
All other permissions, the configured minimum, and the conditional write's raw
predecessor and ceiling comparisons SHALL remain literal. Phoenix SHALL retain
the raw request and issued scope spellings, require a new grant ID, and leave
ordinary admission, refresh-bound and separately reviewed replacements, and
consumer grant pins unchanged. Discovery and non-native configuration SHALL
NOT enable this opt-in.

A direct credential-authenticated same-host owner MAY select a separately
reviewed fresh permissions request through the owner API for a matching legacy
predecessor. The POST SHALL match the `fresh_permissions_predecessor` from
owner status before preparing consent.
The owner supplies one explicit, nonempty set of current provider-documented
requestable permissions; Phoenix SHALL require exact space-delimited membership in the saved
ceiling and coverage of configured requirements. Commas remain literal. A
request with omitted, default, duplicate, unknown or out-of-ceiling permissions
SHALL NOT start consent, nor SHALL Phoenix fall back to its ordinary request.
The result SHALL be proven within that explicit request and satisfy the existing
private handshake and exact predecessor save. This is an owner-selected new
grant, not same-account evidence or approval transfer. This does not change the
existing confirmed replacement for refresh-bound grants.

The same owner MAY read the matching legacy grant’s bounded saved scope ceiling
through a separate no-store status inspection with `fresh_scope_slot` and
`fresh_scope_predecessor`. Return only the matched predecessor and literal saved
tokens, at most 16 KiB of scope text, or refuse if the predecessor or ceiling
cannot be verified. Reject mixed inspection selectors. This read SHALL NOT
contact the provider, prepare a request, or change status, consent, or approval.
Do not disclose the ceiling to delegated consumers, forwarded sessions, or peers.
The ceiling is not a request, provider defaults, or approval. The existing
explicit inspection and request remain available via the owner API, not as a
requirement for normal Settings recovery. Status SHALL withhold a discovered
or explicitly reviewed legacy receipt if the predecessor or literal ceiling is
no longer current.

Before offering the consent link, Settings SHALL confirm its exact attempt ID
with status requested after the start response. If revalidation is unavailable,
Settings SHALL keep the link in the original page's private memory but not offer
or open it, or offer a new start for that slot. It SHALL offer the link again
only after status confirms the same attempt, and SHALL discard it on expiry or
when fresh status confirms the attempt ended or changed. A ready loopback attempt
SHALL use the existing listener acceptance and completion grace in REQ-MCP-020.

Settings SHALL show the sign-in step separately from connection health. If
status confirms a pending attempt but this page lacks its link, Settings SHALL
direct the owner to finish in the original tab or wait for expiry and recheck.
A status check SHALL NOT retrieve a link or start another attempt. When fresh
status confirms this page's attempt ended or changed, Settings SHALL check that
exact attempt's result rather than infer success from the connection state or
the absence of a pending attempt. Repeated status polls SHALL NOT replace an
in-flight result lookup for the same attempt. If the owner returns to the page or
explicitly refreshes while a lookup is in flight, Settings SHALL revalidate once
more after it settles before showing a result from before that refresh. A
different pending attempt SHALL still invalidate the earlier result. The initiating page SHALL refresh on return
(focus or becoming visible), without another click. It SHALL present the exact
saved, failed, canceled, superseded, or unverified result on the connection row
without displaying raw IDs. Once a refresh shows a different pending attempt,
the earlier row result SHALL remain superseded even after the newer attempt ends.
A verified save SHALL distinguish a connection that still needs to reconnect or a management login that has not enabled tools, and
point the owner to any separate tool approvals rather than implying approval.

THE SYSTEM SHALL expose the exact return result at
`GET /api/mcp/servers/{name}/reauthorize/result?attempt_id=<uuid>`. This read SHALL
require the ordinary owner channel and enforce browser-origin checks, including
on passwordless deployments. Responses, including errors, SHALL be no-store.
A successful response SHALL contain only `status`, with one of these values:

- `saved`: the callback saved the replacement and published its connection.
- `saved_reconnecting`: the callback saved the replacement but its connection
  could not be published at cutover; recovery uses the replacement.
- `saved_management`: the callback saved the management grant without enabling
  its tools.
- `failed`: a validated provider denial or a known pre-commit failure of the
  owned callback.
- `canceled`: Phoenix knows the attempt ended without saving, such as on
  disablement or expiry.
- `superseded`: a newer authorization displaced the pending or recorded saved
  attempt, the callback established that it no longer owns its replacement, or a
  different saved grant replaced its recorded save.
- `unverified`: the exact outcome or saved grant cannot be confirmed, including
  pending, unknown, expired, or evicted evidence and uncertain completion after
  commit may have occurred. Once save uncertainty is known, a later cancellation
  SHALL NOT report that the attempt ended without saving.

THE SYSTEM SHALL register bounded, short-lived process-local evidence only when
publishing a ready attempt and key it by slot and attempt ID. Only the owned
callback, an issuer-validated denial, or a known cancellation or supersession
may record its terminal outcome. An invalid issuer, unmatched or duplicate
callback, or late completion SHALL NOT overwrite that outcome or another
attempt. Before reporting a save, revalidate that the exact recorded grant is
still saved for the slot. A failed lookup or absent grant is `unverified`, not
a proven supersession. The result SHALL NOT disclose the attempt or grant ID,
credentials, state, or any URL; contact the provider; or expand grant review or
dispatch authority. It does not replace the exact-save review receipt.

If protected-resource metadata cannot be discovered directly, the ready start
MAY request only an `initialize` challenge from the exact configured endpoint,
without credentials, session ID, redirects, or follow-up MCP operations. The
challenge may contribute scope only to normal legacy first-login discovery,
under the same saved ceiling check. When same-origin authorization-server
fallback is permitted, that path SHALL preserve valid scope evidence even if
the challenge has no `resource_metadata` link. A lone parameterless Bearer
challenge supplies no scope evidence and does not block otherwise valid
configured scopes. That path SHALL refuse ambiguous challenges, including
repeated header values or repeated parameter names, before publishing a link.
Other ready paths use the challenge only for metadata.

THE SYSTEM SHALL bind the temporary attempt to the exact trusted source and
configuration, predecessor grant and serving supervisor incarnation and epoch.
Disablement, removal, source or configuration changes, serving-epoch changes and
superseding authorization SHALL invalidate it. Stale or duplicate callbacks
SHALL NOT replace or revive a grant or connection. Before committing, the
serving supervisor SHALL recheck the attempt, Ready epoch, and exact installed
or retained predecessor under the slot mutation fence, and serialize the conditional save, retirement
and installation against recovery. **The replacement commits at the successful
conditional saved-grant write**, which SHALL atomically match the eligible
predecessor, including its scope set, exchange target, and applicable source
binding, and save the new grant ID and actual exchange target. After the
conditional update and before committing, Phoenix SHALL check the trusted source,
attempt and candidate expiry, and that the installed refresh-bound predecessor
bearer is unchanged and still usable. Phoenix SHALL roll back if any check
fails. These are observations before SQLite commit, not an atomic update of
the source file, live transport and database. The Desktop bearer SHALL retain its protected-source guard at
publication and dispatch. A receipt SHALL identify only that exact confirmed
save and SHALL NOT grant access.
A refresh of the old grant SHALL NOT overwrite the replacement.

Before that commit, THE SYSTEM SHALL leave the saved grant and serving
connection in place on denial, expiry, abandonment, or an exchange,
validation, preparation or persistence failure. It SHALL discard only the
unpublished candidate, without blocking ordinary calls during consent or
preparation. After commit, THE SYSTEM SHALL retire the old local transport
before publishing the prepared replacement, under the same supervisor
operation. Any old remote session retirement follows REQ-MCP-005. A candidate
that expires or stops serving during retirement SHALL NOT be published. If the
connection cannot be switched after the save, THE SYSTEM SHALL distinguish it
from a failed save and use the new grant in normal recovery or explicit retry,
without rolling back. Replacement SHALL NOT replay an old tool operation or
claim to recall work already dispatched upstream. New ordinary calls may use
the new login after publication; pins and retained selections for the old grant
SHALL NOT authorize use of the replacement.

---

### REQ-MCP-023: Opt-In Google Gmail Desktop OAuth Client

WHERE a native `config.toml` HTTP server entry has `[mcp_servers.<slot>.oauth]` with
`requireSignIn = true`, an explicit `clientId`, and `gmailDesktop = true`, THE
SYSTEM SHALL use the narrowly qualified Gmail Desktop authorization path. The
configuration key is `gmailDesktop` in Phoenix's native TOML `mcp_servers`
table; this option SHALL NOT be inferred from the endpoint, client ID, server
name, or presence of the sidecar.

The path SHALL accept only the exact resource
`https://gmailmcp.googleapis.com/mcp/v1`, the exact issuer
`https://accounts.google.com`, and the exact token endpoint
`https://oauth2.googleapis.com/token`. It SHALL NOT follow redirects, substitute
endpoints, or fall back to discovery or dynamic client registration. The
existing OAuth authorization-code flow, PKCE, and first-sign-in remain in force.
This Desktop path SHALL require an explicit loopback callback (`callbackUrl`
or `callbackPort`); it SHALL NOT substitute the deployment's default callback
for an omitted or invalid one.

`oauth.scopes` SHALL specify the exact Gmail Desktop read-only scope set:
`https://www.googleapis.com/auth/gmail.messages.readonly` and
`https://www.googleapis.com/auth/gmail.labels.readonly`. Except for the explicit
replacement in REQ-MCP-025, Desktop consent SHALL request only that set and
Desktop exchange, refresh, and restore SHALL require it, even when
`oauth.gmailDesktopManagement` is absent or false. A previously saved Desktop
grant outside that scope set which is not an explicit management replacement
SHALL be preserved without serving, refresh, automatic deletion, or ordinary
consent that would overwrite it. The direct same-host owner inventory SHALL
identify it as blocked legacy, distinct from a reviewed management grant, even
when configuration is missing or disabled. The explicit local removal action
SHALL require the exact slot, current grant ID, and blocked legacy kind. It
SHALL NOT revoke provider authorization or initiate sign-in; an enabled
configured slot can sign in fresh with the read-only scope set after removal.
Desktop consent SHALL NOT add scopes from
discovery, challenges, or previous grants. If an initial response omits `scope`, the
requested set applies; if a refresh response omits it, the previous granted set
applies. Desktop code exchange and refresh responses SHALL specify a positive
integer `expires_in` that yields a representable expiration time. If a Desktop
response contains `refresh_token`, it SHALL be a nonblank string. An initial
grant that omits `refresh_token` permits access only until expiry, after which
recovery requires explicit sign-in. A refresh that omits `refresh_token` retains
the previous refresh token.

When and only when this opt-in is present, THE SYSTEM SHALL read the fixed sibling
file `gmail-desktop-client.json` beside the resolved protected user `config.toml`.
The config location SHALL use the runtime's native user-config resolver: use
an absolute `XDG_CONFIG_HOME`, use the user's home configuration root if it is
unset or empty, and reject a nonempty relative value. The file SHALL be a JSON object
with exactly one `installed` object and exactly one `client_id` and
`client_secret` in that object. The installed `client_id` SHALL exactly equal
the configured `oauth.clientId`. The system SHALL NOT accept inline secrets,
environment-variable secrets, or operator-selected sidecar paths for this opt-in.
Without the opt-in, Phoenix SHALL NOT read the sidecar.

The config and sidecar SHALL be singly linked regular files owned by the
effective user with mode `0600` or `0400`, with no symbolic-link path component
or unsafe ancestry. Each ancestor directory SHALL be root- or effective-user-owned
and not writable by group or other. On macOS both files SHALL have no extended ACL
and every ancestor's ACL SHALL be assessable. An ancestor ACL may allow or deny directory
list, search, attribute/security reads, and synchronization, and may deny delete.
No other rights or inheritance/propagation flags are accepted. A missing,
malformed, mismatched, or unsafe sidecar
SHALL fail this opt-in path and SHALL NOT trigger a weaker credential source or
OAuth flow.

A persisted nonsecret binding for a grant from this path SHALL identify the
native slot's current config and the sidecar file revision used for authorization.
A grant is eligible for this path only while that recorded binding matches the
configuration and file revision observed for the attempt. This requirement does
not specify detection while Phoenix is stopped. Gmail Desktop grants SHALL NOT
be eligible for the local MCP broker. Read-only grants MAY use explicit ready
replacement under REQ-MCP-022 and MAY be eligible for the Coordinator reference
in REQ-CEXT-010. A management grant under REQ-MCP-025 MAY be eligible only for
Ember's existing native reference. This is generic native OAuth grant eligibility;
it SHALL NOT add Gmail-specific Coordinator permissions, catalog entries, or UI.
The owner-only direct same-host `ember_grant` inspection verifies eligible pins on
the existing response shape. A successful native sign-in returning directly
on the same host MAY link to a short-lived receipt for that exact save. The
callback page SHALL NOT show the grant ID, add callback URL parameters or
expose credentials. The receipt selector confers no authority. The receipt
SHALL show only the exact saved grant ID, not a current slot lookup, and SHALL
require the same browser-origin, owner and locality admission as inspection.
Neither page is cacheable. A missing historical receipt or grant ID SHALL NOT
be inferred or accepted retrospectively; a fresh native sign-in must establish it.

This opt-in SHALL NOT qualify or activate live tools by itself. Configurations
without this opt-in retain the existing public-client and dynamic-registration
behavior.

**Rationale:** Gmail Desktop's installed-client secret is held in a dedicated,
operator-owned local file, not in the portable MCP configuration or process
environment. Fixed endpoints and exact opt-in prevent a special-purpose client
from changing the trust behavior of other MCP servers.

### REQ-MCP-024: Use Ember’s Native OAuth Tool Selection in Ordinary Conversations

WHERE a native HTTP OAuth slot in `config.toml` has `share_ember_tools = true`
directly in `[mcp_servers.<slot>]`, THE SYSTEM SHALL use the tool selection from
Ember’s independently activated [REQ-CEXT-010](../coordinator-extensions/requirements.md)
reference for ordinary conversation discovery and invocation. The flag supplies no
selection or authorization to Ember. False or omission preserves independent
admission except for saved Gmail Desktop management grants governed by
REQ-MCP-025. A non-boolean value, use in any other native slot type, or placement
inside `oauth` or `auth` SHALL reject the native MCP configuration load. The flag
is not supported by compatibility JSON sources.

WHERE a slot explicitly shares the selection, THE SYSTEM SHALL advertise only
selected exact names in the current serving catalog. IF the trusted Ember
reference is missing, invalid or stale, or the serving catalog is invalidated,
THE SYSTEM SHALL expose no ordinary tools from that slot until it has a current
reference and catalog. THE SYSTEM SHALL reject names that are unselected or no
longer advertised before sending `tools/call`, including direct calls without an
advertised schema. Provider catalog additions SHALL NOT enable tools automatically.

WHEN an operator changes only the trusted tool selection, THE SYSTEM SHALL apply
it to both consumers at Phoenix restart without replacing or deleting the saved
grant. A selection change does not recall already-dispatched calls. Tool-name
admission does not grant OAuth scopes, constrain arguments, or attest to effects.


---

### REQ-MCP-025: Explicit Gmail Desktop Management Replacement

WHERE the trusted native-user Gmail Desktop source explicitly opts into management,
THE SYSTEM SHALL permit the direct credential-verified local owner to request
management only via **Sign in again** for the exact eligible installed and saved
read-only predecessor under REQ-MCP-022. The management opt-in is independent of
`share_ember_tools`: neither flag substitutes for the other, starts consent, or
activates Ember. First sign-in continues to request exactly the read-only set.
Editing config, refresh, challenge recovery, and inspection SHALL NOT request a
management grant. Settings SHALL tell the owner that this replacement requests
additional Gmail permissions before the owner prepares the consent link.

The replacement SHALL request a separate exact set consisting of the two read-only
scopes in REQ-MCP-023 and exactly these two additional scopes:

- `https://www.googleapis.com/auth/gmail.messages.modify`
- `https://www.googleapis.com/auth/gmail.settings.filters.readonly`

THE SYSTEM SHALL reject any different returned scope set; an omitted exchange
scope means exactly the requested set. The candidate SHALL have a fresh refresh
credential and use the same exact protected source, sidecar revision, OAuth client,
resource, issuer, token endpoint, and callback as the predecessor. Apply
REQ-MCP-022's private validation and source/epoch fences; only the grant kind and
scope set may intentionally change as part of this replacement.

THE SYSTEM SHALL conditionally replace the single saved row, matching the exact
read-only predecessor and still-current opt-in under the slot mutation fence.
Before that save commits, a failed, canceled, or abandoned attempt SHALL leave the
old local grant and serving connection in place. After commit only the new grant
is saved; the old grant SHALL NOT be restored or used as a fallback, even if the
new transport cannot be published. No previous pin follows the new grant ID.

THE SYSTEM SHALL restore or refresh management credentials only from the exact
saved management grant while its protected source and management opt-in remain
current. Refresh SHALL preserve its scope set and grant ID. A saved management
grant SHALL NOT start fresh consent, fall back to a read-only, unpinned, or generic
OAuth path, or be silently overwritten or removed when the opt-in is withdrawn
or the source changes. Owner-only direct same-host inspection and explicit local
removal of the saved grant SHALL remain possible after opt-out or restart, even
when it cannot serve. Inspection SHALL NOT expose credentials or authorize a pin
for an ineligible grant. Removal SHALL NOT revoke provider authorization.

Management discovery, dispatch, and refresh SHALL require the current protected
management opt-in and the exact match between the startup and current trusted
Ember pin under REQ-CEXT-010. Ordinary and Ember discovery and dispatch SHALL
use the pin's one exact `tools` list and the current serving catalog under
REQ-MCP-024; ordinary access SHALL also require `share_ember_tools = true`.
Without the required opt-in, sharing, pin, or current catalog, the corresponding
consumer SHALL expose and invoke no
management tools, including through a retained selection or a direct call.
Management grants SHALL NOT serve named Coordinators or the local MCP broker.
