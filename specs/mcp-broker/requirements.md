# Local Read-Only MCP Capability Broker

## User Story

As a Phoenix operator, I need a same-host program to read from selected MCP tools without sharing
owner access, OAuth credentials, a conversation, or a model. I need to know which saved
authorization the program can use and prevent a reconnect from silently changing its source.

## Requirements

### REQ-MCPB-001: Explicit Local Policy

WHERE the host supports the broker (Linux or macOS), THE SYSTEM SHALL read one versioned
`mcp-broker.toml` at process startup from the trusted Phoenix user config root. The broker SHALL
remain off when the file is missing, disabled, invalid, or unsafe, or when the socket cannot be
safely opened. This SHALL NOT prevent ordinary Phoenix service.

WHERE a policy sets `version = 1` and explicitly sets `enabled = true`, THE SYSTEM SHALL require an
absolute `socket_path`. Each `[servers."<alias>"]` entry SHALL name an `endpoint` (an HTTPS URL
without userinfo or fragment), an exact saved OAuth `slot`, and a nonempty exact set of `scopes`. Each
`[clients."<id>"]` entry SHALL carry its own `token_sha256` verifier. Each
`[clients."<id>".grants."<alias>"]` entry SHALL pin one `grant_id` and a nonempty set of exact
`tools`. Neither a server definition nor an upstream tool annotation SHALL grant access. Grants
SHALL NOT accept wildcards.

THE SYSTEM SHALL apply one immutable policy to discovery, dispatch and local eligibility checks
before any upstream I/O. It SHALL NOT merge or import ordinary MCP definitions, project files,
Coordinator extensions, headers, commands, credentials, or scopes. Policy, approval, and key
changes SHALL require restart. Broker capabilities SHALL NOT be added to ordinary conversations,
sub-agents, or Coordinators.

### REQ-MCPB-002: Unix Socket, Peer and Key

THE SYSTEM SHALL listen only on a Unix stream socket below a trusted path chain, with a `0700`
parent owned by the process's effective UID and a `0600` socket. It SHALL own the listener
exclusively, remove only its own socket at shutdown, and reclaim a previous socket only if its
identity and staleness are proven. It SHALL NOT replace a live socket or a non-socket.

WHEN a connection arrives, THE SYSTEM SHALL require the effective UID from the accepted socket's
peer credentials to match Phoenix's effective UID. It SHALL authenticate the caller with a distinct
client key: 32 random bytes encoded as 64 lowercase hexadecimal characters, verified in constant
time against the configured SHA-256 digest of the **decoded bytes**, also in lowercase hexadecimal.
A caller SHALL NOT assert its own principal. Owner, peer and share credentials confer no broker
rights; a broker key confers no HTTP or owner rights. This boundary does not isolate same-UID
programs that can read the operator's or client's files; clients SHALL keep keys in protected local
storage and out of arguments and logs.

THE SYSTEM SHALL admit a bounded number of connections and enforce a ten-second budget from accept,
including reads and writes. Normal and fatal Phoenix shutdown SHALL stop admission, cancel in-flight
local connections and reclaim the owned socket on both HTTP and TLS host paths. The broker SHALL add
no TCP listener or separate service.

### REQ-MCPB-003: Inspect One Saved Grant as Local Owner

WHEN the owner requests `GET /api/mcp/status?broker_grant=<exact-saved-slot>`, with the broker
enabled or disabled, THE SYSTEM SHALL require existing owner admission and an actual accepted local
socket peer. It SHALL reject nonlocal, forwarded, and missing-peer requests; headers SHALL NOT
establish locality. It SHALL reject admission based only on a passwordless non-loopback bind. A
directly connected, passwordless loopback deployment retains its existing local owner admission. The
request SHALL use the existing direct verified TLS owner channel or loopback-only development HTTP.
Invalid slot input SHALL be rejected.

THE SYSTEM SHALL consult the ordinary manager's cached classification for only the selected slot and
a metadata-only saved-row projection. It SHALL check the configured native HTTPS resource against
the row, verify grant presence, expiry and nonempty scopes, and refuse disabled or pending-removal
slots. It SHALL NOT read credential columns, inspect other slots, connect upstream, expire flows,
refresh, request scopes or change policy. The request SHALL NOT require any broker key. The broker
socket SHALL NOT disclose the saved grant ID or scopes as broker metadata. Unqualified MCP status,
its route and UI SHALL remain as defined in
[REQ-MCP-013](../mcp/requirements.md#req-mcp-013-authorization-status-surfaced-to-the-ui).

THE SYSTEM SHALL return a bounded projection with `Cache-Control: no-store`. An eligible candidate
SHALL receive this shape:

```json
{"status":"review_required","reason":"verify_account_scopes_and_tools","grant_id":"<opaque-id>","granted_scopes":["<scope>"]}
```

An ineligible candidate SHALL receive `{"status":"not_eligible","reason":"<code>"}` with a bounded
reason. Use `metadata_unavailable` for a failed local lookup or non-scope row decode,
`scope_metadata_too_large` when the complete scope text exceeds the bound in REQ-MCPB-004, and
`scope_metadata_invalid` when the scope text cannot be decoded or its exact tokens cannot be
verified. Use `rotation_pending` when an otherwise eligible saved rotation has not been accepted
for broker use under REQ-MCPB-009. Inspection SHALL report this state without publishing the
rotation or waiting for publication. Other reasons are `unknown_slot`, `stdio`, `static_auth`,
`non_https`, `disabled`, `removal_pending`, `grant_missing`, `grant_expired`, `resource_mismatch`,
`scopes_missing`, and `unavailable` on an unsupported host.
Only the eligible owner projection SHALL contain the complete scope list. Neither diagnostics nor
refusals SHALL include raw errors, endpoints, credentials, scope contents, or an authentication URL.

`review_required` is mechanical eligibility, not attestation or approval. The operator SHALL
verify the account, intended resource, complete scope set and behavior of each tool across its
accepted arguments. The grant MAY include write scopes only when the operator explicitly approves
read tools whose arguments cannot enable a write. If the account, scope semantics, or tool behavior
is uncertain, the operator SHALL NOT approve. The operator SHALL pin the inspected ID separately
for each intended client grant; inspection and server enablement SHALL NOT approve anything. THE
SYSTEM SHALL NOT infer tool effects from names, scope strings or `readOnlyHint`, or enforce a
provider-specific argument policy. The upstream session uses the full saved authorization; the
reviewed tool allowlist limits what broker clients can request, not what the bearer can do.

### REQ-MCPB-004: Bind to the Exact Saved Authorization

THE SYSTEM SHALL only use an eligible saved access bearer for native Streamable HTTP MCP. The broker
SHALL read it together with its metadata, disable state and pending removal in one consistent
lookup, retaining no bearer between local requests. It SHALL require the pinned grant ID, matching
canonical resource (including path and query), exact nonempty set of approved scopes and an
unexpired token before opening a broker session. It SHALL refuse missing, disabled, pending-removal,
replaced, or unprovable grants. An expired bearer SHALL NOT be used; explicit acquisition may renew
it only under REQ-MCPB-009. Slot name, token equality, and retained client registration SHALL NOT
establish grant continuity.

Inspection, policy loading and request admission SHALL enforce a maximum of 16 KiB (16,384 bytes)
of space-joined scope tokens. Count one ASCII space between policy tokens. For a saved row, bound
the stored text by byte length before projecting it from the database query or allocating or
splitting it in the broker. Scope tokens SHALL be case-sensitive OAuth `scope-token` literals
([RFC 6749 §3.3](https://www.rfc-editor.org/rfc/rfc6749#section-3.3)) without `*`. Oversized or
invalid metadata SHALL NOT authorize use of a bearer. THE SYSTEM SHALL preserve the complete exact
scope set; it SHALL NOT truncate it, approve a partial page, or match against a subset.

THE SYSTEM SHALL use
[REQ-MCP-012](../mcp/requirements.md#req-mcp-012-token-storage-refresh-invalidation-and-step-up) for
grant lineage. Same-grant refresh SHALL preserve approval if the resource, exact scopes and other
eligibility predicates still match. A replacement SHALL require each intended client's explicit
reapproval and restart, even if resource and scopes are unchanged. Enabling the saved slot or
rediscovering its tools SHALL NOT reapprove a replaced grant. Disable blocks use while disabled; to
revoke approval for the same grant, remove it from broker policy and restart. The grant ID identifies an OAuth lineage,
not an upstream account; this depends on the provider honoring same-grant refresh semantics.

Immediately before admitting `tools/call`, THE SYSTEM SHALL recheck eligibility and the exact bearer
in use. It SHALL NOT switch bearers mid-session. Before publishing success THE SYSTEM SHALL recheck
source eligibility. A revocation after dispatch cannot recall an upstream read.

### REQ-MCPB-005: One Bounded Upstream Session per Request

WHEN a `discover` or `call` passes policy and saved-grant checks, THE SYSTEM SHALL initialize one
request-scoped session at the configured HTTPS endpoint and use native MCP JSON-RPC initialization,
session headers, and POST JSON or SSE exchanges for `tools/list` and, if admitted, at most one
`tools/call`. The broker session SHALL NOT use a live ordinary session, inherited proxies,
redirects, a detached GET stream, server-initiated capabilities, automatic upstream retries, or
OAuth recovery. OAuth renewal under REQ-MCPB-009 happens before opening the session and only in
the existing OAuth manager. The broker adapter SHALL NOT handle a refresh token, registration,
authorization-server discovery, callback or login flow. Stdio, legacy HTTP+SSE and static/no-auth
HTTP are not alternate broker transports.

THE SYSTEM SHALL bound session time, frame size, and catalog size and pagination. For an SSE POST
reply, it SHALL validate the entire HTTP response body within those limits before accepting the
correlated result. It SHALL refuse a malformed, duplicate, incomplete, or detectably changing
catalog rather than authorize a call from it. It MAY send one bounded best-effort session `DELETE` only with the still-eligible exact session
bearer. Cleanup SHALL NOT require sign-in or retries.

### REQ-MCPB-006: Discover and Call with Pinned Revisions

THE SYSTEM SHALL accept one UTF-8 JSON object terminated by LF per connection and return at most one
LF-terminated JSON object, then close. The limits including LF SHALL be 64 KiB per request and 256
KiB per reply. V1 accepts `discover` and `call` in these shapes, and `check` as specified in
REQ-MCPB-008:

```json
{"v":1,"token":"<client-key>","op":"discover","server":"<alias>"}
{"v":1,"token":"<client-key>","op":"call","server":"<alias>","source_revision":"<source>","tool":"<tool>","schema_revision":"<schema>","arguments":{}}
```

WHEN discovery succeeds, THE SYSTEM SHALL return this shape:

```json
{"v":1,"ok":true,"source_revision":"<source>","tools":[{"name":"<tool>","input_schema":{"type":"object"},"schema_revision":"<schema>"}]}
```

It SHALL list only explicitly granted tools from the complete current catalog. A complete catalog
with no granted tools is `tools: []`, not a connection or catalog failure.

THE SYSTEM SHALL bind the opaque source revision to the authorized principal, alias, endpoint, saved
slot, pinned grant ID and exact scope set. The revision SHALL be stable across restart and
same-grant refresh with those inputs unchanged. A revision SHALL select a source, not confer
authority. A call with an old source revision after reapproval SHALL NOT dispatch. THE SYSTEM SHALL
select the unique tool in the fresh session's catalog and dispatch only if its input schema matches
the selected tool's schema revision. `arguments` SHALL be an object; the broker does not promise
generic validation against the upstream schema.

### REQ-MCPB-007: Object Results and Bounded Failures

WHEN a call succeeds, THE SYSTEM SHALL return `v: 1`, `ok: true`, and the result object as `data`.
It SHALL use MCP `structuredContent` if that member is present and is an object. **Only when the
member is absent**
MAY it use exactly one text block containing a JSON object. A present non-object value, an MCP tool
error, malformed data, prose, multiple fallback blocks, or an oversized result SHALL NOT become
success or an empty object. Ordinary MCP text result handling SHALL NOT change.

WHEN returning an error, THE SYSTEM SHALL return
`{"v":1,"ok":false,"code":"<code>","dispatch":"<evidence>"}`. The v1 code meanings are:

| Code | Meaning |
| --- | --- |
| `approval_required` | The saved grant was replaced or its lineage cannot be established. The operator must review the grant; the client cannot approve it. |
| `source_changed` | The request selected a source revision that no longer matches. A new traversal requires explicit source selection. |
| `stale_capability` | The tool or schema no longer matches, or the catalog changed. Rediscover before starting a new traversal. |
| `reauth_required` | No usable saved access token: missing, expired and not renewable by this request, definitively rejected, or upstream insufficient scope. Check ordinary Phoenix; there is no broker login or scope request. |
| `upstream_forbidden` | The upstream returned HTTP 403 without a recognized insufficient-scope challenge. |
| `denied` | The alias or tool is not granted, or the saved grant is disabled, pending removal, or has the wrong resource or changed or unprovable scopes. |
| `unauthenticated`, `invalid_request`, `unsupported_version` | Key, request, or version rejected. |
| `busy`, `unavailable`, `deadline_exceeded` | Capacity, transient renewal, transport/catalog or time failure. Saturation or a hard deadline may instead close the connection. |
| `tool_rejected`, `invalid_result`, `too_large` | Upstream rejected the call, the result profile was invalid, or a size limit was reached. |

`dispatch` SHALL describe only `tools/call`: `not_sent` if no call was sent (including `discover` and
`check` failures), `sent` if a reply confirms a call was sent, and `unknown` if it may have been sent but
there is no confirmed reply. `sent` does not imply success. EOF or timeout without a reply SHALL NOT
be treated as evidence of non-dispatch or as an empty result. Clients SHOULD use a timeout no
greater than twelve seconds and honor any shorter application deadline; the broker SHALL NOT replay
a call automatically.

THE SYSTEM SHALL NOT expose credential material, account identifiers, upstream session IDs, or raw
upstream diagnostics as broker metadata. Broker telemetry and transport diagnostics SHALL contain
only bounded classifications and timing, not keys, credentials, request or result payloads, or
upstream diagnostic strings.

### REQ-MCPB-008: Check Local Eligibility for a Cached Source

THE SYSTEM SHALL accept this v1 request on the same private socket with the same client-key
admission as `discover` and `call`:

```json
{"v":1,"token":"<client-key>","op":"check","server":"<alias>","tool":"<tool>","source_revision":"<source>"}
```

WHEN the key, alias and exact tool are still authorized by broker policy, the source revision
matches, and the same saved grant passes REQ-MCPB-004 eligibility in a metadata-only lookup,
THE SYSTEM SHALL return only:

```json
{"v":1,"ok":true,"status":"locally_eligible"}
```

THE SYSTEM SHALL NOT read the bearer, resolve DNS, open an upstream session, fetch a tool catalog,
perform OAuth, or dispatch a tool on this path. A refusal SHALL use the existing error envelope with
`dispatch: "not_sent"`. Local eligibility establishes neither upstream health, current tool or
schema, upstream revocation status, nor data freshness. It is not a lease. A fresh `call` checks the
upstream schema and requests current data.

A client that requires `check` before serving a cached record SHALL use the same broker socket and
key and the exact alias, tool and source revision recorded at acquisition. The client SHALL withhold
that record on any refusal, EOF, timeout or unrecognized reply, including `invalid_request` from a
broker that does not support `check`. Cache age, coverage and storage are consumer responsibilities.

### REQ-MCPB-009: Renew Only the Expired Approved Grant on Acquisition

WHEN an explicit `discover` or `call` would otherwise pass admission but its saved bearer has
expired, THE SYSTEM SHALL ask the existing MCP OAuth manager to renew only that grant if the
following facts can be established before exchange:

- The client key authenticates a principal approved for the exact alias and, for `call`, the exact
  tool. A `call` must select the pinned source revision. The pinned grant ID, canonical resource and
  complete approved scope set match the saved row. Disablement, pending removal and an incomplete
  or unprovable scope set block renewal.
- The live slot is an enabled, trusted native-user HTTPS OAuth definition at the exact approved
  endpoint. Its ready supervisor incarnation, configuration and epoch are bound to the same grant.
  An owner authorization or replacement pending for the slot blocks renewal.
- The saved grant has a refresh token and a recorded original exchange target (issuer, token
  endpoint and client ID) with the exact compatible saved registration, including its bound
  loopback registration when present. The manager SHALL use only that target and registration. It
  SHALL NOT probe the MCP resource, rediscover the target, create a registration, request consent or
  expanded scopes, or start ordinary challenge recovery. Gmail Desktop OAuth is outside this path.

The manager SHALL recheck the binding under the existing slot mutation fence immediately before
exchange, serializing admission with disablement under the slot's availability fence. A successful
exchange with a definite replacement refresh token but an unusable access bearer SHALL settle the
rotation without making it broker-readable. If a successful reply cannot prove refresh credential
continuity, THE SYSTEM SHALL retire only the exact possibly consumed predecessor refresh credential
without publishing a bearer, even if the slot became disabled or is pending removal. Concurrent eligible requests SHALL join an in-flight renewal or re-read a completed
same-grant renewal instead of exchanging the same rotating refresh token twice. A later waiter
SHALL NOT revive expired unsent work. It may join an already admitted exact renewal even after the
original waiter expires. THE SYSTEM SHALL
use the remaining monotonic request budget to wait; expiration or cancellation of a broker waiter
SHALL NOT discard a consumed rotation response. Only the manager owns the retained-response and
conditional predecessor persistence rules in REQ-MCP-012. A retained response SHALL compare the
original saved row and registration, not only the grant ID, before publishing. The manager SHALL
return only a bounded outcome and opaque binding to the broker, not OAuth credentials or provider details. A late completion SHALL NOT restore removed
state or install over a superseding grant or slot configuration.

A broker rotation is saved in a non-broker-readable state. It SHALL become readable only after the
supervisor installs the replacement and an exact conditional publication confirms the same row and
registration. A read overlapping the save, including one that sees the new expiry, SHALL NOT obtain
an unpublished bearer. An unaccepted rotation SHALL remain unavailable to broker consumers even
across restart until a valid owner-managed grant replacement or ordinary refresh supersedes it.
Owner inspection and `check` SHALL NOT wait for this publication. A new acquisition using an
accepted broker rotation SHALL still prove the exact current ready native connection and the
registration pinned at durable acceptance before sending. An updated expiry or a currently matching
client ID alone is not sufficient authority. If the live connection changes after acceptance, the
stored receipt does not keep that connection eligible.

Before opening a broker session, THE SYSTEM SHALL re-read the saved grant and recheck approval,
exact grant ID, resource, configured endpoint and complete scopes. The accepted slot binding,
recorded target and registration SHALL still match those verified for renewal. Only a usable,
unexpired bearer from that same grant can proceed within the remaining request budget. For a renewed
session, the final dispatch check SHALL compare the exact published bearer, target and registration
in one saved snapshot and confirm the live native definition and serving actor after that read. The manager
MAY record a valid changed scope set under its existing rotation rules, but changed or unprovable
scopes SHALL NOT authorize the request. A present scope value that cannot be proved SHALL NOT be
interpreted as omission; absent scopes may carry forward the proven complete prior set only when the
OAuth exchange establishes that omission means unchanged. The broker SHALL use a separate session
and the normal tool, schema, bearer and publication checks in REQ-MCPB-004–006. It SHALL NOT renew in
response to an upstream rejection or replay a call that may have been sent.

Renewal refusals before broker dispatch SHALL use the v1 envelope with `dispatch: "not_sent"`:
`reauth_required` for an expired grant lacking an eligible recorded target or refresh credential,
or definitively rejected renewal; `denied` for changed or unprovable scopes; `unavailable` for a
transient renewal failure; `deadline_exceeded` when the request budget is exhausted and a reply can
still be sent. Existing policy, source and grant refusals keep their v1 meanings. No response SHALL
include OAuth provider errors, URLs or credentials.

Unexpired grants do not trigger renewal. An expired legacy grant without its original target SHALL
remain ineligible unless ordinary OAuth independently renews that same grant. A new owner sign-in
replaces it and requires explicit reapproval under REQ-MCPB-004. Neither `check` nor owner grant
inspection SHALL start or wait for renewal. THE SYSTEM SHALL NOT run periodic broker renewal or
expose an external renewal operation. This path SHALL NOT change trust or admission for ordinary
MCP, Ember or named Coordinators.

## Scope Boundaries

The broker does not interpret provider-specific fields or application cursors. A paginated
integration needs a documented cursor that works across fresh sessions and a client that can
validate complete coverage without guessing. No upstream provider, cursor, or snapshot consistency
is implied by the broker protocol. The broker adds no database downgrade, offline-restore,
live-replacement, or shared-database ownership guarantees; see
[Compatibility](../compatibility/requirements.md).
