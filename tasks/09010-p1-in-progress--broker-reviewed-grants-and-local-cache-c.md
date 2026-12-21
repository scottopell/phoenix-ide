# Broker reviewed MCP tools and check local approval before serving cached data

Permit explicitly reviewed broker read tools on an existing mixed-scope OAuth
grant. Bind approvals to the exact grant, endpoint and full scope set. Return
bounded, actionable reasons when owner grant inspection cannot do that. Add a
v1 `check` operation for local source and tool eligibility, using only the broker
key and saved metadata. Do not contact the provider, attest freshness or change
existing discovery and call behavior.

See [broker requirements](../specs/mcp-broker/requirements.md),
[ADR-387](../specs/adrs/387_gate-broker-reads-and-cached-sources-by-reviewed-grant.md)
and the [v1 client guide](../docs/mcp-broker-client.md).

Verify synthetic mixed scopes, exact full-set matching, denied dispatch,
source/approval revocation, pre-existing v1 clients and structured pagination.
Ship through hosted CI and exact-head review. No real provider, grant, consent,
user settings, merge or deployment.
