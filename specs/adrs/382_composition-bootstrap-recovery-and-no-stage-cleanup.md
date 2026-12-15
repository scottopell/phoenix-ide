# ADR-382: Composition bootstrap failure and no-stage cleanup remain fail-closed

- **Status:** Accepted
- **Date:** 2026-06-19
- **Affects:** REQ-CCR-016

## Context

The instance-owned composition parent is initialized independently at server startup (ADR-381). A failed optional bootstrap must not take down unrelated Phoenix startup, but it cannot authorize a new composition. Durable creation authority may already exist from an earlier process, and cancellation may find that authority before any stage identity was recorded. Cleanup must distinguish that no-stage state from a recorded stage or installed composition: an occupant at either expected name is not Phoenix-owned merely because the authority names that path.

Cancellation also has a user-visible boundary. Revoking the creation claim is immediate; filesystem cleanup is follow-up work and cannot delay or undo revocation. Existing identity, replacement, lock, and exact-authority protections in ADR-380 remain binding.

## Options considered

- **Make composition-parent bootstrap mandatory for all server startup:** rejected because an optional composition capability failure would block unrelated Phoenix service and legacy/single-root creation.
- **On bootstrap failure, reconstruct or relocate persisted composition authority:** rejected because a new or changed parent path is not the parent recorded by the accepted authority.
- **Treat an authority with no stage identity as permission to remove matching path names:** rejected because no stage inode was ever persisted and a path occupant may be unrelated or replaced.
- **Continue unrelated startup, require the ready parent for new compositions, and resolve existing authority only against its recorded physical parent; give no-stage cancellation a separate locked absence-proof completion:** chosen because each path has evidence appropriate to its authority without inferring ownership from absence or a name.

## Decision

Instance composition-parent bootstrap reserves the exact runtime-home `owned-project-workspaces-v2` path before directory creation and records the observed physical identity before making that parent ready. Newly generated multi-root plans use v2. The legacy `owned-project-workspaces` path is admitted only for replay or cleanup of an exact persisted authority; it is not adopted, and a legacy plan without that authority cannot use the v2 binding. The two accepted parent names are a strict allowlist, not a compatibility promise for other persisted states. Bootstrap failure is logged and does not fail server startup or unrelated/legacy single-root work. A new composition requiring the parent is refused unless the ready binding verifies. Recovery or cancellation of an existing composition does not depend on relocating or replacing its persisted authority: the worker uses that authority's exact destination and parent identity and fails closed if they do not verify. Startup does not adopt a pre-existing unreserved directory or repair an incomplete reservation.

For cancellation with persisted composition authority but no durable stage identity, the cleanup worker acquires the destination lock, re-reads the exact authority under its current cleanup claim, verifies the recorded physical parent, and observes both the exact stage and destination names. Only if both names are absent may it persist the distinct no-stage cleanup completion. This path does not create the owned-target cleanup intent, unlink a marker, create/remove a directory, or claim that a target was deleted. Any occupant, replacement, or unverifiable observation remains untouched and unresolved. Cancellation revokes the creation claim before this cleanup path runs; no-stage cleanup is not on the cancellation response's critical path. The completion represents only this cleanup sub-operation, not overall conversation or Project cancellation.

For authority with a recorded stage identity, ADR-380's existing intent-before-removal protocol continues to apply. Missing targets or markers are accepted only when the exact cleanup intent predates that observation and the remaining identity checks show no replacement. Unknown/replaced paths, mismatched identities, unexpected entries, and unsupported safe operations remain fail-closed.

## Consequences

- **Positive:** a bootstrap outage is scoped to new multi-root composition capability; persisted authorities are not silently retargeted; a no-stage authority can be settled without treating path names or markers as ownership.
- **Negative:** an interrupted parent reservation, changed parent, or any occupant at either no-stage path can leave the composition unavailable or cancellation cleanup unresolved for operator intervention.
- **Neutral:** cancellation remains immediate even when cleanup remains pending or ambiguous; no-stage completion proves locked absence, not that Phoenix removed a resource.

## References

- [ADR-380](380_private-project-composition-install-and-cleanup.md)
- [ADR-381](381_instance-composition-parent-reservation-is-durable-and-fail-closed.md)
- `project_composition_parent::initialize`
- `project_composition_parent::verified_ready_binding`
- `creation_worker::realize_owned_project_composition_inner`
- `creation_worker::reconcile_product_creation_cleanup_with_contention_hook`
- `project_workspace_composition::validate_no_stage_for_cleanup`
- `Database::complete_project_composition_no_stage_cleanup`
- [Conversation-creation requirements](../conversation-creation/requirements.md)
- [Project-composition Allium](../conversation-creation/project-composition.allium)
