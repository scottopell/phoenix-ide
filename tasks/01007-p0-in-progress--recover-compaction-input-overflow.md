# Recover when the provider rejects a compaction prompt as oversized

Production Ember on 0.13.2-rc.40 (4a114d36d) entered compaction at 4:11 p.m. ET on December 9. Phoenix estimated 704,250 input tokens, never called a token counter, and retained all 2,337 rendered history entries. The Gemini 4 Neon gateway reported 1,100,935 input tokens against 1,048,576. The explicit retry on Opus 5.5 retained the same history and got 1,411,896 against 1,000,000. Both exact gateway responses were classified as generic invalid requests. The same durable operation retained its original transcript and accepted predecessor handoff, with no committed successor.

- Recognize the two verified gateway error shapes as authoritative input overflow and keep unrelated HTTP 400s generic.
- On counted input overflow, allow a bounded smaller submission within the same handoff generation, retaining the complete accepted predecessor handoff, mandatory instructions, newest suffix and full output reservation.
- Keep the existing recoverable failure path if mandatory input cannot fit or the smaller submission also fails. Never resubmit the unchanged oversized payload as capacity recovery or create a synthetic handoff.
- Regress both provider shapes and verify that the production entry point submits less history, preserves the accepted handoff, and emits a single successful continuation result. Validate the production recovery separately.

## Production recovery

At 4:17 p.m. ET, switched the existing operation to GPT-6.2 Sol on the Codex access plan (272,000 context). The planner retained 384 entries, including the full accepted predecessor handoff. The provider recorded 175,409 input tokens and 5,383 output tokens, and the summary committed at 4:19 p.m. ET. Used the normal Continue action with the exact persisted summary because the Coordinator's automatic continuation preference is off. Verified one successor `coordinator-c5fa8e9e-3`, generated-predecessor-context opening authority, and successful model/tool rounds on the new Coordinator head. The runtime patch was not used for the live recovery.

## Source validation

The gateway regression injects both recorded HTTP 400 response shapes through the LLM error boundary. It verifies one smaller tool-free request with a distinct provider attempt and capacity-plan identity, an intact accepted handoff and contiguous newest suffix, full output allowance, and one continuation response. The continuation test selection passed 159 tests with one opt-in test ignored. Provider HTTP classification, Clippy for both crates, formatting, task validation, Allium and spec shape passed. Production rollout of the patch remains pending.
