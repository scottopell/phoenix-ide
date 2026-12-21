# Local MCP capability broker: client v1

The optional broker lets a same-host Linux or macOS program call selected read tools on native Streamable HTTP MCP servers. It is not an MCP server, an owner API client, or a conversation. It never sends OAuth credentials to the program or starts a login. This document specifies the wire contract; do not enroll a real client using the synthetic example.

## Configure and inspect

1. Use a disposable Phoenix instance and a local synthetic HTTPS MCP fixture. The fixture advertises `list_events`, returns machine-readable pages, and accepts only its seeded fake bearer for a saved `calendar.read` grant. Use the project's test harness; it uses a private fixture CA and a disposable DB. Do not change a machine's trust store, use a live provider, or add a real token.
2. While Phoenix is running, inspect one exact saved slot through the existing owner `GET /api/mcp/status?broker_grant=fixture-slot`. Connect directly from the same host, use verified TLS and existing owner authentication (or a direct passwordless loopback development instance). Do not forward this mode through a proxy; a loopback proxy that removes all forwarding information cannot prove the origin of a relayed request. `{"status":"review_required","reason":"verify_account_and_read_only_scopes","grant_id":"<saved-id>","granted_scopes":["calendar.read"]}` means the grant can be considered, not that Phoenix verified an account or the meaning of its scopes. In a non-fixture setup the operator must know which account owns the saved authorization and review the scopes and the exact tools; if unknown, do not approve. Noncandidate status gives a reason such as `stdio`, `static_auth`, `non_https`, `disabled`, `removal_pending`, `grant_missing`, `grant_expired`, `resource_mismatch`, `scopes_missing`, `unknown_slot` or `unavailable`. Inspection sends no upstream requests.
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

Broker v1 requires an exact HTTPS endpoint, an eligible saved native OAuth grant (resource and exact read-only scopes), tools reviewed for read-only behavior, and JSON object results. Upstream must support fresh sessions and, for paginated tools, cursors that work across sessions. SSE POST responses must finish within the request deadline; a result event on a stream that stays open is not enough. Native static/no-auth HTTP, stdio (including `mcp-remote` for legacy HTTP+SSE), mixed or unverified scopes, prose-only results and upstreams that require server-initiated requests are outside v1. An ordinary Phoenix connection being ready is not enough. A fresh authorization replaces the saved grant even in the same slot with the same scopes; explicit reapproval is required. Same-grant refresh does not change approval. The broker is not host isolation from programs that can read the same local files as the client or operator.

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
- `reauth_required`: grant absent, expired, rejected or upstream insufficient scope. Check ordinary Phoenix; no sign-in URL is returned. A plain upstream 403 is `upstream_forbidden`.
- `denied`, `unauthenticated`, `invalid_request`, `unsupported_version`, `busy`, `unavailable`, `tool_rejected`, `invalid_result`, `too_large`, `deadline_exceeded`.

## Check local approval before serving cached data

`check` is an optional v1 operation. Existing `discover` and `call` requests and replies are unchanged. Before serving cached data, send the same alias, exact tool and source revision saved at acquisition, with the usual broker key:

```json
{"v":1,"token":"<client-key>","op":"check","server":"demo-calendar","tool":"list_events","source_revision":"<source>"}
{"v":1,"ok":true,"status":"locally_eligible"}
```

It checks and returns only the local approval verdict: the client can still use that tool with that saved source, pinned grant and exact scope set. It does not read the bearer or contact the upstream. It cannot check upstream revocation, the current tool schema, whether the service is up, or whether cached data is fresh. Apply your own age and coverage rules after a successful check. It is not a lease.

Refusals use the usual error envelope with `dispatch:"not_sent"`. An older broker can return `invalid_request`. A client that requires the check must withhold the cached data on any refusal, timeout, EOF, or unrecognized reply; don't substitute `discover` or treat a failure as permission. A client's normal acquisition still uses `discover` and `call` to check the live tool schema and fetch data.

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
