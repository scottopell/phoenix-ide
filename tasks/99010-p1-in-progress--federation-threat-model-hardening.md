# Federation threat model: revise draft and close review findings

Adversarial review of `specs/federation/threat-model.md` (draft `f92e90d44` on `docs/federation-threat-model`) against `origin/main` `7c3159d9a`. Owner decisions from the review are recorded below; each item names its spec/ADR/code impact. Split into PRs as convenient (doc+specs first, then code items).

## Settled owner decisions (unchanged)

Owner-only enrollment/administration; peer credentials authorize only the trusted operational surface; narrow known-sensitive denylist (not a sandbox); one active credential per receiver/caller pair with atomic replacement; tool-only conversation authorship; no remote Bash/process handles; no silent local fallback; trusted unsandboxed Coordinator Bash.

## 1. Federation requires an owner password

Finding: `api/auth.rs::auth_middleware` inserts `OwnerAuthenticated` for every request when `PHOENIX_PASSWORD` is unset, so on a passwordless instance anyone reaching the port can `issue_enrollment`, `import_peer_connection` (silently overwriting a saved peer's URL/TLS/bearer via `save_federation_peer_connection` upsert), and `revoke_enrollment`. Conflicts with REQ-AUTH-009 (peer credential on owner route must be rejected).

Decision: server still starts; federation surfaces refuse while no password is configured:
- owner-management routes: enrollments issue/revoke, peers/import, federation subscription owner routes;
- all `/api/federation/peer/*` routes;
- outbound peer calls from tools (fail explicitly, no local fallback).

Work: amend REQ-AUTH-001 (passwordless allow-all excludes federation) and REQ-AUTH-009 / REQ-RQD-002; new ADR; implement typed refusal; tests per surface.

## 2. Peer-triggered credential laundering: document + best-effort mask

Risk (state plainly in the threat model, replacing "no transitive authorization"): a peer can message or native-create work on a receiver; the receiver's agent (any mode with unsandboxed Bash) can read `federation_peer_connections.bearer_credential` (plaintext) from the database file; output lands in `messages.content`; the peer reads it back via remote `query_database` / `read-conversation`. A compromised peer can therefore obtain its receiver's outbound credentials and impersonate the receiver to third peers. Off-disk storage was considered and rejected: same-OS-user agents can reach any store Phoenix can (bare Linux, systemd credentials, and macOS Keychain modulo prompts).

Mitigation (best effort, documented as not a guarantee): mask `phx_peer_` + 43 base64url-char sequences in **peer-facing responses only** (remote query_database cells, remote read-conversation content). Local transcripts unchanged. Encoded/split tokens are not caught.

## 3. Deny Phoenix-written secrets in `app_settings`

Finding: `lib.rs::resolve_suggest_token` stores `suggest_token` and `suggest_token_password_fingerprint` (unsalted SHA-256 of owner password, `auth.rs::password_fingerprint`) in `app_settings`, readable by local Coordinator and every peer via `coordinator_query.rs::read_allowed`. Enables offline owner-password brute force by a peer.

Decision: deny both. SQLite authorizer is column-granular, so move them to a dedicated table with a denied column (auth_sessions pattern), with migration. Update ADR-083/REQ-AUTH-009 denied-credential list; add test.

## 4. Enrollment bundle carries receiver origin

Finding: `import_peer_connection` takes `base_url` from the importer's request, not the bundle; no network contact at import, so the doc's "destination UUID check during enrollment" is false and a mistyped host with any public cert receives the bearer on first call.

Decision: `EnrollmentTransferBundle` carries the receiver origin; import takes the full peer definition (identity, origin, TLS trust, token) from the bundle with no hand-typed URL. Amend REQ-RQD-004 ("owner SHALL supply the peer origin during import"); ADR; tests.

## 5. Peer notes denied to peers

`federation_peer_connections.notes` (migration 135) is readable by any enrolled peer. Deny to peer `query_database`; local Coordinator keeps read. Requires a peer-specific authorizer deny set (shared with item 2's peer-only masking path). Amend REQ-RQD-006. Doc's "typed separation of note edits" control: note write path is not on main; state only what exists.

## 6. Bound and label peer-supplied model-visible text

- Cap peer `error` strings surfaced via `FederationClientError::RemoteRejected` / native rejections to a small bound and mark as peer-supplied.
- Reword executor prefix (`runtime/executor.rs` remote message prefixes) so peer-asserted product/transcript IDs read as asserted by the authenticated instance, not authenticated themselves.

## 7. Threat-model document revisions

- Password precondition (item 1); laundering risk (item 2); denylist covers Phoenix-written secrets (item 3); bundle defines peer (item 4); notes (item 5); injection residual (item 6).
- Peer reach: state that a peer credential grants full forensic DB read (minus denylist/notes) and the ability to drive agent turns with the receiver's OS authority on ordinary conversations and native creation.
- Credential transfer: issuance response is one-time; the bundle is an unsigned sensitive artifact whose caller binding is self-asserted; re-import replaces.
- Re-enrollment: message replay receipts and create-status ownership are instance-scoped and survive revoke/re-enroll; Goal preparations are enrollment-scoped (15-minute lifetime). Intended; no code change.
- TLS/TOFU: cite REQ-RQD-003 (HTTPS only, no redirects) and REQ-RQD-004 / ADR-092 (platform roots or one pinned private CA, no TOFU) instead of restating or reopening. Redirect row should say "no redirects followed", matching REQ-RQD-003.
- Remove the "narrow remote Coordinator exception". Replace the upward-messaging row: peers may message ordinary top-level conversations only; the destination Coordinator chain and sub-agents are rejected (`global_read.rs::resolve_global_message_target`); a peer-Coordinator sender attestation is a label only; watch notifications are a separate subscription path, not a messaging exception. No Coordinator<->Coordinator messaging.
- Existence non-disclosure applies to owner-unauthenticated requests only; enrolled peers may learn existence (peer routes return NOT_FOUND by design).
- Cite the actual governing specs (`specs/auth`, `specs/remote-query-database`, ADR-083/092/094/222), not only federation requirements.
- Verification list: replace the Coordinator-exception scenario with "peer send to Coordinator chain/sub-agent rejected"; add password-refusal, app_settings denial, notes denial, peer masking, bundle-origin import scenarios.

## 8. Tests

- Route auth inventory test: every registered route is owner-authenticated, peer-authenticated (every `/api/federation/peer/*` route carries `peer_auth_middleware`), or on a named allowlist; a new unclassified route fails the test.
- Tests for items 1-6 above.

## Out of scope (owner decisions)

Off-disk bearer storage; database clone/restore identity duplication (covered by existing backup/restore non-goal); Coordinator<->Coordinator messaging; reopening TOFU; additional redirect/log-capture tests beyond existing coverage.

## Done when

Threat model revised and merged with spec/ADR amendments; items 1-6 implemented with tests; route inventory test in place; `./dev.py check` green.

## Progress

- Docs/specs: threat model revised; REQ-AUTH-001/009/010, REQ-RQD-002/004/006/011, REQ-FED-028; ADR-352; executives updated.
- Item 1 + inventory test: `FederationEnabled` proof gates owner, peer and outbound federation.
- Item 3: migration 198 moves suggest token and fingerprint to denied `suggest_capability`.
- Item 4: bundle carries receiver origin.
- Items 2 + 5: peer query audience denies notes and redacts bearer shapes; peer reads redact.
- Item 6: `PeerSuppliedText` bounds/labels peer error text; attribution marks asserted IDs.
- Peer send to Coordinator chain / sub-agent rejection test.

## Verification

`./dev.py check --lanes rust,clippy`: 6480/6483 tests pass. The three failures are `phoenix-browser` lifecycle-hook tests; that crate is untouched, and the tests pass in isolation. The clippy lane fails only on `phoenix-tools` files this branch does not modify (`native_retirement.rs`, `operations.rs`). Every other lane in the full `./dev.py check` passed. The branch is not merged, so the task stays in-progress.

## Review round 1 (PR #1362)

Two independent adversarial reviews found no blockers. Addressed:
- the command-suggestion specs still named `app_settings`;
- every peer-supplied failure path in tool output is now bounded and labelled (Continue `DispatchFailed`, native create-status error and reason), and peer decode errors report only their location;
- redaction now merges overlapping matches;
- the peer-text cap includes the truncation marker, and control characters are escaped;
- peer-asserted IDs are quoted in attribution headers;
- `RuntimeManager` is the single source of the federation proof, and its constructor is narrowed;
- the inventory checks that owner federation routes are covered and that every peer route refuses when passwordless;
- the refusal body is native-classified;
- the subscription sync pass returns early when federation is disabled;
- the threat model and REQ-RQD-011 state that a peer authors its own SQL.

Deferred as nits: `PeerBaseUrl` serde on the bundle fields; recording routes added after `into_parts`.
