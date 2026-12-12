# iOS: companion polish (audit Phase 3)

Starts after message annotations. Each item lands with a fixture capture, and a contract test where logic exists. The patch tool renderer is first and belongs to 04007.

- Composer grows beyond six lines for a review message.
- A failed image shows its placeholder without a black box.
- Large empty band under the Ember entry.
- List search, and a view of archived conversations.
- Recent-directories list and a dictation-friendly first message in New Conversation.
- Per-answer notes on questions.
- Withdrawing a queued steering message. Needs a check of what the server offers; report before any API change.

## Resolution (2026-12-12)

Each item, by pull request:

- Composer grows beyond six lines: #1522 (up to two fifths of the screen, leaving the
  transcript at least 120 pt), with the other-drafts block one row while the keyboard
  is up in #1530.
- A failed image without a black box: checked, no change. Every place a failed image is
  drawn (image result card, user-message strip, tool-result strip, composer chip) shows
  the "image failed to decode" placeholder on the screen's background, in light and dark.
- Large empty band under the Ember entry: #1524 (the cache-age note is drawn above the
  list, not as an empty row).
- List search and a view of archived conversations: #1524.
- Recent directories in New: #1523 (the server's recent-directory suggestions, as the
  web's picker). Dictation-friendly first message: checked, no change; the field is a
  system text field with autocorrect and capitalization on, so the keyboard's
  dictation works there.
- Per-answer notes on questions: #1525, and the chosen option's preview with its answer
  in #1528.
- Withdrawing a queued steering message: #1527 (no server work; the existing
  steering-queue DELETE and its live cancellation event).
