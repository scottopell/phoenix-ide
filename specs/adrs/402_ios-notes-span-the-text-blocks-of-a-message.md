# ADR-402: iOS Notes Span the Text Blocks of a Message

- **Status:** Accepted
- **Date:** 2026-12-26
- **Affects:** REQ-IOS-010, REQ-IOS-025; `IosDraft`; extends ADR-309

## Context

ADR-309 anchors a note to one text block, because each block is drawn by its own
text view and the system's selection handles cannot leave a text view. The user
wants to select a heading, the paragraph under it and the first items of a list,
and write one note on them, as the web client allows anywhere within an assistant
message. On the phone that takes one note for each block.

A table already draws its cells in one view that gives the system the text of all
of them (`MarkdownTableCanvasView`). With its limit of one cell lifted, the
system's own handles moved across cells in the simulator.

## Options considered

1. **Extend a note by buttons in the dock.** Small, but takes whole blocks only,
   and leaves copying and the handles as they are.
2. **Draw a message's prose in one text view.** Native selection for free, but
   quotes, disclosures, wide code and tables would have to be drawn as text
   attachments, and every settled layout, height and accessibility rule rebuilt.
3. **One selection over the views that draw a message's blocks.** The blocks are
   drawn as they are; a selection made over them maps points to a block and an
   offset, as the table's does for its cells.

## Decision

Choose option 3.

An anchor has a start and an end, each a block and a UTF-16 offset in its rendered
text, and the exact quotation. The quotation is still the authority for what is
sent, and the message format is unchanged. A draft saved with no end block ends in
the block it starts in.

A quotation across blocks separates them as they read: a blank line between
blocks, a line between a list's items and between a table's rows, and a tab for
each column between a table's cells. Markers are not quoted, as they are not text.
Text in a closed disclosure is left out, because the user does not see it; text
that is drawn only in part is quoted whole when the selection runs over it. Both
match what the web client's selection yields.

A passage is highlighted in every block it covers, and its number is drawn once,
after the last of its text that can be seen. When any of its text no longer matches, none of it is highlighted. A
jump goes to its beginning.

A selection stays within one agent message and does not cross a tool call, as on
the web.

The selection is a view laid over a message only while something is selected in it.
The transcript's own gestures make and extend it, and the system draws its
highlight, handles and menu. It takes touches on the handles alone, so scrolling,
links and controls under it are untouched. The text views take no touches in the
transcript, which opens their links and shows their menus: a text view that does not
select still has link gestures of its own, and they select the link. With VoiceOver running each block's text
view selects by itself, because VoiceOver has its own way of selecting in one.

## Consequences

- **Positive:** One note can cover what a reader reacts to, and copying does too.
- **Negative:** Selection in the transcript is the client's own code over the
  system's text interaction, rather than a text view's.
- **Neutral:** No server, wire or database change. The draft
  store's version is raised, because an end offset may now be in another block: an
  older build leaves a newer draft file alone, as REQ-IOS-014 has it, and drafts of
  the version before are read.

## References

- [ADR-309](309_ios-feedback-starts-from-durable-transcript-annotations.md)
- `specs/ios_client/requirements.md`, REQ-IOS-025
