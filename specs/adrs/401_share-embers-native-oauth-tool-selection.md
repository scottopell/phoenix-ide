# ADR-401: Share Ember's Native OAuth Tool Selection

- **Status:** Accepted
- **Date:** 2026-12-25
- **Affects:** REQ-MCP-024, REQ-CEXT-010

## Context

The owner wants one native login and one tool selection for ordinary conversations
and an explicitly opted-in Ember, with no per-use prompt. Keeping a native list
and requiring Ember's trusted grant pin to cover it would reinforce the existing
trust boundary but force the operator to edit two lists for every new tool.

## Options considered

- Keep a native allowlist and require the trusted Ember pin to cover it. This
  preserves the trust boundary but requires two edits for one selection change.
- Let an opted-in native slot reuse the trusted Ember pin. This preserves
  independent Ember activation and keeps one authoritative list of names.

## Decision

Keep the existing trusted Ember pin as the only source of names. An explicit
boolean on the native slot lets ordinary calls use that pin through the same
current endpoint, grant and catalog checks. The flag does not confer authority
on Ember. At startup, project the already-resolved pin from the provisioned Ember
identity into the native manager; share the pin itself, not a second allowlist.

## Consequences

Selecting tools and changing the selection require only the trusted policy file;
restart applies it to both callers without a new login. Without the flag, the
ordinary and Ember paths keep their independent behavior. With the flag, stale
or missing authorization withholds tools instead of falling back to broader native
access. Name admission does not restrict effects within a provider tool, and the
Gmail Desktop eligibility rule and OAuth scopes are unchanged.
