# ADR-306: Question resolutions are a persisted relation

- **Status:** Accepted
- **Date:** 2026-11-29
- **Affects:** REQ-AUQ-014, REQ-CONV-023, REQ-CONV-026, REQ-CONV-007; `question_resolutions`, `AwaitingUserResponse`

## Context

Users want the agent's questions in conversation navigation, showing which still wait and which were answered. Nothing persisted linked a blocking `ask_user_question` to what settled it. The ask's tool result is one fixed text for every outcome. An answer is a user input with a fresh message identity, the origin of whoever answered, and text that differs between the user and the Coordinator. A dismissal is a hidden system marker. Provider tool-use identities can repeat within a conversation ([ADR-082](082_legacy-auq-waits-retain-identity-absence.md)).

## Options considered

1. **Infer the link in the client** from answer text, origin or adjacency. It needs no storage, but text and origin are not evidence, and a reused tool-use identity cross-links two questions.
2. **Store the link in the settling message's content or `display_data`.** The link is addressed field-wise by SQL and by the client, so it does not belong in a JSON column.
3. **A child table keyed on the asking message**, written with the settling message.

For the wire, the resolution could be attached to the asking message or to the settling message. Attaching it to the asking message changes an already delivered message when the answer arrives, so live clients would need an update event.

## Decision

Option 3. `question_resolutions` holds one row per settled ask: asking message, conversation, tool-use identity, outcome (`answered` or `dismissed`) and settling message. Every reference cascades on delete, so deleting a conversation is not blocked by its settled asks.

Settling uses one dedicated effect, `SettleQuestion`, instead of the shared message and state effects. One transaction commits the settling message, the row, the new state, the interaction-response occurrence, the replay clear, and, when a dismissal ends the active direct turn, that turn's completion. Previously the message and the state committed separately, so a crash could leave a settled ask still awaiting. The other user of the input effect, task-approval feedback, resolves no question and keeps that effect. Publication follows the commit. The command returns a closed outcome: committed, not committed, or no longer waiting. After an error one read of the resolution row, or of the state when no ask could be identified, classifies it; the settling message's identity alone proves nothing. Anything else is unclassified and fails stop. The transaction refuses a conversation that does not wait on this ask and request, so a late settlement cannot overwrite a newer one, and refuses a turn terminal that would only replay, because a replay writes no state.

A dismissal known not to have committed keeps retrying, as before. An accepted reply supersedes it: the owed turn completion and retry are dropped. What a settlement writes is derived from its own outcome rather than from per-transition fields a failed settlement may leave behind, so an answer cannot clear the exchange's provider replay. Refusing the reply instead would lose a Coordinator or Slack answer whenever the retry keeps failing. Retained terminals predate this decision; before it, an answer accepted in that window completed the turn and the retry then forced the conversation idle.

The wire carries the resolution on the settling message. Aggregate history is loaded contiguously backwards from the tail, so a client that holds the ask also holds the message that settled it. Shared transcripts carry it too: they already show the question and the answer. A recorded resolution takes precedence over a pending wait.

Migration 194 backfills with typed decoding. Only there is text evidence, because older rows carry no other: an accepted ask is the sole tool call of its message and its result is exactly the awaiting text. The first input after it, before the next agent message, decides. The two answer openings mean answered. The dismissal marker, the early system decline and the later user-role decline mean dismissed. Any other user or skill input leaves the ask unresolved. Content that cannot be decoded is skipped, not fatal to startup.

A wait created before asking messages were recorded has none. Its absence is true and decodes as such. The asking message is the transcript's newest agent message, provided its only tool call has the wait's tool-use identity; an older match cannot be what the wait is waiting on. The migration writes it into the persisted state so clients can show the ask as pending, and runtime load and settlement apply the same rule. An undecodable message identifies no ask and blocks neither startup, load nor settlement. The request identity is untouched, so ADR-082's rule that identity-absent waits stay identity-absent holds. `conversations.state` is an earned blob, read and written whole.

## Consequences

- **Positive:** Pending, answered and dismissed are facts rather than guesses, independent of who answered and of tool-use identity reuse. A settled question cannot be left awaiting.
- **Negative:** An accepted ask the backfill cannot resolve renders as closed with no reply.
- **Negative:** Between an optimistic local settle and the arrival of the settling message, the ask briefly renders as closed.
- **Neutral:** Coordinator questions keep their own table and are outside this relation. The native Swift client ignores both added fields.

## References

- REQ-AUQ-014 (`specs/ask-user-question/requirements.md`), `UserAnswersQuestion` and `UserDismissesQuestion` (`specs/bedrock/bedrock.allium`)
- `SettleQuestion`, `WorkflowRepository::settle_question_atomically`
- `crates/phoenix-db/src/question_resolutions.rs`; migration 194 in `crates/phoenix-db/src/migrations/question_resolutions.rs`
- `EnrichedMessage.question_resolution` in `crates/phoenix-ide/src/api/wire.rs`
