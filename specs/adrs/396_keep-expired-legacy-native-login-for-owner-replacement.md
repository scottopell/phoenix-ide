# ADR-396: Keep an expired legacy MCP login for owner replacement

- **Status:** Accepted; extends ADR-388's ready replacement to exact expired legacy predecessors
- **Date:** 2026-12-23
- **Affects:** REQ-MCP-022

## Context

An ordinary MCP slot can report Ready after its saved bearer expires. A legacy
row without a refresh token cannot renew, and an anonymously reachable server
may never prompt for sign-in. Using the native dispatch candidate to decide
whether the owner may replace that row leaves no non-destructive action.

## Options considered

- Drop the expired row as before and rely on a provider challenge. A server
  that accepts anonymous initialization may never show a sign-in control.
- Admit expired grants to native inspection or dispatch. This would mix the
  owner's ability to replace a login with permission to use its bearer.
- Retain the exact row for owner replacement only (chosen).

## Decision

Use an owner-replacement lookup and conditional save that match the exact
legacy grant but do not require its bearer to be unexpired. On ordinary
reconnect to the same explicit OAuth resource, retain a non-refreshable
expired legacy row but do not restore its bearer. The serving connection
remembers only the predecessor grant ID. Require a live, matching connection
and row at start and cutover; do not use an absent, rejected, removed or
mismatched grant as a predecessor. Keep the existing scope ceiling, retained
client checks, private handshake and fresh grant ID on commit.

## Consequences

An owner can replace an expired login after an anonymous reconnect without
manually deleting the slot. A server that actually challenges an anonymous
connection can still show the ordinary Sign in action. A missing or mismatched
row is not a ready replacement candidate. The named and broker dispatch checks
are unchanged; an expired bearer is not made usable and no approval moves to
the new grant.
