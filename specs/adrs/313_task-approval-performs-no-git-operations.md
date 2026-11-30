# ADR-313: Task approval performs no Git operations

- **Status:** Accepted; supersedes the approval-time commit and branch promotion described by ADR-023
- **Date:** 2026-11-30
- **Affects:** REQ-PROJ-004, REQ-PROJ-006, REQ-BED-028, REQ-BED-046, REQ-TAT-003, REQ-TAT-006

## Context

Approving a task staged and committed the task file, wrote ignore configuration, and in a managed planning worktree renamed the planning branch. Follow-up approval and planning approval had separate Git workflows, each with compensation for partial failure. A commit made during approval could include changes the user had already staged. The approved content, authority, message and next state were already persisted in one database transaction, so the Git work carried nothing that execution depended on.

Hard deletion of a managed planning conversation force-deleted its planning branch. That was safe only because approval had renamed the branch away.

## Options considered

1. Keep Git mutations and narrow what they stage and commit. Retains separate workflows and their compensation.
2. Make Git and database persistence succeed together. Requires a distributed transaction for a convenience.
3. Record approval only in the database and treat the task-file status as a later effect.

## Decision

Choose option 3. Approval rereads the reviewed file, persists the existing approval transaction, adopts runtime authority, and only then tries to rename a taskmd file to `in-progress`. The rename has a bounded number of attempts and never overwrites a file. If it fails, Phoenix records a visible system message and the approved work continues. One path serves planning, follow-up and detached conversations.

Conversation deletion never deletes a branch. A planning branch can now hold approved work.

## Consequences

- Agents decide when to create branches and commits.
- A managed planning branch keeps its `task-pending-*` name.
- A crash between the database commit and the rename leaves the file's old status; the approval is still valid.
- Deleted conversations can leave branches behind.
- The native approval execution evidence that depends on approval-time commits no longer describes the approval path.
