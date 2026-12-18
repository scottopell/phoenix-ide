# ADR-388: Project composition publishes ordered roots; Close preserves the composition

- **Status:** Draft
- **Date:** 2026-12-12
- **Affects:** REQ-CCR-016, REQ-WL-002, REQ-WL-002b

## Context

ADR-385 and ADR-387 define private composition installation and cancellation cleanup. Their empty-target cleanup rule correctly refuses nonempty state, while an accepted Project plan records ordered root intents. The composition's physical exposure, complete publication, and ordinary Close behavior must remain distinct from cancellation cleanup. A published composition intentionally contains root links, so treating it as an empty disposable directory would either refuse ordinary Close or grant it excessive deletion authority.

## Options considered

- **Delete the whole composition directory during Close:** rejected because the published composition and its links remain part of the Project exposure, and Close must not gain recursive deletion authority.
- **Treat every root path or link target as Phoenix-owned:** rejected because shared roots remain user-owned and a composition link does not transfer target ownership.
- **Publish only after exact ordered exposure validation and complete managed ownership registration; then let ordinary Close use its existing WorkScope retirement protocol:** chosen; it separates composition construction, creation publication, and managed-worktree retirement.

## Decision

Construction and installation use the exclusive lock keyed to the exact persisted destination. A live-claim authorization to create one root exposure link is distinct from install authorization. Immediately before each link creation, an immediate database transaction under the held lock validates the exact accepted request and plan, composition and stage identities, worker and claim, next ordinal, exact entry and target paths, and the durable receipt-prefix fingerprint, then commits a one-shot authorization. The authorization permits only that worker's single create-new operation for that link. Its winning worker may complete that exact operation and record the observed no-follow link-object identity as its durable receipt even if cancellation revokes the live claim after authorization commits. It authorizes no second link or attempt, replay, installation, readiness, or publication, and cannot be used by a successor or stale worker. Receipt persistence consumes the authorization and does not require the creation claim still be live.

The filesystem operation and receipt transaction are separate: no database writer transaction is held across filesystem I/O. If process or I/O failure leaves no durable receipt, the authorization is not reissued and the link is neither adopted nor removed, whether the path is occupied or absent. A link without its receipt and a receipt whose link is missing both remain untouched and unresolved. Thus partial construction can continue only at the next not-yet-authorized ordinal after the prior links have exact durable receipts; it is not a general retry of every missing path. Unknown, replaced, or ambiguous occupants also remain untouched and unresolved. Installation has its own authorization transaction and no-replace semantics; a link permit cannot authorize installation. No all-or-nothing filesystem operation or rollback of valid completed steps is promised.

The accepted root plan supplies contiguous ordinals and exact persisted exposure-link paths and target paths; paths are not regenerated from root names during replay. A managed root's source identity identifies the accepted repository/source, whereas its checkout witness is the exact managed checkout path and observed physical identity. For a shared root, its captured resolved path and physical identity identify the target. These identities are not interchangeable.

For a new multi-root plan, every managed checkout path must differ from its corresponding persisted exposure-link path. A single-root creation is not subject to this multi-root distinctness rule. If a loaded persisted multi-root plan has equality, it fails closed before any new filesystem effect; its records, resource reservations, and occupants remain unchanged. An existing distinct-path legacy composition may proceed only under its exact persisted authority and identity checks. This preserves that narrow existing-state treatment; it does not establish a general compatibility or migration guarantee.

Only a matching durable receipt authorizes recognition of an exposure link during replay. An authorization without a receipt is not replay authority: a link found after creation but before its durable receipt is not adopted or removed, and an absent link after process or I/O failure does not authorize reissuing the spent authorization. A missing link with its receipt already durable is not recreated. All such states remain unresolved and leave the link path untouched. Cancellation revokes the live creation claim immediately; it does not wait for cleanup or another filesystem action, while the already-authorized winner may finish only its exact in-flight link operation and receipt.

Validation compares the composition's direct-child inventory, owner marker, and each link object to the exact persisted exposure intent without following links. It separately inspects a target only when the plan authorizes that target inspection; managed checkout readiness includes direct inspection of its checkout witness. Link-object validation is not target validation and neither operation permits recursively traversing the composition through its links. The exact inventory and all authorized targets must validate before the composition is considered ready. Invalid or nonempty unknown state is not adopted or removed, and remains unresolved.

Publication atomically records the ProductConversation, the exact ordered persisted root exposure paths, and complete managed WorkScope ownership registration. Its final authorization check revalidates the accepted workspace, exact composition authority, and live creation claim. Before commit, no subset of the root exposures or incomplete managed ownership registration is published.

After publication, Close follows REQ-WL-002 and REQ-WL-002b for the exact managed checkouts registered to the attached WorkScopes. It applies the existing complete inspection and blocker behavior, stops owned processes, moves worktrees aside, checks for external writers and reinspects after each move, and follows the specified blocked/interrupted retry behavior. This is a staged procedure, not one indivisible all-or-nothing filesystem operation; safe completed steps may remain when interruption or a failed rollback prevents reversal. Retries inspect current state and reconcile only exact registered identities under the Work Lifecycle rules. Close never retires shared roots or the composition directory, does not recursively traverse the composition, and does not gain authority by following a root link.

Composition cancellation cleanup retains ADR-385/382's exact authority checks, destination lock, and refusal to remove nonempty/unverified composition state. Cancellation remains immediate: cleanup is follow-up work and does not delay cancellation.

## Consequences

- **Positive:** root exposure and managed ownership are complete at publication; exact receipted construction can continue without adopting unknown occupants; ordinary Close preserves the existing Work Lifecycle contract.
- **Negative:** an interrupted authorized link operation without a durable receipt can leave creation unresolved for intervention even when the path is absent; changed or unverifiable state likewise remains unresolved. The published composition and its links remain after Close, including links whose managed checkout targets have been retired.
- **Neutral:** identity checks and the destination lock coordinate Phoenix workers but do not promise atomic safety against uncontrolled same-UID mutation.

## References

- [ADR-385](385_private-project-composition-install-and-cleanup.md)
- [ADR-387](387_composition-bootstrap-recovery-and-no-stage-cleanup.md)
- [Conversation-creation requirements](../conversation-creation/requirements.md)
- [Project-composition Allium](../conversation-creation/project-composition.allium)
- [Work-lifecycle requirements](../work-lifecycle/requirements.md)
- `ProjectWorkspacePlan`
- `ProjectRootIntent`
- `close_conversation`
