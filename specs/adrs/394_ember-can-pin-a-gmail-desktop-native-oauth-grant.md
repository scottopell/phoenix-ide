# ADR-394: Ember may pin an exact-scope Gmail Desktop native OAuth grant

- **Status:** Accepted
- **Date:** 2026-12-21
- **Affects:** REQ-CEXT-010, REQ-MCP-023

## Context

ADR-389 excludes Gmail Desktop grants from Ember's native-user OAuth reference.
That exclusion prevents the already operator-controlled generic pin from using a
Gmail Desktop connection even when its saved grant has the exact readonly scope
set exercised by the synthetic MCP fixture. The proposed exception must not
create a Gmail-specific Ember capability, permission catalog or UI, and must
retain the source, grant-lineage, serving-session, and tool allowlist checks of
ADR-385.

The owner already has two ways to learn the exact saved grant reference: the
owner-only direct same-host `ember_grant` inspection and the successful native
sign-in attempt. An inspection-only workflow can make a fresh Desktop sign-in
hard to associate with its saved reference. A callback receipt is safe only
under the existing direct owner-authenticated/local callback gate; it must not
be put in callback URL parameters or expose credentials. Historical or
unverified grant IDs cannot be accepted as if they came from that verified
owner flow.

## Options considered

1. **Keep all Gmail Desktop grants excluded from Ember.** This preserves
   ADR-389's boundary but prevents the exact readonly saved grant from using the
   generic existing pin.
2. **Add Gmail-specific Ember policy, permissions, or UI.** Rejected because
   this duplicates the existing exact native-grant pin and creates a new
   authorization surface.
3. **Allow the generic Ember pin only for the exact fixture readonly scopes,
   retaining existing owner verification and pin checks (chosen).** This admits
   no broader Gmail grant and adds no new product surface.

## Decision

A Gmail Desktop grant MAY be referenced by Ember only through the existing exact
`native_http_oauth` reference and only when its scope set is exactly
`https://www.googleapis.com/auth/gmail.messages.readonly` and
`https://www.googleapis.com/auth/gmail.labels.readonly`. No other Gmail scope
set is eligible. This is generic native OAuth reference eligibility; it creates no
Gmail-specific Ember permissions, catalog entries, or UI. All source identity,
endpoint, grant identity, owner-inspection, allowlist, dispatch and session
checks in ADR-385 remain in force. Native config and sidecar revision binding
from ADR-389 remains in force. Other excluded audiences and uses are unchanged.

The existing owner-only direct same-host `ember_grant` inspection remains
unchanged in request shape, response shape and local authorization gates. A
successful native owner sign-in may show the exact nonsecret saved grant ID in
callback success HTML only when the existing direct owner-authenticated/local
gate is satisfied. Otherwise the receipt is absent. No callback URL parameter
or secret is added. A missing or unverified historical grant ID is not
retrospectively accepted. A fresh native sign-in through the existing native
connection removal/disconnect/sign-in workflow establishes the new lineage;
ordinary refresh remains in that lineage and does not require a new sign-in.

Activation remains the existing restart snapshot: source disable/removal takes
effect through ordinary MCP reconciliation, while pin removal takes effect after
the activation snapshot is replaced by restart. Neither operation recalls a
call already dispatched. Source/config drift or grant replacement fails closed.

## Consequences

- **Positive:** Ember can use only the precisely qualified Gmail readonly grant
  through the existing generic pin, with the existing owner verification and
  source-binding checks.
- **Negative:** Operators must perform a fresh native sign-in when a saved grant
  is unverified or replaced and update the exact pin; a historical ID cannot
  stand in for the owner receipt.
- **Neutral:** The inspection wire shape, ordinary OAuth refresh lineage,
  extension activation snapshot, and all unrelated audience exclusions remain
  unchanged. This decision does not claim implementation validation or live
  provider interoperability.

## References

- [Coordinator extension requirements](../coordinator-extensions/requirements.md)
  and [executive summary](../coordinator-extensions/executive.md)
- [MCP requirements](../mcp/requirements.md) and [MCP lifecycle](../mcp/mcp.allium)
- [ADR-385: Ember may reference a pinned native-user OAuth MCP connection](385_ember-may-reference-a-pinned-native-user-oauth-mcp.md)
- [ADR-389: Opt in to Gmail Desktop OAuth for native MCP](389_opt-in-gmail-desktop-oauth-for-native-mcp.md)
