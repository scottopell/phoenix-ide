# Auth & Share -- Executive Summary

## Overview

Single-user password authentication and read-only share mode for Phoenix
IDE. Prevents unauthorized mutations in shared workspace environments and
enables real-time conversation sharing for pair programming and demos.

## HTTP listener claim ladder

The [listener threat model](threat-model.md) sets the target. Each rung is
cumulative; evidence applies only to the recorded revision, artifact and
profiles tested. A skip or an unresolved finding that contradicts the claim
blocks promotion. Report the actual claim, not just the rung number.

| Rung | Claim we can make | Evidence required |
|---|---|---|
| 0 — Mapped | The target, trust boundaries, and known gaps are documented. | Review the startup, router, browser, and proxy boundaries against the threat model; record source revision and unchecked assumptions. |
| 1 — Authorization verified | This build enforces the listener's authority boundaries in the tested profiles. | Exact-build regressions for public exceptions, private read/write, owner and share SSE, WebSocket admission, scoped credential separation, and revocation on new admissions. Include negative and positive controls and an inventory tied to the assembled router. |
| 2 — Public HTTPS candidate | The direct HTTPS profile meets the listener model in a disposable, production-like deployment. | Exercise the real listener, supported OS/launch paths and IPv4/IPv6 exposure, startup refusals, certificate validation, session handling, browser-origin isolation, and bounded unauthenticated load. Cover proxy and forwarding assumptions separately before claiming the proxy profile. Record any untested combinations. |
| 3 — Public release qualified | This release is qualified for direct public HTTPS when deployed using its documented profile. | Independent review against the threat model and exact release artifact; no unresolved findings that violate the claimed goals; publish deployment prerequisites, residual risks, and evidence. Requalify affected claims when a boundary, supported deployment assumption, or artifact changes. |

A particular deployment is not verified by a release-level claim. Confirm its
actual artifact, reachable sockets, TLS, and ingress configuration separately.

### Baseline at `2b5c22adb` — rung 0

- **Authorization:** `auth_middleware` and `peer_auth_middleware` separate owner
  and peer admission. `route_auth_inventory_exempts_only_allowlisted_owner_routes`
  and the federation gate tests provide regression anchors, not exact-build
  evidence for all HTTP, SSE, and WebSocket cases. The retired terminal
  command suggester is not a listener capability.
- **Browser:** Password mode does not grant cross-origin CORS access. The
  reviewed terminal and browser-view upgrades do not explicitly validate
  browser origin. Do not credit CORS as evidence of origin isolation.
- **Transport and proxy:** The non-loopback password guard has a deliberate
  override, and a password is not a TLS requirement. A proxy-terminated HTTP
  backend does not cause `auth_login` to add `Secure` to the browser cookie.
  Socket activation can supersede bind environment settings. No deployed
  configuration was inspected for this baseline.
- **Abuse and revocation:** The login throttle is present, but does not prove
  connection resource bounds. `shared_sse_stream` checks the token at admission;
  immediate disconnection of existing streams is not established here.

**Next gate:** Turn the route inventory into an exact-build authorization
record for a disposable instance. Record the artifact, configuration, and
pass/fail for positively and negatively authorized HTTP, SSE, and WebSocket
admissions. Keep browser-origin and public-profile startup verification as
separate gates rather than inferring them from route classification.

### Rung 1 evidence at `f3e44b52d` — verified on macOS loopback

- **30 focused Rust tests passed:** 22 owner auth (including assembled-route
  inventory and password rotation), 5 federation gates, and 3 shared-stream
  or share-artifact tests.
- **10 live checks passed** on local macOS arm64: a debug `phoenix_ide` binary
  on `127.0.0.1` over HTTP with a temporary password and an empty disposable
  database. The public version route was reachable. Anonymous owner reads,
  writes, SSE, and terminal upgrades were denied. The owner could log in and
  read with either a session cookie or a bearer; authenticated owner SSE was
  admitted. An unknown share token was rejected. The listener was stopped
  after the checks. Server binary SHA-256:
  `c098a9b077dd1eb54d7213c300a23215d313752f0538259b99b3548759fb9adc`.
- **42 additional live checks passed** against the same binary, using
  synthetic conversations: 18 over HTTP and 24 over HTTPS. The owner renamed
  a conversation and opened terminal and browser-view WebSockets; no terminal
  input was sent and no browser was launched. Anonymous rename and browser
  upgrades were denied. A valid share could read and open SSE but not rename;
  deleting the share token in the disposable database blocked new reads and
  streams. Owner and peer bearers were not interchangeable. Revoking the peer
  through the owner API blocked its next request.
- **HTTPS scope:** Native TLS with verification against a temporary certificate
  for `127.0.0.1`. Login set `Secure` and the session cookie authenticated a
  private read. The test does not establish browser-origin isolation, public
  reachability, proxy behavior, or what happens to already-open streams.

**Next (rung 2):** Verify the browser boundary and safe startup on a
production-like listener. This loopback result is not a public-exposure claim.

### Rung 2 evidence at `f3e44b52d` — partial

- **Native TLS passed on macOS loopback**, using the same binary as rung 1.
  Both IPv4 and IPv6 served verified HTTPS. The client rejected an untrusted
  certificate and a name mismatch. Neither TLS socket served plaintext HTTP.
  Manual TLS startup exited without leaving a listener when the key setting
  was omitted or the configured certificate and key files were absent.
- **Browser isolation is not established.** Source review found no explicit
  browser-origin check on the terminal or browser-view WebSocket admission
  paths. Session cookie attributes and CORS are not proof that the listener
  enforces this boundary. No browser verification was run.
- **Public startup and resource limits remain open.** Startup does not have
  a distinct public profile that mandates both a password and TLS; the
  loopback tests did not exercise an Internet-facing or socket-activated
  deployment. Source review found no handshake timeout or concurrent
  handshake cap in the native TLS accept loop. No load test was run.

### Rung 2 evidence at `7d6c04daa` — browser-origin control implemented; rung still partial

- **Owner admission:** The shared gate enforces browser origin for password
  login and owner requests, including SSE and WebSocket upgrades. Explicit
  non-browser bearer authentication still works without browser metadata.
  Direct owner `GET` navigation can still create a share; `HEAD` returns
  `405` without issuing a token.
- **Rust API tests:** 997 passed, 1 ignored (`cargo test -p phoenix_ide --lib
  api::`). The assembled-router regression uses synthetic headers and covers
  login, owner reads and mutation, aggregate SSE, share creation, and both
  terminal and browser-view upgrade admission paths. The positive upgrade
  cases reached the WebSocket extractor (`426`), not a live handshake.
- **Live browser:** On macOS arm64, a fresh Chromium session signed in using
  the password form through the loopback HTTP Vite proxy, confirmed the
  authenticated session, read the private conversation list (`200`), and
  opened the aggregate `EventSource` and received its `ping` event. Both
  processes listened only on `127.0.0.1` and were stopped after the test.
  Debug server SHA-256:
  `dabf05d428e7a2beedb40b7e11ecbf9ae5d379119c1fc3774a897022b555f6ab`.
- **Compatibility checks:** 93 JavaScript history-opening self-tests and the
  focused Python session-login/SSE fixture passed. Rust formatting passed.
  Allium reported zero errors and the same 18 warnings as the parent with
  the same Bedrock dependency (exit `1` on both). The broader Python suite
  was not green: 83 tests, 1 failure and 12 errors, including missing Git
  fixture inputs, missing `opentelemetry`, and a CI workflow assertion.

**Still open:** Real-browser origin isolation and live WebSocket handshakes
were not verified on this build. The positive browser check used development
HTTP, not native HTTPS or a production proxy. Native TLS results above apply
only to the earlier artifact. Rung 2 still needs a startup profile that
requires both password and TLS, verification of supported launch paths and
socket activation, and bounded unauthenticated connection admission. Qualify
any supported production proxy separately. Rung 3 still requires independent
review of an exact release artifact. Phoenix is not qualified for public
exposure.

## Status

| Requirement | Title | Status | Notes |
|---|---|---|---|
| REQ-AUTH-001 | Password-Gated Access | ✅ Complete | `crates/phoenix-ide/src/main.rs:205-210` reads `PHOENIX_PASSWORD`; `api.rs:39` carries it on `ServerState`; middleware in `api/auth.rs:101+` enforces; federation surfaces are excluded from passwordless allow-all (REQ-AUTH-010) |
| REQ-AUTH-002 | Stateless Password Verification | ✅ Complete | `OwnerPassword::parse` rejects only the complete receiver-issued peer bearer shape at configuration admission; `owner_password_matches` performs constant-time exact comparison for valid owner passwords, including other `phx_peer_`-prefixed values. |
| REQ-AUTH-003 | Login Flow | ✅ Complete | Login endpoint in `api/auth.rs`; cookie set on success; login page styled at `ui/src/index.css:7545` |
| REQ-AUTH-004 | Share Token Creation | ✅ Complete | `api/handlers.rs:3346,3351,3365`; reuses existing token if present; 302 to `/s/{token}` |
| REQ-AUTH-005 | Read-Only Share View | ✅ Complete | `serve_share_page` and `SharePage`; full transcript including SVG cards uses share-scoped retrieval URLs; SharePage integration regression |
| REQ-AUTH-006 | Share Token Exemption from Auth | ✅ Complete | Share handlers validate tokens instead of passwords; SVG preview/source/download derive owner from token and recheck revocation per request; router test covers anonymous success, cross-owner denial, revocation and protected-route 401 |
| REQ-AUTH-007 | Multiple Simultaneous Viewers | ✅ Complete | `api/handlers.rs:3446`; SSE-validated on token, no per-viewer mutation |
| REQ-AUTH-008 | Share Token Persistence | ✅ Complete | `share_tokens` table in `db/schema.rs:172-182`; CRUD at `db.rs:212-280` |
| REQ-AUTH-009 | Federation Enrollment Authority | Implemented | `OwnerPassword` and `PeerBearerCredential` are disjoint typed credential domains. `peer_auth_middleware` admits active peer verifiers without granting owner authority. `federation_enrollment_requires_owner_and_replaces_peer_credential` covers owner-only issuance, credential replacement, and revocation. `credential_guard_is_table_and_column_specific` covers verifier denial. Remote-query transport, provenance, and resource coverage is tracked in `specs/remote-query-database/executive.md`. |
| REQ-AUTH-010 | Federation Requires an Owner Password | Implemented | `FederationEnabled` exists only with a configured owner password; `FederationOwnerAuthenticated` guards enrollment, import, revocation and owner subscription routes; `peer_auth_middleware` refuses before credential lookup; `remote_query_client` and `ResolvedPeer` require the proof for every outbound peer request. Tests: `passwordless_owner_federation_routes_refuse`, `owner_federation_routes_require_owner_auth_and_serve_with_password`, `passwordless_peer_route_refuses_active_peer_before_credential_lookup`, passwordless remote tool and `sync_once` refusals, and `route_auth_inventory_exempts_only_allowlisted_owner_routes`. Deployment not verified. |
| REQ-AUTH-011 | Retire Command Suggestion Credentials | Implemented | Migration 200 drops `suggest_capability`. `suggest_capability_is_retired_by_forward_migration` covers the upgrade. |
| REQ-AUTH-012 | Owner Browser Origin Isolation | Implemented | `auth_middleware` and `auth_login` share the origin policy. `owner_browser_boundary_is_applied_by_the_assembled_router` covers admission; the [rung 2 evidence](#rung-2-evidence-at-7d6c04daa--browser-origin-control-implemented-rung-still-partial) distinguishes router coverage from live browser verification. |

**Coverage:** REQ-AUTH-001 through REQ-AUTH-008 retain their auth/share status above; REQ-AUTH-010 refuses federation without an owner password; REQ-AUTH-009 has directional federation enrollment implementation and focused regression coverage. These statuses do not claim deployment or live enrollment verification.

## MVP Scope

**Phase 1 (auth):** REQ-AUTH-001 through REQ-AUTH-003. Password protection
for all endpoints. Login page. Cookie persistence.

**Phase 2 (share):** REQ-AUTH-004 through REQ-AUTH-008. Share token
creation via URL, read-only view, SSE streaming, DB persistence.

Phase 1 is independently useful -- it protects the instance even without
sharing. Phase 2 depends on Phase 1 (share tokens exempt from auth that
must exist first).

## Federation Scope

REQ-AUTH-009 covers receiver-issued directional peer enrollment, atomic
replacement, revocation, verifier-only receiver persistence, and peer/owner
separation. The bounded peer query operation and its remaining security gates
are described in [Remote Query Database](../remote-query-database/executive.md).

## Allium Spec

Behavioral specification: `specs/auth/auth.allium`

Defines actors (`Owner`, `Viewer`), surfaces (`OwnerConversation`,
`SharedConversation`), share token entity, creation/revocation rules,
and invariants (unique tokens, constant-time comparison, no tokens
without auth).

The Allium layer models the owner credential-domain invariant shared by
REQ-AUTH-002 and REQ-AUTH-009. The remaining federation enrollment lifecycle is
specified by `requirements.md`.
