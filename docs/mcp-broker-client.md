# Local MCP capability broker: client v1

The optional broker lets a same-host Linux or macOS program call selected read tools on native Streamable HTTP MCP servers. It is not an MCP server, an owner API client, or a conversation. It never sends OAuth credentials to the program or starts a login. This document specifies the wire contract; do not enroll a real client using the synthetic example.

## Configure and inspect

1. Use a disposable Phoenix instance and a local synthetic HTTPS MCP fixture. The fixture advertises `list_events`, returns machine-readable pages, and accepts only its seeded fake bearer for a saved `calendar.read` grant. Use the project's test harness; it uses a private fixture CA and a disposable DB. Do not change a machine's trust store, use a live provider, or add a real token.
2. Inspect one exact saved slot through the existing owner `GET /api/mcp/status?broker_grant=fixture-slot`. Connect directly from the same host using verified TLS and owner authentication (or direct passwordless loopback development HTTP), not through a proxy. Inspection sends `Cache-Control: no-store`, reads no credentials and makes no upstream requests. The fixture's response is shaped like `{"status":"review_required","reason":"verify_account_scopes_and_tools","grant_id":"<saved-id>","granted_scopes":["calendar.read"]}`. This lists a candidate, not an approval or proof of account identity.
3. In the disposable instance's trusted user Phoenix config root, provide `mcp-broker.toml` as below. The private socket parent must already exist with mode `0700`, owned by the Phoenix user, below a trusted, non-writable-to-others path. Use an absolute canonical path short enough for Unix sockets. Give the test consumer a separate 32-byte random key as 64 lowercase hex chars. `token_sha256` is the SHA-256 of the *decoded bytes*, in lowercase hex. Keep the key out of argv and logs; the config stores only its digest. Restart the disposable instance. Revoke by removing the client grant (or the broker file entirely) and restarting. Do not give the consumer the owner credential.

```toml
version = 1
enabled = true
socket_path = "/absolute/private-fixture-dir/broker.sock"

[servers.demo-calendar]
endpoint = "https://localhost:12345/mcp?resource=demo"
slot = "fixture-slot"
scopes = ["calendar.read"]

[clients.demo-consumer]
token_sha256 = "<64 lowercase hex>"

[clients.demo-consumer.grants.demo-calendar]
grant_id = "<saved-id>"
tools = ["list_events"]
```

**Review before approving.** Verify the account and endpoint, what the complete scope set permits, and what each approved tool can do with arbitrary accepted arguments. Don't approve if any of those are unknown or if any accepted argument can enable a write. A name, scope label or `readOnlyHint` isn't proof. For example, if a synthetic grant lists `calendar.read` and `calendar.write`, configure `scopes = ["calendar.read", "calendar.write"]` and `tools = ["list_events"]` to approve only that reviewed read tool. Leave `create_event` out. The broker uses the full bearer upstream; the allowlist restricts what the client can request, not what Phoenix or the provider can do. Programs that can read the same local files are not isolated by the broker.

**When inspection refuses.** A `not_eligible` response has only a bounded reason. The full scope list must fit in 16 KiB (16,384 bytes) with one ASCII space between tokens. The limit applies to inspection, policy and use, before saved scope text is copied out of the database query. Never truncate the list or copy just its read scopes into policy.

| Reason | What to check |
| --- | --- |
| `metadata_unavailable` | Phoenix couldn't read or decode the saved metadata locally. Check Phoenix's local database health and retry inspection; this is not a provider login prompt. |
| `scope_metadata_too_large` | The complete scope text exceeds 16 KiB. Do not approve it; use a separate grant only if the provider offers one with a reviewable complete scope set. |
| `scope_metadata_invalid` | The exact scope tokens cannot be verified. Do not guess or normalize them; inspect again only after the ordinary authorization has valid saved metadata. |
| `grant_missing`, `grant_expired`, `disabled`, `removal_pending`, `resource_mismatch`, `scopes_missing` | Check the saved authorization and slot in ordinary Phoenix. Inspection never renews a grant or starts sign-in. |
| `unknown_slot`, `stdio`, `static_auth`, `non_https`, `unavailable` | Check the exact saved slot, its connection type and whether Phoenix is on a supported host. |

Broker v1 requires an exact HTTPS Streamable HTTP endpoint, native OAuth and JSON object results. The upstream must support fresh sessions and, for pagination, cursors that work across sessions. SSE POST responses must finish within the deadline; a result event on a stream that stays open is not enough. Static/no-auth HTTP, stdio (including `mcp-remote` wrappers for legacy HTTP+SSE), prose-only results and upstreams that require server-initiated requests are outside v1.

## Expiry and owner sign-in

An authorized `discover` or `call` can renew an expired saved grant before acquisition. Phoenix's OAuth manager uses the recorded issuer, token endpoint and client for that same native-user HTTPS slot. It does not look for a new issuer, request consent or use the ordinary MCP session. The broker opens its own session only if the renewed bearer is usable and the grant ID, endpoint and full approved scope set still match. Renewal consumes part of the same request deadline. It does not need a chat turn or change the pinned source revision.

Owner inspection and `check` remain local. Until the grant is renewed, inspection can report `grant_expired` and `check` can return `reauth_required` / `not_sent` even while ordinary MCP shows Ready. Ready describes the connection, not broker eligibility. The broker does not run background renewal, renew on upstream rejection or replay a call.

These are separate signals: owner inspection says the saved grant is eligible to
**review**; the client's `check` says its exact approved source and tool still
pass **local clearance**; `discover`/`call` exercise the provider and current
schema. A local pass does not establish upstream access, complete results,
or verified automatic renewal. An expired `reauth_required` check does not
prove the refresh token is missing. The direct owner's fresh-scope ceiling view
is for consent review only, not another broker inspection or permission to use
an expired bearer.

An expired legacy grant without its original exchange target cannot be renewed by the broker. Don't toggle or reload a working slot to try to refresh it. If Settings offers **Sign in again** on an eligible Ready legacy slot, the owner can use it to replace the grant (see [ADR-388](../specs/adrs/388_replace-a-ready-legacy-mcp-login-after-private-validation.md)). Use the ordinary owner sign-in action if the slot is already unauthorized and Settings offers it instead. If neither is offered, ask the OAuth owner rather than deleting or editing the grant. Use the intended account; Phoenix cannot confirm it matches the old account, and the provider may revoke the old authorization before replacement completes.

A successful sign-in creates a new grant ID, even for the same account, endpoint and scopes. Verify the account, endpoint, complete scopes and tools; inspect the new ID through `broker_grant`; explicitly repin each intended client grant; then restart Phoenix and rediscover. Do not carry forward cached records or source revisions from the old grant. Ember and named Coordinator pins require their own owner review and approval; updating broker policy does not change them.

## Wire

Open the private Unix stream socket and send one LF-terminated UTF-8 JSON object. Read one LF-terminated JSON object, then close. Limits including LF: 64 KiB request, 256 KiB reply. The server has at most ten seconds from accept. Use a client timeout no greater than 12 seconds and honor any shorter application deadline. Saturation or a hard timeout can close the socket. Unknown outcome is not an empty result. The request key is not a Phoenix HTTP credential.

Discover:

```json
{"v":1,"token":"<client-key>","op":"discover","server":"demo-calendar"}
{"v":1,"ok":true,"source_revision":"<source>","tools":[{"name":"list_events","input_schema":{"type":"object"},"schema_revision":"<schema>"}]}
```

Call with the selected revisions and an arguments object:

```json
{"v":1,"token":"<client-key>","op":"call","server":"demo-calendar","source_revision":"<source>","tool":"list_events","schema_revision":"<schema>","arguments":{"calendar_id":"demo","start":"2030-01-01T00:00:00Z","end":"2030-01-02T00:00:00Z","page_size":25}}
{"v":1,"ok":true,"data":{"events":[{"id":"evt-001","start":"2030-01-01T09:00:00Z","end":"2030-01-01T09:30:00Z"}],"next_cursor":"demo-page-2"}}
```

`data` comes from MCP `structuredContent`, or, only when absent, one text content block containing one JSON object. A bad result or prose is not an empty page. `source_revision` and `schema_revision` are opaque selectors, not grants. A complete healthy discovery can advertise zero tools.

Errors look like `{"v":1,"ok":false,"code":"approval_required","dispatch":"not_sent"}`. `dispatch` describes only `tools/call`: `not_sent`, `sent` (confirmed upstream reply, not necessarily success), or `unknown` (may have sent). Do not replay automatically. Error codes:

- `approval_required`: saved grant replaced or lineage unavailable. Owner inspection/reapproval is needed, not a client login.
- `source_changed` / `stale_capability`: the pinned source or tool no longer matches. Do not continue an existing traversal with rediscovered revisions.
- `reauth_required`: no usable grant, including an expired grant the request cannot renew, definitive renewal rejection, or upstream insufficient scope. Check ordinary Phoenix; no sign-in URL is returned. A plain upstream 403 is `upstream_forbidden`.
- `denied`: the requested access is not approved, including when the complete scope set changes or cannot be verified.
- `unavailable` includes temporary renewal failure or a saved rotation that has not been accepted; owner inspection can report `rotation_pending`. A refused or interrupted handoff does not make that bearer available on restart; `deadline_exceeded` can include time spent waiting for renewal. A renewal refusal before the broker session reports `not_sent` if a reply is sent. EOF still says nothing about dispatch.
- `unauthenticated`, `invalid_request`, `unsupported_version`, `busy`, `tool_rejected`, `invalid_result`, `too_large`.

## Check local approval before serving cached data

`check` is an optional v1 operation. Existing `discover` and `call` requests and replies are unchanged. Before serving cached data, send the same alias, exact tool and source revision saved at acquisition, with the usual broker key:

```json
{"v":1,"token":"<client-key>","op":"check","server":"demo-calendar","tool":"list_events","source_revision":"<source>"}
{"v":1,"ok":true,"status":"locally_eligible"}
```

It checks and returns only the local approval verdict: the client can still use that tool with that saved source, pinned grant and exact scope set. It does not read the bearer or contact the upstream. It cannot check upstream revocation, the current tool schema, whether the service is up, or whether cached data is fresh. Apply your own age and coverage rules after a successful check. It is not a lease.

Refusals use the usual error envelope with `dispatch:"not_sent"`. An older broker can return `invalid_request`. A client that requires the check must withhold the cached data on any refusal, timeout, EOF, or unrecognized reply; don't substitute `discover` or treat a failure as permission. A client's normal acquisition still uses `discover` and `call` to check the live tool schema and fetch data.

The [Python example](../scripts/examples/mcp_broker_inventory.py) includes `check_cached_source` for a consumer that already has the exact alias, tool and source revision from a successful acquisition. It takes a `remaining()` callback that returns the time left on the consumer's monotonic deadline or raises `Incomplete` when time runs out. It returns normally only for the exact success above; `Incomplete` means do not serve the record. The CLI below only acquires fresh data and does not store snapshots.

## Synthetic inventory coverage

Start one four-second monotonic deadline **before discovery**. Use only time remaining for socket open, I/O and validation on every page. Query fake calendar `demo` by event start in a UTC half-open `[start,end)` window at most 31 days. Use 25 rows per page and at most 10 pages. Omit `arguments.cursor` first; then send each previous `data.next_cursor` with the same query and revisions. Validate order `(start,id)`, bounds, unique event IDs, timestamps and cursor progress. Only a valid page with a literal null `next_cursor` makes the requested window complete (possibly empty).

On a deadline, changed source, bad page or exhausted pagination, report `incomplete` with the window, failing page and reason. Don't wait out the broker's longer timeout, publish partial events as complete, or append a replacement account's page to an old result. A separately managed last complete snapshot, if a consumer has one, is a distinct timestamped result, not proof this acquisition succeeded. This example adds no background service or cache.

From a checkout, run the disposable Unix-socket/TLS fixture tests with
`cargo test -p phoenix_ide --lib mcp_broker::service::tests`. They create their own
private socket and seed fake grants through the production grant writers. Add
`-- --include-ignored` with Python 3.10+ on `PATH` to run the
[standalone example](../scripts/examples/mcp_broker_inventory.py) against that
same fixture. It checks a complete two-page scan and a terminal page the server
can return within its own deadline but after the client's four seconds. The test
creates its own private key file and cleans up its socket.
