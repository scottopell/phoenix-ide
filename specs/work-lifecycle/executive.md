# Work Lifecycle — Executive Summary

## What This Spec Covers

One re-runnable Close operation for a Git-backed ProductConversation. Close inspects the conversation's worktrees and either reports every blocker at once with no effects, or stops owned processes, moves each worktree aside, rechecks the moved copy, deletes it, and moves the conversation to History. Retrying means calling Close again. Close does not mutate repository refs or pull requests and does not create recovery artifacts.

## Current Contract

- `close_conversation` may be called by the conversation's own agent, its parent or Coordinator, or the user. A sub-agent cannot close its parent's conversation.
- Every call runs from current state. Nothing from an earlier Close is retained or consulted. "Already closed" is the only replayed result.
- Staged, unstaged, conflicted, untracked, ignored (including build), submodule, and unreachable-commit content blocks deletion. `.gitignore` is not permission to discard, and there is no force or discard option.
- A blocked result lists every blocker across every WorkScope, groups ignored and untracked content by top-level directory, and lists running owned processes that Close would stop.
- After the move aside, only positive evidence of an external writer blocks; an uninspectable process is logged, not a blocker.
- A late blocker moves the worktree back to its original path; nothing is deleted.
- Startup performs no Close effects. A worktree left at a retirement path is picked up by the next Close.

The governing decision is [ADR-300](../adrs/300_close-is-a-rerunnable-inspect-then-retire-loop.md) (Proposed).

## Implementation and Qualification Status

**The implementation follows the superseded ADR-286 contract, not this one.**

| Area | Contract | Status |
|---|---|---|
| Callers | Own agent, parent/Coordinator, user; sub-agent refused | Not implemented: only the Coordinator can call native Close |
| Repeated request | Runs again from current state; "already closed" from History | Not implemented: duplicate calls replay the retained operation result |
| Blocked Close has no effects | Inspect before stopping processes | Not implemented: owned processes are stopped before inspection |
| Complete grouped inventory plus running owned processes | One result, grouped by top-level directory | Not implemented: per-item rows, no running-process list |
| Move aside, recheck, delete | Rename, positive-evidence writer check, re-inspect, delete | Implemented (`PhysicalDeletionDriver::after_move`) |
| Move back on late blocker | Rename back to original path | Not implemented: the copy stays at the quarantine path |
| Retry | Call Close again | Not implemented: separate explicit Retry with run ordinals and typed plans |
| Missing worktree | Reachable registered HEAD lets Close remove the stale registration | Not verified against this contract |
| Installed acceptance | Clean Phoenix-created worktree closed through the live model on an installed build | Failed on rc.22 (writer-scan EPERM); fix in rc.23, not yet installed |

The bedrock Allium Close model (`CloseObligation`, `CloseRun`, retry admission, and related invariants) has not yet been reconciled with this contract.
