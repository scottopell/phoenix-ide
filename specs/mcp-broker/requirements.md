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

THE SYSTEM SHALL apply one immutable policy to both discovery and dispatch before upstream I/O. It
SHALL NOT merge or import ordinary MCP definitions, project files, Coordinator extensions, headers,
commands, credentials, or scopes. Policy, approval, and key changes SHALL require restart. Broker
capabilities SHALL NOT be added to ordinary conversations, sub-agents, or Coordinators.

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
refresh, request scopes or change policy. The request SHALL NOT require any broker key, and the
broker socket SHALL have no inspection operation. Unqualified MCP status, its route and UI SHALL
remain as defined in
[REQ-MCP-013](../mcp/requirements.md#req-mcp-013-authorization-status-surfaced-to-the-ui).

THE SYSTEM SHALL return a bounded projection with `Cache-Control: no-store`. An eligible candidate
SHALL receive this shape:

```json
{"status":"review_required","reason":"verify_account_and_read_only_scopes","grant_id":"<opaque-id>","granted_scopes":["<scope>"]}
```

An ineligible candidate SHALL receive `{"status":"not_eligible","reason":"<code>"}` with a bounded
reason: `unknown_slot`, `stdio`, `static_auth`, `non_https`, `disabled`, `removal_pending`,
`grant_missing`, `grant_expired`, `resource_mismatch`, `scopes_missing`, or `unavailable`. The
projection SHALL NOT contain raw provider diagnostics or an authentication URL.

`review_required` is mechanical eligibility, not attestation. The operator SHALL approve only a
known account and intended resource, exact scopes the provider enforces as read-only, and tools
whose arguments cannot make them write. If the account, scope semantics, or tool behavior is
uncertain, the operator SHALL NOT approve. The operator SHALL pin the inspected ID separately for
each intended client grant; inspection and server enablement SHALL NOT approve anything.

### REQ-MCPB-004: Bind to the Exact Saved Authorization

THE SYSTEM SHALL only use an eligible saved access bearer for native Streamable HTTP MCP. The broker
SHALL read it together with its metadata, disable state and pending removal in one consistent
lookup, retaining no bearer between local requests. It SHALL require the pinned grant ID, matching
canonical resource (including path and query), exact nonempty set of approved scopes and an
unexpired token. It SHALL refuse missing, disabled, pending-removal, replaced, or unprovable grants.
Slot name, token equality, and retained client registration SHALL NOT establish grant continuity.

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

WHEN policy and saved-grant checks pass, THE SYSTEM SHALL independently initialize one
request-scoped session at the configured HTTPS endpoint and use native MCP JSON-RPC initialization,
session headers, and POST JSON or SSE exchanges for `tools/list` and, if admitted, at most one
`tools/call`. It SHALL NOT use a live ordinary session, the ordinary MCP supervisor, inherited
proxies, redirects, a detached GET stream, server-initiated capabilities, automatic upstream
retries, or OAuth recovery. It SHALL NOT use a refresh token, OAuth registration, discovery of an
authorization server, callback or login flow. Stdio, legacy HTTP+SSE and static/no-auth HTTP are not
alternate broker transports.

THE SYSTEM SHALL bound session time, frame size, and catalog size and pagination. For an SSE POST
reply, it SHALL validate the entire HTTP response body within those limits before accepting the
correlated result. It SHALL refuse a malformed, duplicate, incomplete, or detectably changing
catalog rather than authorize a call from it. It MAY send one bounded best-effort session `DELETE` only with the still-eligible exact session
bearer. Cleanup SHALL NOT require sign-in or retries.

### REQ-MCPB-006: Discover and Call with Pinned Revisions

THE SYSTEM SHALL accept one UTF-8 JSON object terminated by LF per connection and return at most one
LF-terminated JSON object, then close. The limits including LF SHALL be 64 KiB per request and 256
KiB per reply. The v1 request shapes are:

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
| `reauth_required` | No usable saved access token: missing, expired, rejected, or upstream insufficient scope. Check ordinary Phoenix; there is no broker login or scope request. |
| `upstream_forbidden` | The upstream returned HTTP 403 without a recognized insufficient-scope challenge. |
| `denied` | The alias or tool is not granted, or the saved grant is disabled, pending removal, or has the wrong resource or scopes. |
| `unauthenticated`, `invalid_request`, `unsupported_version` | Key, request, or version rejected. |
| `busy`, `unavailable`, `deadline_exceeded` | Capacity, transport/catalog or time failure. Saturation or a hard deadline may instead close the connection. |
| `tool_rejected`, `invalid_result`, `too_large` | Upstream rejected the call, the result profile was invalid, or a size limit was reached. |

`dispatch` SHALL describe only `tools/call`: `not_sent` if no call was sent (including discovery
failures), `sent` if a reply confirms a call was sent, and `unknown` if it may have been sent but
there is no confirmed reply. `sent` does not imply success. EOF or timeout without a reply SHALL NOT
be treated as evidence of non-dispatch or as an empty result. Clients SHOULD use a timeout no
greater than twelve seconds and honor any shorter application deadline; the broker SHALL NOT replay
a call automatically.

THE SYSTEM SHALL NOT expose credential material, account identifiers, upstream session IDs, or raw
upstream diagnostics as broker metadata. Broker telemetry and transport diagnostics SHALL contain
only bounded classifications and timing, not keys, credentials, request or result payloads, or
upstream diagnostic strings.

## Scope Boundaries

The broker does not interpret provider-specific fields or application cursors. A paginated
integration needs a documented cursor that works across fresh sessions and a client that can
validate complete coverage without guessing. No upstream provider, cursor, or snapshot consistency
is implied by the broker protocol. The broker adds no database downgrade, offline-restore,
live-replacement, or shared-database ownership guarantees; see
[Compatibility](../compatibility/requirements.md).
