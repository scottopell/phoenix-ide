# ADR-400: Share a native OAuth tool restriction with an already opted-in Ember

- **Status:** Accepted
- **Date:** 2026-12-25
- **Affects:** REQ-MCP-024, REQ-CEXT-010

## Context

An owner wants a single native OAuth login and one enabled set of tools shared
by ordinary conversations and Ember, without per-use approval. Ember's exact
endpoint, saved-grant and tool pin is an independent opt-in, not a copy of an
ordinary conversation's authority. Tool names cannot enforce operation-level
restrictions inside a multipurpose provider tool.

## Options considered

1. Distinct logins or a new approval system: independent authority, but duplicates
   setup or introduces new state and interaction.
2. Intersect existing pins with a native set for Ember: does not widen Ember,
   but silently results in two different enabled sets.
3. Apply one native set and require an Ember pin that covers it: keeps exact
   opt-in and makes a mismatch unavailable rather than implicitly widening it.

## Decision

Use option 3. Filter tool names in the common native catalog and dispatch path.
A native config edit to the enabled set does not grant or replace OAuth authority.
Keep the omitted setting and all existing identity and credential checks intact.

## Consequences

A stale or smaller Ember pin cannot get a different partial view of the shared
set. The operator must bring the existing pin and set into alignment to use the
slot from Ember. The allowlist neither proves that a provider tool is read-only
nor changes the Gmail Desktop grant eligibility or requested scopes.
