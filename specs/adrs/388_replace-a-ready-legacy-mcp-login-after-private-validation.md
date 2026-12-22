# ADR-388: Replace a ready legacy MCP login after private validation

- **Status:** Accepted
- **Date:** 2026-12-22
- **Affects:** REQ-MCP-005, REQ-MCP-007, REQ-MCP-011–014, REQ-MCP-022

## Context

A native-user HTTP OAuth login can serve ordinary MCP calls while lacking the
issuer, token endpoint and client ID from its original authorization-code
exchange. Ember and named Coordinator references cannot accept that grant
([ADR-385](385_ember-may-reference-a-pinned-native-user-oauth-mcp.md),
[ADR-386](386_named-coordinators-pin-native-user-oauth-mcp-references.md)).
A refresh cannot establish missing exchange provenance. Settings sign-in is
available for blocked connections, but a working legacy login should not need
to be removed to obtain a grant that can be reviewed.

## Options considered

- **Remove the old login or put the slot into blocked sign-in first.** Reuses
  the first sign-in lifecycle but disrupts a working login even if the owner
  cancels or the provider never issues a usable replacement.
- **Privately validate, save under the slot lock, then use ordinary publish.**
  `Publish` does not accept a Ready actor, and recovery can claim the epoch
  without the slot mutation lock. A stale callback could save after recovery
  wins; rechecking after the save cannot undo the write. Claiming recovery
  first would instead retire the working transport on a failed save.
- **Privately validate, then ask the Ready supervisor to replace its login
  (chosen).** The actor orders the final check, conditional write, retirement
  and installation against recovery without adding a second serving lifecycle.

## Decision

Add **Sign in again** to Settings for the owner on an enabled, ready,
trusted native-user slot with a matching saved legacy grant and a usable scope
ceiling. Ordinary status exposes only the optional `can_reauthorize` hint;
only the owner POST starts consent. Keep the distinct intent in the existing
pending flow, without entering blocked sign-in. Use the explicit saved OAuth
scope set: no advertised defaults, step-up scopes, comma splitting or broker
scope limits. Reuse discovery, PKCE, callback and loopback protections.

Privately complete a finite authenticated initialize and tool list. A rejected
or stale candidate is never callable or advertised and is cleaned up separately
from the serving transport. In one supervisor operation under the slot mutation
fence, recheck the attempt's exact source, configuration, serving epoch and
installed predecessor, then conditionally replace the eligible saved row with a
fresh grant ID and original exchange target. **The successful conditional
saved-grant write is the commit.** Only then retire the old transport and
publish the prepared candidate in the new epoch. Keep ordinary recovery and
explicit retry on the new grant if installation fails; do not roll back.

The attempt uses the existing compatible client registration (the recorded
registration for a loopback grant), without changing it before cutover. The
conditional write verifies the full retained registration still matches.
Tool enable/disable shares the cutover guard, not the ordinary refresh lock.
Once started, a toggle completes its database and local update even if the
browser disconnects.

## Consequences

- Before the commit, a denied, abandoned, stale or failed attempt does not
  itself remove the saved login or retire the serving transport. The provider
  can still independently revoke or supersede the old login, and Phoenix
  cannot restore it or verify that the owner chose the same account.
- After the commit, a connection problem is distinct from a failed save. No
  earlier call is replayed, and already-dispatched work cannot be recalled.
- Pins and retained selections for the old grant do not transfer. The owner
  reviews and repins separately. No migration, second credential store or
  permanent shadow connection is needed.

## References

- [MCP requirements](../mcp/requirements.md#req-mcp-022-owner-sign-in-again-for-a-ready-legacy-oauth-slot)
- [MCP lifecycle](../mcp/mcp.allium)
- [Operator steps and qualification](../mcp/executive.md#replace-a-working-legacy-login-from-settings)
- [ADR-383: Bind local MCP capabilities to saved grants](383_bind-local-mcp-capabilities-to-saved-grants.md)
