# ADR-342: Only Close removes an existing conversation's worktree

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-BED-032

## Context

Close inspects a worktree, refuses when removal would lose work, moves the worktree aside and rechecks before deleting it. The shared resource-cleanup cascade had a second path: `git worktree remove --force`, then recursive filesystem deletion, then a repository-wide prune. It inspected nothing. Permanent delete reached it, and so did the end of a sub-agent whose stored mode carries a worktree path.

## Options considered

1. Keep the forced removal as a fallback. Retains a path that can discard uncommitted work.
2. Route both callers through Close inspection. Adds a second entry into Close for rows Close already handles.
3. Remove the step. Worktrees it would have removed stay on disk.

## Decision

Choose option 3. The shared cascade stops processes and closes the tmux, terminal and browser resources of a scope nothing else owns. It removes no worktree, registration or branch.

## Consequences

- A worktree still present when its conversation is deleted stays on disk and registered with Git until the user removes it. About counts its bytes; without a conversation row it does not list the path.
- Creation still rolls back the worktree of its own failed attempt, and Close still removes worktrees it has inspected.

## References

- `run_runtime_resource_cleanup_cascade`
- REQ-WL-002b
