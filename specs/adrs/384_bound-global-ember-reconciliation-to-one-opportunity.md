# ADR-384: Bound Global Ember reconciliation to one opportunity

- **Status:** Accepted
- **Date:** 2026-12-18
- **Affects:** REQ-GR-007, REQ-GR-025–028

## Context

Ember can finish genuine work with no input likely to follow, or lose its last wake source after finishing. Idle is not a reliable decision point: Stop and failure can leave the same visible state, steering may still be owed, and a watched worker's terminal fact often provides the next input itself. Assistant prose cannot establish whether another input is expected or whether a pause was explicit.

## Options considered

- **Require a reminder or watch after each progress report.** Reuses existing tools, but depends on Ember remembering to arrange the next input. It misses a later loss of coverage and encourages unnecessary timers.
- **Track coverage per workstream or keep retrying while idle.** Could catch one stalled dependency among many, but needs a reliable mapping from obligations to wake sources and, for remote execution, an ongoing source of fresh peer status. It risks repeated model work that the user did not ask for.
- **Give Global Ember one runtime reconciliation opportunity after successful genuine work.** Uses committed settlement and available wake facts. It can survive later loss of the last source without recurring follow-ups or new peer calls.

## Decision

Choose one opportunity, owned by the singleton's stable ProductConversation and carried across transcript continuation. Real input takes precedence. A viable owned local watch or future Ember reminder holds the opportunity open; unknown remote execution does not. Authenticated remote facts that are already staged and deliverable still take the ordinary input path. An exact `done` or `wait` declaration suppresses the check without changing subscriptions, reminders or admission gates.

Use ordinary direct admission to accept the fixed `SystemGenerated` input and spend the allowance in the same commit. A separate mark-after-send would allow a lost acknowledgement or a competing pass to duplicate the check. The input asks Ember to review existing obligations, not take on new work or infer user approval.

## Consequences

- Committed work can get one check after a source disappears, including across a restart. Fresh or historical Ember state does not start work by itself.
- An unrelated watch or timer can mask an idle dependency. After the opportunity is spent, losing a source created during reconciliation does not earn another check. Genuine new input must settle successfully before Ember can earn another.
- The change adds no peer probe, polling, wake scheduler or per-workstream liveness promise. Stop, pause, approval, and ordinary delivery retain their existing boundaries.

## References

- [Global Ember requirements](../global-recall/requirements.md#req-gr-025-earn-one-reconciliation-opportunity-after-genuine-work) and [liveness model](../global-recall/ember-liveness.allium).
- [ADR-070](070_trusted-input-provenance-and-global-watches.md), [reminders](../reminders/requirements.md), and the [direct-chat profile](../durable-workflows/requirements.md#direct-chat-profile).
- `DirectTurnWorker::discover_inputs`, `SendChatApplicationService::send_with_admission_guard`, and `WorkflowRepository::accept_authoritative_turn` are the existing discovery and admission boundaries.
