# ADR-299: Keep Disk worktree inventory read-only

- **Status:** Accepted
- **Date:** 2026-11-28
- **Affects:** REQ-DEPLOY-001, REQ-DEPLOY-004, REQ-DEPLOY-008

## Context

About → Disk displays worktrees both to identify what occupies disk space and
as an entrypoint for deleting leftovers. The absence of a live conversation
owner does not mean the checkout, its contents, or its Git registration can
be discarded as part of a disk report.

## Options considered

- Keep the existing cleanup action behind more eligibility checks. This keeps a
  second deletion entrypoint in an otherwise diagnostic surface.
- Hide the UI action but keep the API. Clients could still invoke the deletion
  path directly, leaving the underlying problem intact.
- Remove both the action and endpoint while retaining the inventory and live
  conversation links.

## Decision

Retire the leftover-worktree cleanup button and its POST endpoint. Keep the
inventory and existing links to live owners, without a cleanup-eligibility
flag. This decision does not alter explicit teardown or inventory discovery.

## Consequences

Old calls to the retired route are refused. Leftovers remain visible and are
not removed through About → Disk. No database migration or Close change is
needed.
