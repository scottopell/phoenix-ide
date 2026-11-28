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
