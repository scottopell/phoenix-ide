Proposal, needs the user's decision: let a read request say how far the client has read.

Today `POST /api/product-conversations/{id}/read` takes only `kind`, and
`mark_product_conversation_read` sets `read_through_message_id` to the newest row's
latest message when it arrives. A client that is behind marks unseen output read. The
iOS client works around it with a list request before each advance (ADR-317), which
still leaves a round trip. The web client sends the same request and has the same
window.

Sketch:
- Add an optional `through_message_id` to `MarkProductConversationReadRequest`. Absent
  keeps today's meaning, so older clients are unaffected.
- When present, the server resolves the message to its row and refuses one that is not
  in this product conversation. It advances to the earlier of that message and the
  newest, and never moves the cursor back: an earlier row's message orders before every
  message of a later row, so the comparison is (row position in the chain, sequence).
- `acknowledged` with a bound clears the explicit mark, as today. A mark made after the
  opening is a separate race that the bound does not solve.
- Identity: accept a transcript row in place of the product conversation, or leave
  clients to take it from the list. Without the first, a client still needs the list
  once, but not before every advance.
- Clients send the last message they have drawn, then iOS drops the list fetch, the
  Ember head request and the stream checks, and web drops its window.

Cost (estimate, not measured): no migration, since the cursor already stores a message.
One query change in `product_conversation_read_state.rs` with tests for an earlier row,
a foreign message, a deleted message, no cursor and a cursor ahead; the request type,
codegen and API docs; REQ-CONV-027 and an ADR; a small change on web and on iOS. About
a day, most of it the ordering rule and its tests.
Deleting a message that a client names needs a decision: refuse or advance to nothing.
