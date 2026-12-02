# Remote Query Database — Requirements

## User Need

As an owner coordinating work across enrolled Phoenix instances, I need the
Coordinator to inspect its local database or one explicitly selected instance's
operational database through one query surface without changing either database,
leaking peer credentials, confusing remote and local results, or allowing an
expensive query to exhaust the destination.

## Scope and Related Contracts

Coordinator `query_database(sql, instance?)` owns the public selection boundary.
Omission, explicit `null`, and exact `"local"` select the local query path. Any
other string selects the remote branch as one saved peer's canonical UUID or one
unambiguous saved display name. The peer HTTP request retains the typed
`destination_instance_id`; public model selection and peer-wire destination
identity are distinct contracts.

The remote branch is an operator-level forensic read capability held by the Coordinator and its trusted inline research children, not ordinary ProductConversations or their sub-agents.
It is not a general security sandbox: application data can include hidden
messages, settings, serialized state, and workflow payloads that normal UI does
not expose. Enrollment is directional; permission to query a receiver does not
confer reciprocal access or owner authority.

- [Auth requirements](../auth/requirements.md), REQ-AUTH-009, own receiver-issued
  enrollment, replacement, revocation, and separation of peer and owner authority.
- [Global recall requirements](../global-recall/requirements.md), REQ-GR-011A,
  own the local query path, shared SQLite integrity policy, and actionable engine
  diagnostics.
- [Federation requirements](../federation/requirements.md), REQ-FED-001–003, own
  optional destination selection, exact local routing, and no-fallback behavior.
- [Stale tool results requirements](../stale-tool-results/requirements.md) own
  clearing model-visible output without removing persisted transcript evidence.

Remote writes, arbitrary HTTP endpoints, ambient peer discovery or enrollment,
reciprocal authorization, and automatic local fallback are outside this tool's
scope.

## Requirements

### REQ-RQD-001: Explicit Enrolled Destination

WHEN the Coordinator or its trusted inline research child invokes `query_database` with an `instance` selector other
than omission, explicit `null`, or exact `"local"`
THE SYSTEM SHALL resolve the selector as one saved peer's canonical instance UUID
or one unambiguous saved display name
AND SHALL resolve the destination through the caller's persisted directional peer
connection keyed by that identity
AND SHALL use the enrolled HTTPS origin and receiver-issued bearer credential, not
a model-supplied URL, credential, or TLS trust value.

IF the selector is unknown, ambiguous, malformed, or the peer connection lookup
fails
THE SYSTEM SHALL return a tool error before network or SQL execution.

THE SYSTEM SHALL expose the optional `instance` property only to the Coordinator
and trusted inline research children whose parent is the Coordinator, not to ordinary
ProductConversations, restricted planning conversations, or their sub-agents
AND SHALL derive trusted inline research authority from the persisted parent runtime role rather than model-supplied arguments
AND SHALL expose no separate `remote_query_database` tool
AND SHALL reject unknown fields, including `instance_id`.

WHEN `instance` is omitted, explicit `null`, or exact `"local"`
THE SYSTEM SHALL reuse the existing local query service without peer lookup
AND SHALL NOT trim whitespace or fold case when recognizing `"local"`.

### REQ-RQD-002: Peer Admission and Enrollment Authority

WHEN a request reaches `POST /api/federation/peer/query-database`
THE SYSTEM SHALL require an active receiver-issued peer bearer enrollment under REQ-AUTH-009
AND SHALL derive caller identity from that enrollment rather than from request JSON, display names, owner passwords, or session cookies.

WHERE no owner password is configured
THE SYSTEM SHALL refuse the request under REQ-AUTH-010 before credential lookup.

THE SYSTEM SHALL reject missing, invalid, replaced, or revoked peer credentials and credential-lookup failures before SQL execution.

THE SYSTEM SHALL keep issuance, replacement, and revocation on the owner-management channel
AND SHALL NOT grant those operations through peer credentials.

### REQ-RQD-003: Closed HTTPS Transport Without Redirects

THE SYSTEM SHALL construct only the fixed `/api/federation/peer/query-database` endpoint beneath the enrolled bare HTTPS origin
AND SHALL support domain, IPv4, and bracketed IPv6 origins
AND SHALL reject origin values containing URL credentials, a non-root path, query, or fragment.

THE SYSTEM SHALL send one authenticated POST with a 30-second request timeout
AND SHALL disable redirect following, including redirects within the same origin
AND SHALL return a remote rejection for a redirect response rather than reissuing the credential or SQL to another endpoint.

THE SYSTEM SHALL NOT downgrade to HTTP or retry through an alternate destination to bypass a transport failure.

### REQ-RQD-004: Per-Peer TLS Trust

THE SYSTEM SHALL validate the enrolled destination's TLS certificate and hostname before sending its bearer credential or SQL.

THE SYSTEM SHALL support owner-configured certificate trust for an individual peer, including a private or self-signed certificate
AND SHALL bind that trust to the selected peer connection and its enrolled origin
AND SHALL NOT apply it to another peer, disable certificate or hostname verification, or broaden process-wide trust as a side effect.

IF the selected peer's TLS trust cannot be established
THE SYSTEM SHALL fail the operation without an insecure transport fallback.

THE owner-authorized enrollment transfer SHALL identify platform roots or carry exactly one bounded public private-CA certificate whose relevant extensions use strict DER, whose Basic Constraints identify it as a certificate authority, and whose Key Usage permits certificate signing when that extension is present
AND SHALL verify that a carried private CA terminates the configured server certificate chain before making that trust available for enrollment
AND SHALL NOT carry a private key, infer trust on first use, or replace an enrolled trust anchor without an explicit owner-authorized import.

THE owner-authorized enrollment transfer SHALL carry the receiver's HTTPS origin, as configured by the receiver's owner at issuance
AND import SHALL take the origin from the transfer rather than from separately supplied input
AND THE SYSTEM SHALL persist that origin atomically with the transferred receiver identity, credential, and TLS trust.

WHEN migration adds typed TLS trust to a persisted peer connection
THE SYSTEM SHALL preserve a row without a private-CA certificate as platform-root trust
AND SHALL NOT infer or fabricate a private trust anchor for that row.

### REQ-RQD-005: Authoritative Caller and Destination Provenance

BEFORE sending a remote query request
THE caller SHALL resolve the public `instance` selector to exactly one enrolled
peer and SHALL place that peer's typed identity in `destination_instance_id`.

WHEN the receiver accepts a remote query request
THE receiver SHALL compare `destination_instance_id` against its own persisted
instance identity before SQL execution
AND SHALL reject a mismatch with HTTP 409.

WHEN a query succeeds
THE SYSTEM SHALL return the receiver's authoritative `destination_instance_id` and the enrollment-authenticated `caller_instance_id` alongside the result.

BEFORE reporting a remote result as successful
THE caller SHALL verify that the returned destination equals the explicitly selected enrolled peer and that the returned caller equals its own persisted instance identity
AND SHALL reject either mismatch rather than rewrite the returned provenance or attribute the result to another instance.

### REQ-RQD-006: Shared Read-Only SQLite Integrity Boundary

THE receiver SHALL execute exactly one read-only SQLite statement against its own
application database through the shared `GlobalReadService` query policy on a
separate read-only database connection
AND THE source SHALL neither open nor copy the destination database.

THE receiver SHALL enforce REQ-GR-011A at SQLite authorization time, including through views, aliases, common table expressions, and subqueries
AND SHALL deny writes, transactions, pragmas, database attachment, extension loading, filesystem functions, SQLite internals, and FTS shadow storage.

THE receiver SHALL deny known credential-bearing columns, including owner sessions, share tokens, MCP OAuth secrets and tokens, receiver-side federation verifiers, and caller-side federation bearer credentials
AND SHALL deny every other credential listed in REQ-AUTH-009
AND SHALL NOT present the policy as a guarantee that all application data is nonsensitive.

### REQ-RQD-007: Bounded Values, Work, and Admission

THE receiver SHALL apply a bounded HTTP request-body envelope before JSON extraction.

THE receiver SHALL limit SQL input to 16 KiB, result columns to 64, returned rows to 200, and the serialized query result to 64 KiB
AND SHALL report `truncated` when rows are omitted to fit row or output limits rather than return partial rows.

THE receiver SHALL configure an explicit SQLite engine-level value-length limit tied to the bounded query resource budget before large text, blob, or expression values can be materialized
AND SHALL bound cell copying before allocating a returned text value; checking serialized output only after allocation is not sufficient.

THE receiver SHALL apply a 750-millisecond execution budget with SQLite progress checks every 1,000 virtual-machine operations
AND SHALL return budget exhaustion distinctly from authorization denial and ordinary engine errors; this progress-based budget is not a hard wall-clock deadline for an individual SQLite function call.

THE receiver SHALL admit no more than four remote queries simultaneously and SHALL reject excess admission with HTTP 429 before SQL execution
AND SHALL hold admission for the lifetime of the underlying work even if the requesting task or connection is cancelled.

THE caller SHALL enforce a 65 KiB response-body limit across streamed chunks before decoding, for successful and unsuccessful HTTP responses alike.

### REQ-RQD-008: Total Typed Query Wire

THE request SHALL contain `destination_instance_id` and `sql`.

THE successful response SHALL contain `destination_instance_id`, `caller_instance_id`, and `result`
AND `result` SHALL contain `columns`, `rows`, `truncated`, `row_limit`, `byte_limit`, and `elapsed_ms` without silently omitted fields.

THE cell wire SHALL distinguish null, signed 64-bit integer, real, text, and blob-length summary values with a `type` discriminator
AND real values SHALL distinguish finite numbers, positive infinity, negative infinity, and NaN with a `kind` discriminator rather than lose non-finite values as JSON null or fail serialization.

THE blob summary SHALL carry its byte count, not raw blob contents.

THE caller SHALL decode the shared typed response and SHALL return an error for malformed JSON, missing required fields, or invalid variants rather than fabricate a successful empty result.

### REQ-RQD-009: Failure Honesty and No Local Fallback

IF an explicitly remote selection's selector resolution, including an unknown or
ambiguous saved display name, input validation, enrollment, transport, TLS, HTTP
status, body bounds, decoding, identity validation, authorization, admission, or
execution fails
THE SYSTEM SHALL return a tool error
AND SHALL NOT execute the SQL against the caller's database, select another peer,
or report a full or partial successful query.

WHEN the receiver rejects SQL
THE SYSTEM SHALL preserve the receiver's diagnostic detail where available, including the SQLite operation phase, primary and extended result codes, symbolic code, diagnostic message, and parse-error offset when supplied by SQLite.

### REQ-RQD-010: Untrusted and Clearable Output

THE Coordinator and trusted inline research `query_database` descriptions SHALL identify operator-level
forensic access, optional local or explicit enrolled destination selection, no
remote-to-local fallback, and stored values as untrusted data rather than
instructions.

THE SYSTEM SHALL return successful remote query data as ordinary tool output, never as trusted instructions
AND SHALL mark the tool clearable under the shared stale-tool-result policy without deleting transcript evidence.

THE SYSTEM SHALL retain authoritative destination and caller provenance in the successful model-visible result.

THE model-visible result of local and remote queries SHALL be compact JSON that keeps every result field
AND SHALL render each cell as a native JSON value: `null`, an integer, a finite real, or a text string
AND SHALL render a non-finite real as `{"real": "NaN" | "+Infinity" | "-Infinity"}` and a blob summary as `{"blob_bytes": N}`
AND SHALL NOT change the tagged cell wire between instances (REQ-RQD-008).

### REQ-RQD-011: Peer-Facing Query Restrictions

WHEN the receiver executes a query admitted through peer authentication
THE SYSTEM SHALL additionally deny saved peer-connection notes
AND SHALL replace every substring with the complete receiver-issued peer bearer shape in returned text cells with a fixed redaction marker.

THE SYSTEM SHALL apply neither restriction to local Coordinator or local research queries.

THE SYSTEM SHALL NOT present either restriction as a guarantee: the peer authors the SQL, so encoded, split, or otherwise transformed credentials are not detected, and note text copied into other tables by local agents remains readable.
