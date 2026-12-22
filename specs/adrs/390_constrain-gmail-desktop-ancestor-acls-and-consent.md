# ADR-390: Constrain Gmail Desktop ancestor ACLs and consent

- **Status:** Accepted
- **Date:** 2026-12-22
- **Affects:** REQ-MCP-023
- **Amends:** [ADR-389](389_opt-in-gmail-desktop-oauth-for-native-mcp.md)

## Context

Rejecting every macOS ancestor ACL excludes a home directory whose ACL only denies deletion and permits search. Private file requirements remain necessary. Separately, automatic scope expansion from resource metadata, challenges, or old grants is not appropriate for an explicitly selected Gmail Desktop client.

## Decision

Keep both protected files ACL-free. Check the ownership, mode and extended ACL of each opened ancestor directory on its descriptor. Admit ACLs only if their complete flags and rights establish a non-inheriting policy: allow or deny directory list, search, attribute/security reads and synchronization, or deny deletion. Reject unknown rights/flags and failed ACL inspection. Use search-only directory descriptors on macOS so the check does not need permission to list known-name path components. Do not canonicalize symlink components or make a home-specific exception.

Require an explicit nonempty Desktop scope set and send only that set to consent. The grant must include the required scopes but cannot exceed the configured set. Omitted scope means the requested set after code exchange and the previous set after refresh. Accept a valid access-only initial grant; require explicit sign-in after it expires. Ordinary OAuth behavior is unchanged.

## Consequences

A Mac home directory with an assessable, non-mutating ACL can be used without changing the ACL. Unknown directory policies and ACL-bearing credential files still fail closed. Advertised scopes cannot silently enlarge consent, and an access-only result is not evidence of durable refresh.
