# Conversation pane WS4: desktop three-slot layout and left navigation rail

On desktop the conversation is stacked vertically (chip strip, transcript, composer zone, status bar) while wide-monitor side space sits empty. Navigation by the user's own messages is a frequent journey and the top chips are too narrow to recognise a prompt (visual truncation from the pill CSS; `LABEL_MAX_CHARS` is 40).

## Behavior
- Desktop (>1024px): grid with left rail, center column, right margin slot (margin used by WS6). Top strip removed on desktop.
- Rail renders the same chapters, scroll-spy index and virtualizer jump command as today's strip. User prompts primary; key replies (prose chapters) and agent asks (WS5) indented and muted. Current chapter highlighted and kept in view; rail scrolls independently.
- Desktop-narrow (1025-1279px): one-line labels. Desktop-wide: two-line labels.
- Message content keeps the REQ-CONV-014 reading maximum (~800px is a cap, not a guarantee), and code/tables keep scrolling horizontally inside their block; the wider layout comes from rail and margin, not a wider column. REQ-CONV-014 also centers the constrained content in available space; with uneven rail/margin widths, decide (and rewrite if needed) whether centering is relative to the pane or the remaining column. The legacy `specs/conversation-ui/design.md` also describes the top-slot strip; update or mark it when the spec changes. Tiers are viewport widths, but the conversation sidebar (REQ-CONV-016) and file explorer also take space: choose rail/margin visibility from the conversation pane's own width (container query or measured width), not the viewport alone.
- Mobile: unchanged. Rail and strip share `ConversationNav`'s item model so labels and filters cannot drift.

## Where
- `ui/src/components/ConversationNavStack.tsx` (rail vs strip by tier), new `ConversationRail.tsx` + colocated CSS, `ConversationPage.tsx` layout, `truncateLabel` limit per surface.
- Telemetry: `specs/conversation-view-telemetry/requirements.md` REQ-CVT-002 requires a visible actionable breadcrumb for `ready`, probed in `ui/src/hooks/conversationViewLifecycle.ts` `inspect()` via `#conversation-nav-trail`, `.conversation-nav-item` and `.conversation-nav-item[role="button"]` (id set in `ConversationNav.tsx`). The rail must satisfy that probe contract (or REQ-CVT-002 and the probe are rewritten together), including when the pane is too narrow to show the rail. Fallback when viewport > 1024px but the pane is too narrow for the rail: render the existing top strip (REQ-CONV-023 persistent navigation).
- Rail styling covers all chapter kinds, including context boundaries (REQ-CONV-023/026).
- Spec: REQ-CONV-023 "top horizontal slot" becomes tier-dependent; REQ-CONV-007 text and rationale also hard-code "whole-conversation navigation in the top strip" and need the same change. New ADR for the three-slot desktop layout. Update `specs/conversation-ui/executive.md`.

## Done when
Existing nav positioning tests pass against the rail; captures at 1100 and 1600px.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
