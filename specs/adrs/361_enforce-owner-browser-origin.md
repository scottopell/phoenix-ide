# ADR-361: Enforce the owner browser origin at admission

- **Status:** Accepted
- **Date:** 2026-12-04
- **Affects:** REQ-AUTH-001, REQ-AUTH-003, REQ-AUTH-004, REQ-AUTH-012

## Context

An owner session carries authority over the server's OS-user account. The same
cookie protects HTTP, SSE, and terminal/browser WebSocket admissions. CORS
controls response sharing, not request admission. `SameSite=Lax` is not a
same-origin check. In particular, the share-issuance link uses a GET.

## Options considered

1. **Rely on `SameSite=Lax` and CORS.** No additional admission logic, but
   neither establishes that a request came from the owner UI's origin.
2. **Compare every browser request with the backend's authority.** Simple for
   direct HTTPS, but normal same-origin reads may omit `Origin`, and a proxy
   can legitimately present a different authority to the backend.
3. **Prefer Fetch Metadata and use a strict native-origin fallback.** Covers
   ordinary browser reads and proxy authority rewrites without trusting
   forwarding headers, at the cost of requiring origin evidence for cookies.

## Decision

Apply a browser check at the shared owner middleware, including login. Prefer
browser-supplied Fetch Metadata, which describes the browser-facing origin even
when a proxy rewrites the backend authority. Reject foreign and same-site but
cross-origin requests. If present, `Origin` must be a single, non-opaque
HTTP(S) origin. With valid Fetch Metadata, the browser-facing relationship is
authoritative, not the backend address. Without Fetch Metadata, compare a
present `Origin` with the HTTP request authority and native TLS scheme. Allow
user-initiated direct GET navigation with navigation metadata and no `Origin`,
not upgrades. This preserves typing the share-issuance URL into the address
bar. HEAD does not issue a share token. Do not infer the browser
origin from forwarding headers. Cookie authentication without origin evidence
is denied; login and explicit owner bearer remain usable by native clients
without browser metadata. Public shares and peer admission keep their own gates.

## Consequences

Cookie-authenticated browsers must supply supported origin evidence. In
particular, serve browsers over HTTPS or loopback: browsers can omit Fetch
Metadata on unencrypted non-loopback HTTP, and can omit `Origin` on reads.
A proxy must preserve browser request metadata; HTTPS proxying cannot be
inferred from forwarded headers for the origin fallback. Non-browser API
clients should use the owner bearer rather than replaying browser cookies.
Passwordless development remains outside this boundary. This decision does
not qualify any release for public exposure.
