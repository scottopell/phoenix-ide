# Auth & Share -- Executive Summary

## Overview

Single-user password authentication and read-only share mode for Phoenix
IDE. Prevents unauthorized mutations in shared workspace environments and
enables real-time conversation sharing for pair programming and demos.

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
