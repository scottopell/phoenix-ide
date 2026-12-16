# ADR-382: Keep Ember recap separate from tracking and chat

- **Status:** Accepted
- **Date:** 2026-12-16
- **Affects:** REQ-ETR-001–006

## Context

Ember’s tracking scanner can retain requested work and bookmarks. Recovering what the user left open also needs unassigned questions, decisions, and things worth revisiting after a new fact. Reading a recap should not admit an Ember turn, and the owner should not have to keep the index current.

## Options considered

- Reuse tracking rows for the recap. This would conflate an endorsed possibility with work Ember tracks and would let feedback change tracking state.
- Build the recap in an ordinary Ember turn. This would admit a foreground turn with existing action tools and would make reconstruction depend on the chat prompt.
- Maintain a separate read-only projection after opt-in. This costs a second budgeted inference pass but lets the owner evaluate it before giving Ember any new context.

## Decision

Keep a discardable topic projection of Ember’s own local history, maintained by a bounded automatic scanner after opt-in. Reuse the baseline scanner’s bounded source reader, provider eligibility and wake pattern, not its checkpoints, supervisor or tracking writes. Opening the recap only reads the projection. Store explicit feedback independently and rebind by exact evidence, not topic names. Reject use from the generic local and peer SQL tools. Named Coordinator admission and history stay independent.

## Consequences

The recap can be evaluated in a normal Phoenix release without giving Ember more context or permissions. Coverage may be incomplete; report the gaps and never interpret silence as neglect. Rebuilding can leave feedback unmatched rather than risk applying it to the wrong subject. The owner can suspend scanning without losing the last valid recap.
