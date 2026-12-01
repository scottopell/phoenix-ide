# ADR-348: New conversations have one shape

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-SEED-002, REQ-TASKS-UI-005, REQ-PROJ-002

## Context

Ordinary creation gives a Git directory a detached worktree that starts plan-first, and any other directory a Direct conversation. The compatibility endpoint also accepted `managed`, `branch` and `auto`, with their own branches, worktree code and recovery. Only a task's "Start working" button still sent one of them.

## Options considered

1. Keep the modes. Retains a second creation pipeline that nothing needs.
2. Convert stored conversations of the old kinds. Migrates history and live worktrees for no user benefit.
3. Refuse the modes for new creations, delete their code, and leave stored conversations as they are.

## Decision

Choose option 3. `POST /api/conversations/new` accepts an omitted mode or `direct`. "Start working" prefills New conversation instead of creating anything.

## Consequences

- A stored job with an old mode that has not finished fails with a message. Its worktree and temporary branch are removed as for any failed creation; no agent has run in it. Its prompt survives for starting over.
- Branch, Work and Explore conversations stay readable and usable.
- A conversation started from a task has no link back to the conversation the task was opened from.
- Only stored Explore conversations carry a next-task-ID hint.

## References

- `create_conversation_with_id`, `provision_conversation`
- `ui/src/newConversationDraft.ts`
