# ADR-315: Task approval does not require Git

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-PROJ-003, REQ-PROJ-004, REQ-PROJ-006, REQ-PROJ-012, REQ-PROJ-018, REQ-PROJ-033, REQ-PROJ-036, REQ-BED-027, REQ-BED-028, REQ-TAT-003, REQ-SG-012

## Context

Proposing and approving a task were limited to conversations with an allocated Git worktree. Approval no longer performs Git operations, so the limit only withheld plan review from direct conversations and directories that are not repositories.

## Options considered

1. Keep the Git condition. Retains a distinction that approval no longer uses.
2. Drop every workspace condition. Approval would have no scope to grant authority to and no file to review.
3. Require an attached active WorkScope with a filesystem workspace.

## Decision

Choose option 3. Direct conversations receive `propose_task`. Their prompt says to start work without a plan review and to use the tool only when the user wants to review a task file first. Sub-agents and the Coordinator stay excluded.

## Consequences

- Plan review works the same in a directory without a repository.
- Direct conversations carry one more tool definition.
