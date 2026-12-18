# ADR-383: Bind local MCP capabilities to saved grants

- **Status:** Accepted
- **Date:** 2026-12-17
- **Affects:** REQ-MCPB-001–007, REQ-MCP-012/013

## Context

A same-host program needs a narrow path to read from MCP without access to owner APIs,
conversations, models, or upstream credentials. Ordinary MCP configuration merges sources and is not
an approval record. An OAuth row saved under a server name can change accounts after a new sign-in
without changing its URL or scopes. A paginated client could otherwise combine pages from two
accounts and report a complete result.

## Options considered

- **Use owner chat or the connected MCP manager.** Both reuse what Phoenix already runs, but expose
  broader authority or let conversation configuration and recovery confer broker rights. Pinning a
  server name, URL and scopes would not distinguish replacement from refresh.
- **Reuse Coordinator extension activation.** It already isolates trusted definitions and tool
  allowlists, but those grants belong to conversation identities and its separate pool rejects
  OAuth. Local clients should not inherit that authority or change how it works.
- **Build a second MCP server, or expose HTTP over the socket.** This offers a familiar protocol but
  adds multiplexing, routing and negotiation for a client that only needs two operations.
  Reimplementing MCP on the upstream side would also duplicate existing protocol behavior.
- **Host a narrow Unix-socket broker and pin the exact saved grant.** Clients get explicit read-tool
  access without inheriting either the owner's session or the ordinary configuration. The cost is
  one operator approval per client grant and fresh upstream setup for each request.

## Decision

Host the broker in Phoenix, with no dependency on a conversation or on the ordinary MCP supervisor
for discovery or dispatch. Put `discover` and `call` on a same-UID Unix socket with separate client
keys and one opt-in user policy. That file defines the exact HTTPS endpoint, saved slot and scope
set per alias, and pins the grant ID and reviewed tools per client. Reuse native `phoenix-mcp`
request framing, correlation and session handling in a request-scoped upstream adapter. The adapter
borrows only the eligible access bearer and never connects via stdio, runs OAuth recovery or replays
a call.

An authorization-code exchange creates a new saved grant identity; refresh updates only its
predecessor and preserves that identity. A migration assigns distinct IDs without inferring account
ownership or granting access. Use the existing owner MCP status route for a direct, same-host,
metadata-only review of one slot. The operator, not the status route, attests the intended account
and the provider's read-only scope/tool behavior. Do not add an approval endpoint. The source
revision selects the pinned authorization across requests; it never substitutes for approval.

## Consequences

A new sign-in cannot silently redirect a client's traversal. Ordinary refresh can rotate tokens
without invalidating approval, but an ineligible or changed bearer is never swapped into an already
initialized session. Revocation after dispatch cannot take back a read.

Only upstreams with native HTTPS Streamable HTTP, an eligible read-only saved OAuth grant and object
results fit this broker. Paginated clients need cursors that work across sessions. Phoenix cannot
identify an account behind a grant or compensate for an upstream that changes the account behind
that same grant or does not enforce read-only authority. The same-host boundary does not isolate
processes with access to the same user files. The forward migration does not add rollback, restore
or simultaneous-writer support.

## References

- [Broker requirements](../mcp-broker/requirements.md) and [ordinary MCP
  requirements](../mcp/requirements.md)
- [ADR-375: Native user MCP config](375_load-mcp-servers-from-native-user-config.md), [ADR-377:
  Coordinator extension
  activation](377_coordinator-extensions-are-operator-activated-and-source-bound.md), [ADR-381:
  Named Coordinator access](381_named-coordinators-use-owner-chat-and-product-bound-tools.md)
