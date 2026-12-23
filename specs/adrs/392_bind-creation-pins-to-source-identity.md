# ADR-392: Bind managed creation pins to source identity

- **Status:** Accepted
- **Date:** 2026-12-22
- **Affects:** `specs/conversation-creation` REQ-CCR-005A

## Context

A durable starting OID does not distinguish two checkouts of the same commit. An interrupted creation could rediscover a replacement at the original path and provision against a different source. Existing reservations record paths, not physical identities, so they do not establish the original source on their own.

## Options considered

- Rediscover the source from the current path and OID: rejected because an unrelated replacement can have the same OID.
- Backfill identities for interrupted legacy jobs from today's filesystem: rejected because that evidence cannot establish past custody.
- Record physical source witnesses atomically for new pins, and retain unresolved older jobs without guessing: selected.

## Decision

Persist checkout, per-worktree Git-directory and common-directory physical witnesses with each newly selected managed creation pin in one claim-fenced transaction. Recheck them before replay and worktree mutation. Preserve existing creation and workspace records without relocating published workspaces or inferring missing witnesses from current filesystem paths. An unfinished identity-less pin whose durable evidence cannot prove its source requires non-destructive manual investigation.

## Consequences

An interrupted older job may need operator investigation even when the path looks unchanged. Published workspaces retain their existing reopening behavior. This uses the existing cleanup-ambiguity outcome and the same-user threat boundary of REQ-CCR-005; it does not introduce a recovery subsystem or promise protection against hostile concurrent filesystem changes.
