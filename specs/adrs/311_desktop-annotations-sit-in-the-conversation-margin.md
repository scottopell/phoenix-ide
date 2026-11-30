# ADR-311: Desktop annotations sit in the conversation margin

- **Status:** Accepted
- **Date:** 2026-11-30
- **Affects:** REQ-PF-019, REQ-CONV-014, REQ-CONV-023

## Context

ADR-305 replaced the pending-annotation strip stack with a chip and sheet on the compact layout and left the stack on wider layouts. ADR-304 then reserved a right margin inside the transcript's scroll content. The stack still separates each note from its passage and costs composer height, while the margin is empty. At ADR-304's 1140px threshold the empty margin also narrows the reading column from 800px to 680px.

The transcript is virtualized, so a passage in an unmounted row has no position. An unmounted row, unloaded history and changed text look the same to passage resolution, and an aggregate conversation joins several transcripts, so sequence numbers cannot tell whether such a note is above or below the viewport.

## Options considered

1. **Keep ADR-255's stack on desktop.** No new surface, but the margin stays empty and notes stay detached from passages.
2. **Show the margin only while notes exist.** Never reserves unused space, but adding the first note or sending the last one rewraps every row under the reader.
3. **Margin cards at ADR-304's 1140px threshold.** More layouts show cards, but crossing the threshold narrows the reading column by 120px.
4. **Margin cards from a 1260px pane, gutter markers below it, and a chip everywhere.** The reading column is 800px on both sides of the threshold, so no row rewraps. Panes of 1140 to 1259px show markers instead of cards.

For notes without a position: floating "N above" and "N below" markers, or an out-of-view count on the chip. Markers with a direction need transcript plumbing that does not exist and add chrome.

## Decision

Option 4, chosen by the user. `WIDE_MIN_COLUMN` is 840px: the 800px reading maximum, 24px of pane padding and two 8px scrollbar gutters. The margin does not depend on whether notes exist.

The presentation comes only from `useConversationMarginSlot()`, capped by `useIsCompactLayout()`: cards, gutter markers with a popover, or the chip and sheet alone. The chip is always present while notes exist. On desktop it also counts notes that are out of view, without a direction; the sheet lists them and can jump to them.

Items are direct children of the slot, positioned relative to it, so native scrolling moves them with their passages and an empty stretch of margin receives no pointer input. Layout pushes items down and then clamps them up from the slot's bottom. Items that do not fit are omitted and counted as out of view, and the slot clips vertically, so items never lengthen the scroll range that the virtualizer models.

A press that begins on a margin item is its own press kind. Classifying it as a transcript press would make the item transparent to the pointer and lose its own click; leaving items opaque during a transcript press would end a selection outside its message and make it impossible to annotate.

A marker's 44px target is wider than the 36px gutter. It reaches 8px to the left, over the message row's own inner padding, and the slot is that much wider. Reaching right is impossible: the scroller has no right padding, so an overhang there adds horizontal scroll. A context boundary has no inner padding, so it stays above the reach and a marker beside it keeps only the gutter's width.

The popover is a portal to the body, because the transcript scroller's layout containment would clip and misplace it. It is not modal and follows its marker while the transcript scrolls or streams. `topmostEscape` is a stack, so a rail card opened over the popover returns Escape to it. A surface with its own Escape handling that opens above the popover, such as the command palette or composer autocomplete, does not claim there: the popover closes when focus moves into another surface's control, yields Escape while a focus scope opened after it is active, and returns focus to its marker only when it, the marker or nothing holds focus.

Cards print the number and the comment, with the quotation only in the accessible description: it stands beside the card. Gutter markers replace the left number markers, which would repeat them. Beside cards the left markers stay, because stacking can move a card away from its passage.

The editor records which surface opened it, and focus returns there when that item still exists. Portalled items are outside the annotation section, so focus is tracked by annotation rather than by DOM containment.

This supersedes the remainder of ADR-255's strip stack and strip focus destinations, ADR-304's 1140px threshold and its empty-margin consequence, and ADR-305's rule that crossing 1024px closes the sheet. ADR-255's modal editing, autosave, numbering, in-flight inspection and source-navigation decisions still apply.

## Consequences

- **Positive:** Notes stand beside their passages without reducing composer or reading-column space. Crossing 1260px rewraps nothing.
- **Negative:** Panes of 1140 to 1259px, such as a 1440px window with a 280px sidebar, show markers and a popover instead of cards. Dense notes move cards away from their passages. A chain of stacked cards longer than the 600px overscan can shift as rows mount. A note whose row is not mounted has no card and is reached through the sheet.
- **Negative:** While the popover is open, the first Escape dismisses it instead of reaching the app.
- **Neutral:** The connected composer owns the cards, so when it unmounts, such as while a question replaces it, cards and markers disappear with it, as the stack did. No persistence, wire or message-delivery change.

## References

- [ADR-255](255_compact-annotation-stack-with-modal-editing.md), [ADR-304](304_three-slot-desktop-conversation-layout.md), [ADR-305](305_compact-annotations-use-a-chip-and-sheet.md)
- [Prose feedback requirements](../prose-feedback/requirements.md), [Conversation UI requirements](../conversation-ui/requirements.md)
- `DraftAnnotationCards`, `AnnotationMarginItems`, `layOutMarginItems`, `useConversationMarginSlot`, `usePanePress`, `claimTopmostEscape`
