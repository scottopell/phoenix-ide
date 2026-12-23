# ADR-391: Place standalone managed workspaces outside input repositories

- **Status:** Accepted
- **Date:** 2026-12-22
- **Affects:** `specs/conversation-creation`, `specs/work-lifecycle`

## Context

Standalone managed conversations previously allocated linked worktrees below the source repository and modified its local Git exclude. The owner requested stable workspaces outside input roots without changing operational Close, migrating existing workspaces, or modifying source ignore and index data.

## Options considered

- Keep managed worktrees within source repositories and modify local ignore configuration.
- Place newly allocated managed worktrees outside input repositories while retaining existing reservations.

## Decision

New standalone managed conversations use `~/Developer/Phoenix/<product-conversation-id>/checkout` on the server. A persisted reservation keeps its exact repository and path; an existing legacy worktree is verified against its durable ownership marker rather than moved. Replay accepts the exact legacy path or the exact external path under the configured home, not arbitrary persisted paths. A changed configured home therefore leaves an external reservation for investigation rather than treating it as a legacy path. Missing previously owned reservations remain ambiguous and are not recreated or released based on absence alone. Creation failures with active reservations retain those reservations and report an actionable ambiguity. Cancellation cleanup inspects under the repository mutation lock and treats a missing reserved path as ambiguous.

Standalone supplied checkouts remain unchanged. Composed workspaces are a separate follow-on and must use the same external workspace placement rule. No migration, cleanup mechanism, or operational Close change is introduced.

## Consequences

Intact worktrees, including a copy at the retirement path, retain the existing `.git`-based Close inspection. If both the original and retirement copies are missing, including after a partially completed retirement and retry, Close cannot infer the owning repository from an external path and reports incomplete inspection. This deliberately preserves evidence and fails closed rather than inferring deletion safety or releasing resources. The source association and reservation remain authoritative for operator investigation.

A crash after reservation but before materialization requires manual investigation when the destination is missing, including before an ownership token is recorded: a pathname alone does not establish that the source repository has not been replaced. After recording the token, it also does not establish whether an effect started, and absence alone cannot resolve it. The diagnostic directs the operator to inspect the recorded repository, path, Git registration and ownership evidence; no automatic recovery or release is inferred. The existing same-user filesystem threat boundary of ADR-043 continues to apply. Existing published workspaces are not relocated.
