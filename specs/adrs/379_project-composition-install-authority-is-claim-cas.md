# ADR-379: Project composition install authority is a claim CAS

- **Status:** Accepted
- **Date:** 2026-12-11
- **Affects:** REQ-CCR-001, REQ-CCR-003, REQ-CCR-013

## Context

A multi-root Project needs one directory path that presents its accepted managed and shared roots in ordinal order. That directory is Phoenix-owned even though some roots are not. Installation must not replace an occupant, and recovery must distinguish Phoenix's exact prior work from an unrelated path after a crash or a claim-generation change.

ADR-068 establishes that Work children operate in the parent's trusted development environment; private filesystem staging must not be presented as a stronger security guarantee.

## Options considered

- Hold a database writer across the filesystem rename or defer cancellation: rejected because revocation must remain immediate and external effects must not hold a database transaction.
- Require a live claim at every syscall: a claim read alone cannot prevent expiry or takeover before the syscall.
- Authorize one exact private installation transactionally, then validate any installed state under the workspace lock: chosen to order revocation without blocking it.

## Decision

A fresh multi-root plan places the composed workspace beneath Phoenix's runtime home. The composition path is an internal staging destination, not an exposed Project root; this slice does not publish or expose its path to child conversations. The request's exact product identity and persisted workspace plan, an ownership token, and the physical identity of the runtime-owned parent authorize installation. A workspace-keyed exclusive lock serializes filesystem work by claim generations. The live claim and durable authority are checked while holding that lock before private staging is completed and installed with the existing no-replace rename primitive.

A stage identity is recorded only after this invocation successfully creates the stage directory with create-new semantics. If no persisted stage identity exists, any preexisting stage or destination fails closed, even if its marker matches. With a persisted stage identity, a matching stage may be installed or a matching destination may be recognized after a rename; mismatched identity, marker, replaced parent identity, unknown entries, or occupied destinations fail closed. Persisted plans remain authoritative on replay; new path selection does not rewrite them. A saved plan whose workspace anchor is not the current runtime-owned destination fails closed instead of being relocated. Single-root plans do not create a composition directory.

While holding the destination lock and after validating the exact stage and destination state, one immediate SQLite transaction performs the install-authorization compare-and-set against the exact request, product conversation, immutable plan fingerprint, parent identity, stage identity, and planned destination. The transaction takes the final live-claim time sample used by this authorization. Cancellation or takeover that commits first makes authorization fail; if the sampled claim is expired, authorization also fails. Expiry is a time comparison, not a competing transaction commit. If authorization succeeds, its private no-replace rename may finish after later revocation; filesystem work is never performed inside the database transaction. A successor must obtain the same destination lock before inspecting the stage or destination, and must itself hold a live claim to resume. After installation, the worker rechecks the claim and accepted workspace before it may report readiness or continue toward publication. Project cancellation remains `cleanup_ambiguous`; this is not completed reconciliation, and no automatic cleanup occurs.

The stage and owner marker provide crash recovery and ownership evidence, not isolation. Trusted local users and processes retain ordinary host filesystem capabilities; the composition does not contain or defend against a malicious writer, and its links do not transfer ownership of their targets. This extends no containment claim beyond ADR-068.

## Consequences

- An unrelated occupant is never overwritten or adopted; retries require the durable physical identity recorded after stage creation.
- Filesystem operations occur outside database transactions. The authorization transaction's final live-claim time sample orders expiry, while its CAS orders cancellation and takeover against install; after-authorization revocation can leave a privately installed directory, but cannot let stale readiness or publication proceed.
- Unknown or physically replaced paths require operator intervention rather than cleanup or speculative recovery.
- Composition directories are not published by this slice. Project cancellation remains `cleanup_ambiguous`; cancellation does not complete reconciliation, and no automatic cleanup is performed. No Close or retirement behavior is implied.

## References

- [ADR-068](068_work-children-share-parent-development-trust.md)
- [ADR-376](376_sharing-a-checkout-is-a-per-request-workspace-choice.md)
- `Database::establish_project_composition_authority`
- `project_workspace_composition::install`
- `specs/conversation-creation/requirements.md`
- `specs/work-lifecycle/requirements.md`
