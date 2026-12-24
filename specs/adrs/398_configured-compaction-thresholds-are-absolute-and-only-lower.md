# ADR-398: Configured compaction thresholds are absolute and only lower the default

- **Status:** Accepted
- **Date:** 2026-12-24
- **Affects:** REQ-LLM-020, REQ-BED-019, REQ-BED-023, REQ-BED-024, REQ-STR-001

## Context

Every conversation compacts at 90% of its model's context window. On a window of about one million tokens that is roughly 900,000 tokens, more than some operators want to pay for or rely on. The operator needs a lower point for those models without changing smaller ones.

## Options considered

1. **One token cap for every model** — the smallest configuration, but models cannot differ.
2. **A percentage of the window** — scales automatically, but gives different token counts on 1,000,000, 1,048,576 and 1,050,000 token windows.
3. **An absolute default for large windows plus overrides by model ID** — two settings, with predictable counts and per-model control.

For sub-agents, applying the limit would bound their cost, but they have no continuation flow, so reaching it fails the run and loses unfinished work.

## Decision

Adopt option 3, as chosen by the operator. The limit is the lower of the configured count and 90% of the effective route's window, so configuration cannot remove the room reserved for the continuation summary. Sub-agents keep 90%. The context indicator keeps its full-window scale and marks the configured point.

Values below 100,000 tokens are rejected because standing instructions and tool schemas alone can take tens of thousands, leaving little room between compactions. The limit also bounds the successor's input space when a handoff is planned, generated or reviewed. When instructions and tools leave no useful room below it, automatic generation stops with a capacity conflict instead of producing successors that compact at once. A handoff the user then reviews is held only to the model's capacity, so the conversation can still move on.

Stale tool-result clearing takes its high-water mark from the lower of the model's input room and the configured limit. Otherwise a lower limit would summarize a conversation that clearing could have kept at full fidelity.

## Consequences

- **Positive:** operators can bound large-window conversations; the threshold calculation has one implementation shared by the state machine, executor and model metadata.
- **Negative:** a change needs a Phoenix restart, and a sub-agent on a large-window model can still use 90% of it.
- **Negative:** lowering the limit also applies to a generated handoff whose successor is not yet reserved. One that is now too large must be shortened, edited, or continued on another model. An opening already accepted for a reserved successor is exempt because it can no longer be edited.
- **Neutral:** without a `[compaction]` table, compaction behavior is unchanged.

## References

- `CompactionThresholds::limit_for`, `context_threshold_tokens`, `ConvContext::context_exhausted_by`
- `specs/llm/requirements.md`, `specs/bedrock/requirements.md`
