# iOS vNext — ProductConversation migration and expansion

## Outcome

Coordinate the native-client migration and its systematic UI expansion without implementing against the superseded transcript-row conversation model.

## Gate

The fixture harness is done. Core migration (04004) consumes the shipped ProductConversation REST aggregate while preserving transcript-row SSE/session ownership. Permanent delete and later capability sections do not block it. The audit's phases (ADR-309) do not wait for it.

## Ordered sections

1. Deterministic rendering fixture harness (04005, done).
2. ProductConversation migration (04004).
3. Durable composer draft (42003), Markdown rendering (04008), and status indicator (42004), in parallel.
4. Message annotations (42005).
5. Polish (42006), starting with the patch renderer of tool-output rendering (04007).
6. Conversation status and actions (04006).
7. Deferred by ADR-309: grounding and file browsing (04009), prose reader and comments (04010).

The fixture harness is one bounded implementation task. Other section tasks are umbrella owners, not instructions to implement broad features in one PR; split them only when scheduled concurrent work has genuinely separate source ownership.

## Completion

The umbrella completes only when the migration is shipped and every section's committed leaf queue is complete or deliberately removed from scope through a recorded product decision.

## Out of scope

ProductConversation architecture decisions themselves. Those remain in the ProductConversation program, specs, Allium, and ADR chain.
