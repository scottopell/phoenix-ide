# ADR-399: Explicit owner replacement of a bound native MCP login

- **Status:** Accepted; extends ADR-388 and preserves ADR-396's legacy path
- **Date:** 2026-12-24
- **Affects:** REQ-MCP-022, REQ-MCP-023, REQ-CEXT-010

## Context

A working native MCP login can predate the owner's need for an exact-save
receipt to review a grant for Ember. Refresh cannot establish fresh consent;
removing the slot to force sign-in risks an outage and discards the saved
predecessor. Phoenix does not have an account-identity comparison for this flow.

## Options considered

- Treat the new sign-in as proof of account continuity. Rejected: the native
  slot cannot compare provider accounts, and old approvals must not transfer.
- Remove and recreate the slot. Rejected: this discards the working connection
  before the replacement is validated.
- Explicitly replace the login in the existing slot, keeping the old grant
  until a validated conditional save.

## Decision

Keep the existing slot and require the direct credential-verified local owner
to explicitly confirm replacement of its exact saved grant before preparing a
consent link. The owner chooses the intended account at the provider. Do not
infer same-account continuity, broaden scopes, or change ordinary OAuth.

Require fresh consent credentials, including a fresh refresh token, and
validate the candidate privately. Bind preparation and cutover to the same slot,
retained exchange target, client, source, and predecessor. Reobserve the source
and the unchanged, usable installed bearer after the conditional update and
before SQLite commit, rolling back on failure.
This is not atomic with filesystem state; the Desktop bearer retains its source
guard at publication and dispatch. Stale status discards only the exact stale
attempt, not a later attempt or an attempt merely claimed by its callback.

## Consequences

Ordinary conversations follow the replaced slot. Existing grant-pinned
approvals do not move. The callback can report a confirmed exact save even if
serving fails, but the receipt itself grants no access and cannot be inferred
from readiness or inspection. Phoenix cannot prevent consent at the provider
from superseding the old authorization before a local save.
