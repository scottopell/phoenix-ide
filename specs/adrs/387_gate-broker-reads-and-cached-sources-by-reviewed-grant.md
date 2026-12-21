# ADR-387: Gate broker reads and cached sources by the reviewed grant

- **Status:** Accepted
- **Date:** 2026-12-21
- **Affects:** REQ-MCPB-001, REQ-MCPB-003–008

## Context

[ADR-383](383_bind-local-mcp-capabilities-to-saved-grants.md) requires an operator to pin a saved
OAuth grant and exact read-tool names for each broker client. It also limits eligibility to grants
whose scopes are read-only. Some providers issue a grant with both read and write scopes even when
a client needs just one read tool. A cached result has a separate problem: after a local approval
change, a client needs to know whether the record still belongs to an approved source without
opening a provider session or asking for owner access.

## Options considered

- **Require a provider-issued read-only grant.** This reduces the bearer’s authority where the
  provider offers such a grant, but excludes individually reviewable read tools on bundled grants.
- **Infer a read-only subset from scope names, tool hints or arguments.** Names and hints are not
  proofs of effects, and dropping scopes from policy would no longer bind the complete saved grant.
- **Keep the exact grant pin and review individual tools (chosen).** The operator can approve read
  tools even when the saved bearer is broader. Phoenix continues to check the full scope set.
- **Use discovery or owner inspection to qualify a cache hit.** Discovery needs the upstream, and
  owner inspection neither authenticates the broker client nor checks its tool allowlist. A narrow
  broker check can answer the local eligibility question without either dependency.

## Decision

Replace only ADR-383’s read-only-scope constraint. The operator must verify the account, intended
resource, full scope set and each approved tool’s behavior for arbitrary accepted arguments. Unknown
account, scope meaning or tool effects must prevent approval. Select exact read-tool names per
client and pin the entire scope set and grant ID in existing policy. No new scopes, automatic
approval, scope taxonomy or argument policy is introduced. The setup and restart are explicit.

Keep the metadata-only direct owner route and fields. Bound the full scope text at 16 KiB, measured
as bytes of space-joined tokens, before projecting saved text to the broker. Use the same bound for
operator inspection, policy loading and admission. Distinguish metadata lookup/decode failure,
oversized scopes and invalid tokens rather than returning a shortened approval list.

Add `check` to v1 without changing `discover` or `call`. It authenticates the same client key and
checks the exact tool, source revision and saved grant using metadata only. It does not read the
bearer or make any upstream request. Only the exact local success allows a client that requires
this check to consider serving its cached record under its own age and coverage rules.

## Consequences

- A mixed grant can back an approved read, but the actual bearer still carries all of its
  authority. The reviewed tool allowlist is a broker-client boundary, not sandboxing of Phoenix or
  the provider.
- An unreadable, oversized or invalid scope list cannot be approved partially. Scope expansion and
  reduction still break the exact match; replacement of a grant still requires reapproval.
- Old v1 callers can keep using discovery and call unchanged. A cache client must withhold data
  when the check is unsupported, refuses, or has no recognized success reply. A success is not a
  lease or evidence of upstream schema, health, revocation status, or freshness.

## References

- [Broker requirements](../mcp-broker/requirements.md)
- [Broker client guide](../../docs/mcp-broker-client.md)
- [ADR-383: Bind local MCP capabilities to saved grants](383_bind-local-mcp-capabilities-to-saved-grants.md)
