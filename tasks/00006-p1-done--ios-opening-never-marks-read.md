Opening a conversation in the iOS app never marks it read, so its unread dot stays
(REQ-IOS-023). Mark read from the list works.

Cause: `ConversationView.advanceRead` returns unless
`session.conversation?.product_conversation_id` is set. The server removes that field
from every conversation payload (`PresentationConversation`, held by
`enriched_conversation_omits_internal_product_identity`), and the session takes its
conversation from the init event, so the guard never passes. Observing new messages
fails the same way. Found by reading; not reproduced on a device.

Likely fix: take the identity from the list store
(`aggregateId(forTranscriptRowId:)`), which the list response supplies, and advance
when that mapping arrives as well as on open. Ember is not an ordinary list row:
check that the coordinator entry's identity is used for it.

Done when a test drives a server-shaped init event (no identity) plus a list response
and sees one `acknowledged` request on open and `observed` for a later message,
including when the list arrives after the conversation opened, and for Ember.
