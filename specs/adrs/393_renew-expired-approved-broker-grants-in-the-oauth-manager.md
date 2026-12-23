# ADR-393: Renew expired approved broker grants in the OAuth manager

- **Status:** Accepted; qualifies ADR-383's separation from the ordinary supervisor for credential renewal only
- **Date:** 2026-12-23
- **Affects:** REQ-MCPB-004–009, REQ-MCP-012

## Context

The local MCP broker can refuse an expired saved grant even though ordinary MCP shows Ready.
Ready describes a connection, not an unexpired broker bearer. A broker client needs to acquire
fresh data without opening a chat or giving it the owner's broader OAuth recovery authority.
For a legacy row, the slot, resource, grant ID and retained registration do not establish the
token endpoint used for the original grant.

## Options considered

- **Always refuse expiry.** Keeps the broker fully passive with respect to OAuth but makes a
  still-approved acquisition depend on separate ordinary activity or operator intervention.
- **Use ordinary challenge recovery or copy the exchange into the broker.** Ordinary recovery
  can rediscover the target or start consent. A broker-owned exchange would add another writer
  for rotating credentials and could race the manager or owner replacement.
- **Ask the existing manager for one pinned renewal before acquisition (chosen).** The manager
  already owns the slot, registration and credential rotation. Only the approved expired grant
  can trigger it, and the broker still opens its own read session.

## Decision

Allow an explicit, otherwise authorized `discover` or `call` to request renewal in process.
Bind the action to the live trusted native-user HTTPS definition, exact endpoint, slot and
supervisor epoch, saved grant ID and resource, complete approved scopes, and the original
recorded issuer, token endpoint and matching registration. An unverified binding cannot trigger
an exchange. Recheck under the manager's slot mutation fence and again before any broker session
opens. Use the manager's retained-response and conditional-save path so a timed-out waiter cannot
lose a consumed rotation or overwrite a replacement. The manager returns a bounded outcome rather
than passing OAuth credentials to the broker through this command.

Do not use the ordinary serving session, start or wait for consent, probe MCP to discover OAuth
metadata, or replay an operation. A valid changed scope set can be persisted by the manager as
credential state, but changed or unprovable scopes deny the broker read. Keep the v1 error envelope
and `not_sent` evidence for pre-dispatch refusals. `check` and owner inspection stay passive.

Reconcile the saved rotation and serving bearer within the ordinary supervisor. Pause new sends
while the save is in progress. Install a valid same-grant rotation in place under a new epoch;
otherwise retire the old bearer if the saved state changed or cannot be verified. A delayed failure
from before reconciliation supplies no recovery or replay authority under the new epoch. Save first
as pending for broker use, then publish conditionally after installation; a process restart cannot
expose a rotation that never passed acceptance. Preserve bearer-specific rejection during temporary
suspension without treating it as a terminal absence of credentials.
The durable acceptance records a private identity for the exact OAuth registration. Later broker
reads of that rotation must match it and the live serving connection, even on a fresh request.

## Consequences

- Renewal uses part of the existing request deadline and does not imply upstream access. A new
  broker session still validates the tool and schema before at most one call.
- An expired legacy grant without the original target fails closed unless the ordinary lifecycle
  independently renews it. No target is inferred or backfilled. The owner can use existing Settings
  sign-in where eligible; a replacement receives a new ID and every affected client must repin.
- There is no new token store, public OAuth operation, background refresh schedule or change to
  Ember or named Coordinator admission. Ordinary owner authorization and replacement are unchanged.

## References

- [Broker requirements](../mcp-broker/requirements.md) and [ordinary OAuth requirements](../mcp/requirements.md#req-mcp-012-token-storage-refresh-invalidation-and-step-up)
- [ADR-383](383_bind-local-mcp-capabilities-to-saved-grants.md) for broker session isolation;
  [ADR-387](387_gate-broker-reads-and-cached-sources-by-reviewed-grant.md) for exact approved scopes
  and passive checks; [ADR-388](388_replace-a-ready-legacy-mcp-login-after-private-validation.md)
  for owner replacement of an eligible legacy login.
