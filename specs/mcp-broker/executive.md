# Local Read-Only MCP Capability Broker — Executive Summary

The broker lets a same-host program discover and call explicitly approved MCP read tools, and
check whether a previously acquired source is still approved locally. The operator pins the saved
OAuth grant per client and records the full scope set, which may include write scopes. Refresh can
rotate tokens without changing approval; a fresh authorization requires reapproval even when the
endpoint and scopes are identical. No model or conversation is involved.

Start with the [v1 client and synthetic inventory recipe](../../docs/mcp-broker-client.md). The
fixture uses a fake calendar, not a Phoenix calendar integration. For grant inspection, send
`GET /api/mcp/status?broker_grant=<url-encoded-slot>` directly over the existing verified TLS owner
channel or direct loopback development HTTP; do not proxy it or give the consumer the owner
credential. `review_required` shows the complete scope list for the operator to verify along with
account and tool behavior; it does not approve use. A local `check` never reads the bearer or
contacts the provider. It cannot establish upstream health, current schema, revocation status or
freshness. The recipe does not qualify any live provider.

## Status and Remaining Gates

The broker defaults to off. The table separates the existing paths from expired-grant acquisition.
The Python/Unix/TLS fixture is a separate local run because it requires a four-second wall-clock
budget.

| Requirement | Source to inspect |
| --- | --- |
| REQ-MCPB-001: Policy | `Policy::load`, `Policy::authorize`; one startup snapshot for discover, call and check. |
| REQ-MCPB-002: Local transport and host lifetime | `Listener::bind`, `Listener::serve`, `Host::stop`; the listener admits at most eight connections and closes excess connections without a `busy` reply. |
| REQ-MCPB-003: Owner inspection | `mcp_status`, `inspect`, `McpClientManager::broker_review_source`, `Database::mcp_broker_grant_metadata`; separate from ordinary status. The scope list is complete within the 16 KiB scope-text bound; unreadable, oversized and invalid metadata have distinct reasons. |
| REQ-MCPB-004: Grant binding | `Service::eligible`, `Service::check_bearer`, `Database::mcp_broker_grant`; OAuth exchange/refresh lineage is specified by REQ-MCP-012. |
| REQ-MCPB-005: Upstream session | `ReadSession::open`, `ReadSession::catalog`, `ReadSession::call`; the adapter caps a frame at 512 KiB and a catalog at 1 MiB, 16 pages and 512 tools. The smaller local reply cap still applies. |
| REQ-MCPB-006: Discover and call | `Request`, `Service::connected`, `source_revision`, `schema_revision`. |
| REQ-MCPB-007: Results and failures | `Reply`, `object_result`, `dispatch_state`; no provider-specific output mapping. |
| REQ-MCPB-008: Local eligibility check | `Request`, `Reply`, `Service::run`, `Database::mcp_broker_grant_metadata`; no upstream I/O. |
| REQ-MCPB-009: Expired-grant acquisition | [ADR-393](../adrs/393_renew-expired-approved-broker-grants-in-the-oauth-manager.md). OAuth-manager ownership and exact-build runtime verification pending. |

The renewal contract lets an explicit `discover` or `call` ask the existing OAuth manager to renew
an otherwise eligible expired native-user HTTPS grant against its recorded target. It does not
borrow the ordinary session, start consent or broaden scope. Owner inspection and `check` stay
passive. An expired legacy grant still fails closed; the owner's existing sign-in path is separate
and produces a new ID that must be reviewed and repinned.

Record local disposable loopback evidence for REQ-MCPB-009 before treating it as verified:

- On one connected grant after expiry, `check` and owner inspection make no network requests. An
  explicitly approved acquisition makes one token exchange, uses the same grant ID and rotated
  bearer in a separate session, and performs only the intended read. Concurrent first acquisitions
  do not spend the same rotating refresh token twice; unexpired and legacy paths do not trigger
  broker renewal.
- Wrong client key, tool, source revision, endpoint or scopes, owner replacement in progress,
  disablement, removal and grant replacement block stale dispatch; a known mismatch before exchange
  also blocks the token request. Exercise changes before and during the exchange, plus changed or
  unprovable response scopes. Verify bounded v1 codes and `not_sent` evidence, no consent or probe,
  and no replay after an uncertain call.
- Simulate definitive and transient failures, waiter deadline and a credential-store write failure.
  Verify the manager retains a successful rotation for conditional persistence without repeating
  the exchange or overwriting a newer grant. Run ordinary MCP and named Coordinator regressions.

These are verification gates, not results or live-provider qualification.

Existing broker verification gates:

- **Grant lifecycle and inspection:** synthetic old-database migration preserving grants,
  registrations, and pending removals; same-grant rotation and late-refresh refusal after
  replacement/deletion through production persistence paths. Exercise the exact owner route on a
  running disposable instance with the broker off, including direct peer/auth checks, unchanged
  ordinary status, no secret output and no upstream I/O. Verify lookup and decode failure, a
  complete list with more than 32 scopes, the exact 16 KiB boundary, invalid tokens and no scopes.
- **Complete traversal over real sockets:** synthetic TLS Streamable HTTP through the Unix socket,
  POST JSON and SSE, structured and JSON-text results, and a mixed-scope grant that advertises a
  write tool upstream but permits only reviewed reads through the broker. Prove the
  demo completes across a same-grant refresh, never accepts a plausible terminal page from a
  replacement grant (including after reapproval), and stops at the example's four-second total
  deadline even when the broker could later return a valid page. Run the disposable
  inspect/configure/discover/call/revoke sequence without touching real credentials or user
  configuration.
- **Local cache eligibility:** exercise `check` with an unavailable upstream and verify no bearer
  read or upstream I/O on success or refusal. Verify refusal after replacement, rebind, scope
  changes, local disable/removal/expiry, and client key or tool approval removal on restart. Verify
  that cache clients withhold data on refusal, timeout, EOF and unexpected replies.
- **Refusal and shutdown:** exercise bad keys/peers, policy and catalog refusals, bearer
  expiry/removal, stale capabilities, redirects, auth rejections, deadlines, size bounds, socket
  ownership, restart and shutdown. Assert no disallowed dispatch or replay and scan logs for
  synthetic credential, payload and upstream-diagnostic sentinels. Run the ordinary MCP and
  Coordinator regressions; distinguish the Linux and macOS checks actually run.
- **PR gates:** record `./dev.py` validation and required CI on the final head; run Codex on the
  exact final base/head and repeat review and checks after fixes. Report unavailable gates
  separately. Delivery stops at an open PR, before merge, deployment or activation.

## Supported Integrations

V1 needs a native HTTPS Streamable HTTP endpoint, a saved resource-bound OAuth grant, and reviewed
read tools that return JSON objects. The allowlist gates exact tool names, not the effects of their
arguments. Do not approve unverifiable scopes, accounts or tools. An ordinary connected MCP session
is not sufficient. Static or no-auth HTTP, stdio and its wrappers, prose-only results,
session-bound application cursors, and required server callbacks do not qualify. Report incomplete
coverage instead of switching to owner chat, a subprocess, or a different account.

See [requirements](requirements.md),
[ADR-383](../adrs/383_bind-local-mcp-capabilities-to-saved-grants.md), and
[ADR-387](../adrs/387_gate-broker-reads-and-cached-sources-by-reviewed-grant.md).
