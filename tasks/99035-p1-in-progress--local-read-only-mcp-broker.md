# Add an opt-in local read-only MCP capability broker

Give a same-host application a Unix socket key for explicitly approved MCP
read tools, without a conversation, owner access or upstream credentials.
Pin each client grant to a saved authorization ID. Refresh preserves it;
a replacement requires explicit reapproval. Reuse the existing owner's local
MCP status route for metadata-only inspection and the native MCP protocol for
fresh read sessions. Do not add a second OAuth owner, a network listener or
Coordinator powers.

Contracts: [broker requirements](../specs/mcp-broker/requirements.md),
[ADR-383](../specs/adrs/383_bind-local-mcp-capabilities-to-saved-grants.md), and
[v1 client guide](../docs/mcp-broker-client.md).

Validate with synthetic grants, Streamable HTTP MCP and a bounded calendar
traversal. Prove same-grant refresh, refusal after same-slot account replacement,
pagination/deadline coverage, and unchanged ordinary and Coordinator boundaries.
Require CI and an exact-head review before handoff. Stop at an open PR; no
merge, deployment or live activation.
