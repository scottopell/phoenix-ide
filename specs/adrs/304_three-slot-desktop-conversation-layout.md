# ADR-304: Three-slot desktop conversation layout

- **Status:** Accepted; 1140px threshold and empty-margin consequence superseded by ADR-311; composer alignment superseded by ADR-349
- **Date:** 2026-11-29
- **Affects:** REQ-PF-019, REQ-CONV-007, REQ-CONV-014, REQ-CONV-023, REQ-CVT-002

## Context

The conversation is one vertical stack: chapter strip, transcript, composer, StateBar. Message content is capped at about 800px, so a wide monitor leaves empty space on both sides. Users often navigate by their own prompts, but a strip pill is too narrow to recognize one. Pending annotations also need a place beside the passage they refer to.

Viewport width does not tell how wide the conversation is. The conversation sidebar, the file explorer and the split-pane viewer all take space from the same viewport. Readiness telemetry looks for one `#conversation-nav-trail` with a visible actionable chapter, and it inspects at most 64 candidates.

## Options considered

1. **Widen the message column.** Uses the space with no new surface, but gives up the reading maximum and does nothing for navigation.
2. **Keep the strip and add a rail.** The two surfaces duplicate one answer and the trail id is no longer unique.
3. **Mount both surfaces and choose with CSS media or container queries.** Needs no measurement, but hidden duplicates break the unique-trail contract and add duplicate focus stops.
4. **Choose one mounted surface from viewport tier alone.** Simple, but a split-pane viewer on a wide viewport would squeeze the message column.
5. **Choose one mounted surface from the measured pane width, capped by viewport tier.** Handles every neighbor without knowing about it. It costs a ResizeObserver and a first render before the measurement exists.

For the right margin: a column beside the scroller, or a column inside the scroll content. A column beside it must copy scroll offsets on every frame to stay aligned with rows.

For centering: relative to the whole pane, or to the column left between the rail and margin. Pane centering is stable across tiers, but with unequal side slots the text would sit off-center or collide with the rail.

For a turn with many replies: list every prose chapter; list only prompts; or list the prompt, a count of earlier replies that expands, and the latest reply.

For the composer and StateBar: inside the three columns or across the full pane.

## Decision

Option 5. `resolveConversationPaneLayout` is a pure function of viewport tier and measured pane width. Its result is a sum type in which a margin cannot exist without a rail:

- **Strip:** compact viewport (<=1024px), unmeasured pane, or a pane narrower than 756px. No margin.
- **Desktop-narrow:** 150px rail and a 36px icon gutter.
- **Desktop-wide:** viewport of at least 1280px and a pane of at least 1140px. 180px rail and a 240px card margin. A wide viewport with a smaller pane uses the narrow arrangement.

The 756px and 1140px thresholds are fixed. Column minimums derive from them: 570px (756 - 150 - 36) and 720px (1140 - 180 - 240). Each includes 24px of pane padding and two symmetric scrollbar gutters, so with the app's 8px scrollbar message content is at least 530px and 680px wide. Because the thresholds do not follow the rail's width, a narrower rail only ever widens the reading column.

Strip and rail render the same item model. Chapters carry untruncated text. The item model bounds it, removes Markdown syntax from assistant prose once per chapter, and each surface truncates the result. Prompts are never parsed: the transcript shows them as typed, and parsing would drop typed characters such as the underscores in `__init__.py`. The rail leaves the origin to the hover card and the accessible name, so one line shows as much of the prompt as it can.

The layout itself has two columns, rail and transcript. The margin is not a layout track: it is an absolutely positioned, zero-flow layer inside the virtual transcript's scroll content, whose explicit height is the virtualizer's total extent. An in-flow child there would corrupt those extents. A horizontal inset on the content reserves its width. `ConversationMarginSlotProvider` wraps the page, so the composer subtree can reach the slot as well as the transcript. `useConversationMarginSlot()` yields `{ kind: 'gutter' | 'cards', element }`, or `null` when consumers must use their compact presentation.

Message content is centered in the remaining column. The rail and margin widths are published on the page as `--conversation-inset-start` and `--conversation-inset-end`, and the composer (with the pending annotations inside it) and the jump-to-newest control apply them, so annotations stay aligned with the reading column (REQ-PF-019). A symmetric scrollbar gutter keeps that alignment on platforms with classic scrollbars. StateBar keeps the full pane width: its presentation must not depend on the rail.

The transcript's hit area runs under the rail, so a selection dragged or released there is the start of its own line and can still be annotated. Beside the rail, browsers resolve such a point to the start of the mounted rows, and no styling of the rail alone changes that. The scroller therefore spans the pane and reserves the rail's width as padding, the rail lies above it, and the rail is transparent to the pointer while a press that began in the transcript lasts. `usePanePress` ends that press on every sign of release, including the first move with no button held. Code that hit-tests the transcript starts from its content, not from the scroller's edge.

The pane is measured before first paint and then observed. The measured box contains both surfaces, so its width does not depend on the choice.

The readiness probe inspects the active chapter, then the row after an active count row, before its bounded scan. Both surfaces keep that chapter in view, so a long rail scrolled to its end is ready although its first 64 items are not visible.

The user chose the third form for replies, in the rail only. `buildRailRows` is a pure projection over the final ordered item model: it folds, and it neither reorders nor drops. A group is a run of prose ended by any other chapter or by an operator input, including one that yields no chapter (`followsUnlistedInput`). Expansion is a set of prose message ids kept in `ConversationNavStack`, because the rail unmounts on a swap; message ids survive append, prepend and re-indexing, which row positions do not. The count row is a disclosure, not a chapter, so it lacks the `conversation-nav-item` class. When it stands for a folded current chapter, the readiness probe accepts the reply row immediately after it, and reveal keeps both in view. The row is called the latest reply: the rail cannot know that a turn is finished, and live status belongs to the StateBar (REQ-CONV-007).

For the rail's appearance, three forms were considered. A bordered column with filled and barred rows reads as yet another pane beside the sidebar and file explorer. A tick or line rail disappears but shows no text, so a prompt cannot be recognized without hovering. The user chose faint text without chrome: one quiet line per row, the current row in accent text alone, and a supplementary card on hover or keyboard focus for the text a line cannot hold. Rows are not dimmed by opacity, because the readiness probe rejects `opacity: 0` and contrast must hold. The rail's two text colors are registered custom properties, so raising them eases while the current row's color changes at once. Only keyboard-visible focus raises the rail, because a row that was clicked keeps focus and would leave it raised. The card's Escape is taken by a listener registered at module load, because window capture listeners run in registration order and cannot stop earlier ones. Only rail scrolling dismisses the card: transcript scrolling would dismiss it continuously while a reply streams.

## Consequences

- **Positive:** Prompts are recognizable, spare width is used, and opening a viewer or sidebar falls back predictably. Margin content scrolls natively with its passage. Compact layouts are unchanged.
- **Negative:** Opening a pane can swap the navigation surface, which loses focus held by a navigation item and reflows rows. The card column is reserved while it is empty. A rail with many chapters adds many tab stops before the transcript, as the strip already does. An operator who scrolls the rail away from the current chapter before readiness can delay the ready mark when the first 64 items are also out of view.
- **Negative:** Replies and count rows use `--text-muted` at rest, which is 4.12:1 in the dark theme and 3.04:1 in the light theme; hovering or keyboard focus raises them. The count row has no caret, so sighted users see its state only from the rows below it. While the card is open, the first Escape dismisses it instead of reaching the app. Crossing 1140px still narrows the reading column, from the 800px cap to 680px, for a card margin that is empty.
- **Negative:** Where the pane touches the window's left edge, a drag released past that edge is not over the rail: browsers then extend the selection to the start of the mounted rows, and it cannot be annotated. A release anywhere on the rail is unaffected.
- **Negative:** A folded chapter needs one more activation to reach, and a reply to a tracking update or reminder can hide the answer before it.
- **Neutral:** A pane that is hidden keeps its last measured width. A conversation with no chapters keeps an empty rail column, so its first chapter does not shift the transcript.

## References

- `resolveConversationPaneLayout`, `usePaneWidth`, `ConversationNavStack`, `ConversationRail`, `buildRailRows`, `useConversationNavItems`
- `ConversationMarginSlotProvider`, `useConversationMarginSlot`, `VirtualTranscript`, `usePanePress`
- `ViewJourneyLifecycle::inspect`
- `specs/conversation-ui/requirements.md`, `specs/conversation-view-telemetry/requirements.md`
