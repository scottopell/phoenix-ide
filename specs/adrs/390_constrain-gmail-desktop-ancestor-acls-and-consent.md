# ADR-390: Constrain Gmail Desktop ancestor ACLs and consent

- **Status:** Accepted
- **Date:** 2026-12-22
- **Affects:** REQ-MCP-023
- **Amends:** [ADR-389](389_opt-in-gmail-desktop-oauth-for-native-mcp.md)

## Context

Rejecting every macOS ancestor ACL excludes a home directory whose ACL only denies deletion and permits search. Private file requirements remain necessary. Separately, automatic scope expansion from resource metadata, challenges, or old grants is not appropriate for an explicitly selected Gmail Desktop client.

## Options considered

- Reject every ancestor ACL. This excludes homes with a safe ACL without adding protection for the files.
- Accept any ACL that passes owner and mode checks. Those checks do not establish what the ACL permits.
- Accept only assessable, non-mutating and non-inheriting ancestor ACLs. Keep the protection for both files unchanged.
- Reuse ordinary scope expansion and missing-expiry defaults, or require explicit Desktop consent scopes and an explicit token lifetime. Desktop grants should not infer extra access or a lifetime from an incomplete response.

## Decision

Keep both protected files ACL-free. Check the ownership, mode and extended ACL of each opened ancestor directory on its descriptor. Admit ACLs only if their complete flags and rights establish a non-inheriting policy: allow or deny directory list, search, attribute/security reads and synchronization, or deny deletion. Reject unknown rights/flags and failed ACL inspection. Use search-only directory descriptors on macOS so the check does not need permission to list known-name path components. Do not canonicalize symlink components or make a home-specific exception.

Require an explicit nonempty Desktop scope set and send only that set to consent. The grant must include the required scopes but cannot exceed the configured set. Omitted scope means the requested set after code exchange and the previous set after refresh. Require a positive, representable lifetime on Desktop code exchange and refresh. Accept a valid access-only initial grant; require explicit sign-in after it expires. Omission of a refresh token during refresh retains the previous token. Ordinary OAuth behavior is unchanged.

## Consequences

A Mac home directory with an assessable, non-mutating ACL can be used without changing the ACL. Unknown directory policies and ACL-bearing credential files still fail closed. Advertised scopes cannot silently enlarge consent, and an access-only result is not evidence of durable refresh.
