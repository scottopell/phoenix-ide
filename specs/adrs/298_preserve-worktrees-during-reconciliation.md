# ADR-298: Preserve worktrees during reconciliation

- **Status:** Accepted
- **Date:** 2026-11-28
- **Affects:** REQ-PROJ-015

## Context

Startup and terminal recovery used the same worktree reconciliation pass to
mark missing checkouts unavailable, prune Git registrations across a repository,
and find and remove checkouts without a live owner. A clean status or an absent
live owner does not make deletion part of recovery, and a broad prune can remove
registrations unrelated to the conversation being reconciled.

## Options considered

- Keep the sweep and add more checks for safe deletion. This still makes recovery
  responsible for deciding when the user's checkout has no value.
- Remove reconciliation entirely. This would lose the existing missing-checkout
  state and terminal recovery projection.
- Preserve the state projection and remove the Git mutations. This leaves
  explicit teardown responsible for deletion.

## Decision

Keep reconciliation of known missing checkout paths and the existing terminal
recovery projection. Remove automatic checkout reclamation and repository-wide
prune from that pass. Leave explicit teardown and creation recovery under their
existing authority; do not add a replacement sweep.

## Consequences

A checkout or stale registration can remain after its conversation no longer
uses it. Startup does not trade that disk space for a risk of deleting data or
registrations the user still needs. This change requires no migration and does
not change Close, task approval, or creation entrypoints.
