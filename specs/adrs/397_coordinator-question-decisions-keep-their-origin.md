# ADR-397: Coordinator question decisions keep their origin

- **Status:** Accepted; partially supersedes ADR-113
- **Date:** 2026-12-24
- **Affects:** REQ-GR-007, REQ-BW-003

## Context

ADR-113's question recipe permits the Coordinator to submit either exact user-provided answers or its own delegated decisions through the public `/respond` route. That route records `UserApi` origin, while REQ-BW-003 requires Coordinator decisions to retain Coordinator origin. The native watched-question tool records Coordinator provenance but admits only eligible handovers.

## Options considered

1. **Keep ADR-113's broader recipe.** It is convenient, but attributes Coordinator decisions to the API user channel.
2. **Forbid public question responses by the Coordinator altogether.** This preserves the distinction but unnecessarily excludes relaying exact user-provided answers.
3. **Choose the route by decision origin.** Permit exact user-provided answers through public HTTP; require the native eligible handover for Coordinator decisions. This preserves attribution without adding an API mechanism.

## Decision

Choose option 3. Prefer `answer_conversation_question` when eligible; require it and its Coordinator provenance and handover eligibility for delegated Coordinator decisions. Public `/respond` may relay only exact user-provided answers to every question, accurately recorded as `UserApi`, a channel classification rather than proof of human authorship. Do not use HTTP to bypass native eligibility or relabel a Coordinator decision. Preserve exact question identity, complete answers and the public route's single-submission and uncertainty rules. Native retry and peer rules remain separate.

This supersedes only ADR-113's permission to submit delegated Coordinator decisions through public `/respond`; its non-exhaustive recipe policy and other boundaries remain in force.

## Consequences

- **Positive:** Recorded provenance distinguishes Coordinator decisions from answers relayed through the user API channel.
- **Negative:** A delegated decision cannot use the native tool without an eligible handover; the public route is not a workaround.
- **Neutral:** This is instruction and recipe policy, not a new API authentication or semantic authority check. Existing API authorization remains unchanged.

## References

- [ADR-113](113_coordinator-api-recipes-are-non-exhaustive.md), partially superseded; [ADR-373](373_coordinators-review-task-proposals-through-guarded-inspect-and-decide-actions.md).
- [Coordinator requirements](../global-recall/requirements.md) REQ-GR-007; [blocking waits](../blocking-waits/requirements.md) REQ-BW-003.
- [Coordinator authority](../coordinator-authority/requirements.md) REQ-AUTH-009; [federation](../federation/requirements.md) REQ-FED-031; [questions](../ask-user-question/requirements.md) REQ-AUQ-009.
- `respond_to_question`, `AnswerConversationQuestion::answer_local`, `SendChatApplicationService::respond_to_question`.
