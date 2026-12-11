# Work Lifecycle — Executive Summary

## What This Spec Covers

One re-runnable Close operation for a Git-backed ProductConversation. Close inspects the conversation's worktrees and either reports every blocker at once with no effects, or stops owned processes, moves each worktree aside, rechecks the moved copy, deletes it, and moves the conversation to History. Retrying means calling Close again. Close does not mutate repository refs or pull requests and does not create recovery artifacts.

## Current Contract

- `close_conversation` may be called by the conversation's own agent, its parent or Coordinator, or the user. A sub-agent cannot close its parent's conversation.
- Every call runs from current state. Nothing from an earlier Close is retained or consulted. "Already closed" is the only replayed result.
- Staged, unstaged, conflicted, untracked, ignored (including build), submodule, and unreachable-commit content blocks deletion. `.gitignore` is not permission to discard, and there is no force or discard option.
- A blocked result lists every blocker across every WorkScope, reports ignored and untracked content by its ignored or untracked root (never a tracked parent), and lists running owned processes that Close would stop.
- After the move aside, only positive evidence of an external writer blocks; an uninspectable process is logged, not a blocker.
- A late blocker moves the worktree back to its original path; nothing is deleted.
- Startup performs no Close effects. A worktree left at a retirement path is picked up by the next Close.

The governing decision is [ADR-300](../adrs/300_close-is-a-rerunnable-inspect-then-retire-loop.md) (Proposed).

## Implementation and Qualification Status

Every Close entry point runs the ADR-300 core (`runtime/close_simple`). The retained-operation (ADR-286) machinery, its code-level admission checks, and its CI qualification are deleted. The ADR-286 tables and the triggers that read them are dropped by `drop_close_attempts` ([ADR-338](../adrs/338_retire-retained-close-attempt-records.md)).

| Area | Contract | Status |
|---|---|---|
| Callers | Own agent, parent/Coordinator, user; sub-agent refused | Partial: Coordinator, the conversation's own agent, and the user (Close button, Abandon, Mark-merged, Archive, and Archive chain; the latest running turn is stopped first). Sub-agents never receive the tool (separate registry). A parent conversation closing its child is not implemented |
| Self-close ends the calling turn | No further tool call or LLM request after success | Done: a self-close mixed with other tool calls in one response is rejected before any runs (`test_self_close_must_be_only_tool`), and a History conversation's next LLM dispatch becomes a cancel (REQ-BED-029) |
| Repeated request | Runs again from current state; "already closed" from History | Implemented for the Coordinator tool |
| Blocked Close has no effects | Inspect before stopping processes | Implemented for the Coordinator tool |
| Complete grouped inventory plus running owned processes | One result, one entry per ignored or untracked root | Implemented for the Coordinator tool |
| Running turn of another participant | Blocker naming the participant | Implemented for the Coordinator tool |
| Move aside, recheck, delete | Rename, positive-evidence writer check, re-inspect, delete | Implemented (`close_simple::close_worktrees`) |
| Move back on late blocker | Rename back to original path | Implemented; stopped processes stay stopped and Bash/tmux admission reopens |
| Retry | Call Close again | Implemented for the Coordinator tool |
| Missing worktree | Reachable registered HEAD lets Close remove the stale registration; absent owning repository under `<repo>/.phoenix/worktrees/<name>` lets Close continue; inaccessible paths or still-present uninspectable repos block | Implemented; registration found from the worktree's `.git` file or `<repo>/.git/worktrees` |
| Close outcome in transcript and to watchers | Success, blocked and already-closed outcomes recorded | Partial: success writes an outcome message and publishes `archived`; blocked and already-closed reach only the caller |
| Shared-checkout conversation (REQ-WL-002g) | Close releases nothing Git-owned | Implemented; `shared_checkout_publishes_in_the_exact_directory_and_survives_close` and `shared_and_managed_conversations_coexist_and_close_independently` close against throwaway repositories and compare files, refs, index, status, worktree list and exclude file before and after |
| Startup | No Close effects | Implemented: the core runs only on request |
| Installed acceptance | Clean Phoenix-created worktree closed through the live model on an installed build | Not run for the ADR-300 core |

The bedrock Allium Close model (`CloseObligation`, `CloseRun`, retry admission, and related invariants) has not yet been reconciled with this contract.
