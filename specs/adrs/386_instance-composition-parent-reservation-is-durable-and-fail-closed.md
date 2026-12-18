# ADR-386: Instance composition parent reservation is durable and fail-closed

- **Status:** Accepted
- **Date:** 2026-06-19
- **Affects:** REQ-CCR-001, REQ-CCR-016

## Options considered

- **Adopt an existing parent directory when no reservation exists.** Rejected because the existing path has no persisted ownership witness and may belong to another actor.
- **Create the parent first, then persist its identity.** Rejected because concurrent initializers or a crash could leave an unreserved directory that a later process might incorrectly adopt.
- **Reserve the exact path in the database before creating it, then persist its physical identity.** Chosen because a single database-backed winner owns creation, and incomplete initialization fails closed.

## Context

Per-composition claim authority and physical identity do not establish ownership of the shared parent directory across server restarts or concurrent server processes. A pre-existing parent must not silently become Phoenix-owned, and concurrent initializers must not both claim to create it. Server startup must remain usable when this optional composition capability cannot initialize.

## Decision

A singleton row in the Phoenix database reserves the exact runtime-home `owned-project-workspaces-v2` composition-parent path before filesystem creation. New plans use only this path. The older `owned-project-workspaces` path is not bootstrapped or adopted by this binding; it is accepted only for replay or cleanup of a persisted exact composition authority, under the strict two-parent allowlist. A legacy plan without persisted authority cannot fall through to the v2 binding. The reservation is immutable and has two states: `reserved` and `ready`. Exactly one process can create the reservation; it commits before filesystem I/O. The initializer creates the directory with a non-recursive create operation, observes its physical identity, then changes the reservation to `ready` in a separate database operation. No database write transaction spans filesystem I/O.

A ready binding is reopened only when the configured exact path and observed physical identity match. An interrupted `reserved` binding, an existing unreserved path, an identity mismatch, or any inability to verify the real directory fails closed. Startup logs the composition-bootstrap failure and continues; the bootstrap does not block unrelated server startup or legacy/single-root creation.

The identity check is persistent replacement detection, not an atomic filesystem lock or a defense against malicious same-UID processes. Filesystem consumers remain responsible for no-follow/opened-directory checks at their own boundary. No claim is made that the check and subsequent filesystem use are atomic.

## Consequences

- At most one database-backed initializer wins reservation, including across processes sharing the database.
- A crash after reservation but before the ready binding intentionally leaves the capability unavailable rather than adopting a directory without a persisted witness.
- A pre-existing v2 path is not adopted. Its coexistence with a legacy `owned-project-workspaces` directory does not prevent creation of v2. Recovery of a stranded reservation or a replacement is an operator concern; this decision adds no automatic reset or repair path. No compatibility guarantee is implied for legacy plans without persisted authority.
- Composition bootstrap failure is scoped to composition availability. It does not fail Phoenix startup or change logical cancellation semantics.
- The worker realization lifecycle remains a separate integration boundary; this decision establishes its durable parent witness but does not prescribe or change worker operation ordering.

## References

- [ADR-385](385_private-project-composition-install-and-cleanup.md)
- [Project composition requirements](../projects/requirements.md)
