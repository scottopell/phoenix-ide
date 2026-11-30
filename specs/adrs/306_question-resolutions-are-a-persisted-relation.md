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

Option 3. `question_resolutions` holds one row per settled ask: asking message, conversation, tool-use identity, outcome (`answered` or `dismissed`) and settling message. The asking message identity travels through `AwaitingUserResponse` and both settling effects, so the row commits in the transaction that inserts the answer or the marker.

The asking message is the primary key. If a crash separates that transaction from the state write, the conversation is still awaiting and accepts another reply, which replaces the row. A refusal there would make the question unanswerable.

The wire carries the resolution on the settling message. Aggregate history is loaded contiguously backwards from the tail, so a client that holds the ask also holds the message that settled it. Shared transcripts carry it too: they already show the question and the answer.

Migration 194 backfills by position. An accepted ask is the sole tool call of its message, and its tool result is not an error. Because messages are refused while a question waits, the first user input or dismissal marker after the tool round settled it. Machine-generated and meta inputs, another agent message, or the end of the transcript leave it unresolved. Asks rejected by validation get no row.

Questions waiting during the upgrade are also given their asking message. `conversations.state` is an earned blob that is read and written whole, and the migration does the same. It leaves the request identity untouched, so ADR-082's rule that identity-absent waits stay identity-absent holds. The new state field stays optional, because a wait whose asking message is missing must still load and be answerable.

## Consequences

- **Positive:** Pending, answered and dismissed are facts rather than guesses, independent of who answered and of tool-use identity reuse.
- **Negative:** Declines that predate explicit dismissal were persisted as ordinary user inputs, so the positional backfill records them as answered. An accepted ask the backfill cannot resolve renders as closed with no reply.
- **Negative:** Between an optimistic local settle and the arrival of the settling message, the ask briefly renders as closed.
- **Neutral:** Coordinator questions keep their own table and are outside this relation. The native Swift client ignores both added fields.

## References

- REQ-AUQ-014 (`specs/ask-user-question/requirements.md`), `UserAnswersQuestion` and `UserDismissesQuestion` (`specs/bedrock/bedrock.allium`)
- `crates/phoenix-db/src/question_resolutions.rs`; migration 194 in `crates/phoenix-db/src/migrations/question_resolutions.rs`
- `EnrichedMessage.question_resolution` in `crates/phoenix-ide/src/api/wire.rs`
