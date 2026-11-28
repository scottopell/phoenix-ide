# ADR-300: Close is a re-runnable inspect-then-retire loop

- **Status:** Proposed
- **Date:** 2026-11-28
- **Affects:** REQ-WL-001–004 (including 002a–002f), REQ-PROJ-028a; REQ-BED-029; native `close_conversation`

## Context

The product intent for Close is a simple loop:

1. Close freely.
2. If the conversation's environment holds anything Close cannot reconstruct, fail, name it, and delete nothing.
3. The agent (or user) resolves it — commits, pushes, or deletes build output such as `target/`.
4. Close again, which now succeeds.

ADR-286 kept the "exact blockers, no discard override" half of that intent, which remains correct: ignored and build content blocks retirement, and `.gitignore` is not permission to delete. It also kept a model in which a retry is a *continuation of the original Close operation* rather than a new Close. Every later mechanism follows from that model:

- A repeated `close_conversation` call returns the retained failed result instead of re-running (REQ-WL-002f), so step 4 does not work: after `rm -rf target/`, the same call reports the old failure.
- A retry is a separate admission requiring an explicit user Retry, fresh evidence that the original failed precondition resolved, a new monotonically increasing run ordinal under the original attempt, and restriction to the exact remaining resources of the original plan (REQ-WL-002c).
- The first capture establishes an immutable original-snapshot anchor that retries must preserve, with schema-enforced sealing, negative exclusion of pre-migration attempts, and dedicated replay rules (REQ-WL-002f).
- Cleanup between attempts "requires separate authority", and a retry that might discard work must stop and produce a concrete proposal (REQ-WL-002c).
- Stop, crash and restart during a run need cancellation fences, lease custody, atomic terminalization and startup recovery of pending obligations, because a run is a durable workflow with a resumable tail.
- Only the trusted Coordinator may call Close; a conversation's own agent cannot close itself.

The implementation is roughly 95k lines across `close_foundation`, `close_retirement`, `native_close` and their tests, accumulated over more than a dozen merged PRs, and the remaining open gap (a scoped Stop awaiting a SQLite claim before the Initial Close cutoff check) is a property of the durable-run model rather than of retiring a worktree.

Close's own effects are naturally idempotent: stopping an already-stopped process, removing an absent tmux session and deleting an absent directory are no-ops. A Close that always starts from fresh inspection therefore cannot repeat a completed effect, without any record of which effects completed.

## Options considered

1. **Keep ADR-286 and finish the durable-run model.** Preserves an exact per-attempt audit trail and atomic retry provenance. Costs: the open Stop/cutoff and admission-fence work, continued coupling to the lifecycle simplification branch, and a contract under which the intended clean-up-and-close-again journey does not work without a separate user Retry decision. Rejected.
2. **Use `git worktree remove` (without `--force`) as the safety oracle.** Collapses inspection to Git's own rule. Rejected: Git deletes ignored files without asking, which would silently destroy ignored-but-unique content such as `.env` files or hand-built data, contrary to the intent that Close fails and names anything it cannot reconstruct.
3. **Close is a stateless, re-runnable inspect-then-retire operation; a retry is simply another Close.** Selected.

## Decision

Choose option 3.

### One operation, always from scratch

Every `close_conversation` call runs the same sequence against current state. There is no retained operation, attempt, run ordinal, original-snapshot anchor, typed retry plan, or retry admission. Calling Close again after a failure *is* the retry. Calling Close on a conversation that has already closed returns "already closed" from the conversation's lifecycle state; that is the only idempotence required, and it also answers a lost response.

### Sequence

1. **Inspect** the registered WorkScope worktree(s) in place. If any blocker exists, return the inventory and stop. Nothing is stopped, moved or deleted, so a blocked Close is harmless to a running conversation.
2. **Stop** the conversation's owned processes (Bash, tmux, PTY, browser) through their existing shutdown authorities, excluding the in-flight tool call that invoked Close.
3. **Move aside**: rename the worktree to a Phoenix-private retirement path on the same filesystem.
4. **Check the moved copy**: an external process with positive evidence of holding a descriptor or working directory inside it is a blocker (ADR-293's positive-evidence rule). Re-inspect the moved copy for content blockers.
5. **Delete** the moved copy and its Git worktree registration, then move the conversation to History.

If step 4 finds a blocker, rename the copy back to its original path and return the inventory. If the original path has been recreated in the meantime, leave the copy at the retirement path and name both locations in the inventory; never delete either. Owned processes stopped in step 2 stay stopped in that case: an owned process that wrote between step 1 and step 3 has made Close fail after its processes were stopped. Nothing is deleted, and the next Close starts again from step 1. This is rare and accepted.

### A blocked result lists everything at once

Inspection does not stop at the first blocker. A blocked result names every blocker across every targeted WorkScope in one inventory, so one round of cleanup is enough. The same result also lists the conversation's owned processes that are still running (for example a `cargo build` still writing into `target/`). These are not blockers; they are marked as processes Close will stop once the blockers are cleared. The agent can then stop a process that would otherwise recreate the content it is about to delete.

### Blockers are unchanged in kind

Staged, unstaged, conflicted, untracked, ignored (including build output) and initialized-submodule content, and HEAD or detached commits not reachable from any branch, remote-tracking ref, tag or stash, block retirement. There is no discard override, classifier or salvage step. The inventory is grouped so it is actionable: ignored and untracked content is reported per top-level directory with entry counts and sizes, not as every file below `target/` or `node_modules/`.

### Why move-aside closes the inspection/deletion race

Inspect-then-delete in place has a time-of-check/time-of-use window: anything written to the worktree after inspection is deleted. Renaming the directory first removes it from its original path, so no process can reach it by path any more — a new open, editor save or `cd` into the old path fails or creates a fresh directory at the original location, which Close does not touch. The only processes that can still write into the moved copy are those already holding a descriptor or working directory inside it, which is exactly what step 4 checks for after the move. Phoenix's own processes are already stopped by then. Re-inspecting the moved copy and then deleting it leaves a residual window only for an external process that held a handle inside the tree, was not detected, and wrote between the re-inspection and the deletion. That residual is accepted.

### Callers

A conversation's own agent may close itself. The conversation's parent or Coordinator and the user may also close it. On success the tool result is the final message of the calling turn and no further tool calls run in that conversation. On a blocked Close the tool result is the inventory and the conversation continues normally, so the agent can resolve the blockers and call Close again.

### Interruption

A Close call is a single tool call. Stop before step 3 ends it with no effect. Once step 3 begins, the call runs to completion or to a step-4 failure (bounded by its deadline) before Stop takes effect. A crash at any point leaves the worktree at its original path, at the retirement path, or gone. The next Close call treats an existing retirement-path copy for that WorkScope as its target and starts from step 4. Startup performs no Close effects (consistent with ADR-298).

### Retained safeguards

Close acts only on registered WorkScope resources and their exact identities (tmux instance identity, private retirement directory). It never mutates branches, refs or pull requests, and it creates no recovery artifacts.

## Consequences

- **Positive:** The intended journey works: Close, see `target/` named, delete it, Close again.
- **Positive:** Agents can close their own conversations without Coordinator involvement.
- **Positive:** A blocked Close no longer stops processes, so trying Close early is free.
- **Positive:** Retry provenance, original anchors, run ordinals, admission fences, lease custody and startup obligation recovery are no longer requirements. Most of the existing Close persistence and retry code becomes removable.
- **Negative:** There is no per-attempt durable audit trail. Each failure is visible only as the tool result and transcript, not as a retained run record.
- **Negative:** The undetected-external-handle residual described above can delete content written in a sub-second window.
- **Negative:** Existing Close tables, migrations and retained historical operations must be retired or left inert. That is a separate migration decision under the compatibility policy, not something this ADR settles.
- **Neutral:** REQ-WL-002a–002f, REQ-WL-004 and REQ-BED-029 must be rewritten to this contract, and the Work Lifecycle Allium and executive must be reconciled with it, before implementation.

## References

- Supersedes [ADR-286](286_close-uses-exact-blockers-and-explicit-retry-only.md) (retry model and Coordinator-only authority; its blocker kinds and no-discard rule are carried forward here).
- Supersedes the retained parts of branch-local [ADR-288](288_unified-close-idempotence-and-bounded-completion-retry.md) (source-bound retained-operation idempotence).
- Supersedes [ADR-241](241_close-writer-authority-is-immutable-run-evidence.md)'s immutable per-run writer evidence; writer evidence is now checked live at step 4.
- Retains [ADR-293](293_native-close-requires-positive-external-writer-evidence.md) (positive writer evidence), [ADR-040](040_close-uses-scope-gates-and-tmux-only-durable-identity.md) tmux identity, and [ADR-298](298_preserve-worktrees-during-reconciliation.md).
- [ADR-088](088_close-stops-on-failure-and-separates-cleanup-from-lifecycle.md): its first-failure stop and observation-only startup are retained; its explicit fresh retry is replaced by "call Close again".
- [Work Lifecycle requirements](../work-lifecycle/requirements.md), [Allium](../work-lifecycle/work-lifecycle.allium), [executive](../work-lifecycle/executive.md).
- Code: `retire_clean_linked_worktree`, `PhysicalDeletionDriver::after_move`, `PhysicalDeletionDriver::verify_confirmed_snapshot`, `PhysicalDeletionDriver::check_external_writers` (the existing move-aside sequence), `close_foundation`, `native_retry`.
