# Conversation pane WS6: annotations beside their passages

Annotations are a core feedback journey. Pending annotation cards currently stack above the composer, eating vertical space and detaching the note from its source passage. Note creation (select, annotate) is unchanged.

## Behavior
- Desktop-wide (>=1280px): margin cards aligned to the quoted passage, stacked to avoid overlap.
- Desktop-narrow (1025-1279px): icon markers in a gutter; click opens the card as a popover.
- Mobile: annotated passages highlighted with a count marker; composer chip "N notes attached" opens a bottom sheet listing notes with jump-to-passage and remove.
- All tiers: composer shows only the chip, removable.

## Where
- `ui/src/components/DraftAnnotationCards.tsx` (chip + sheet on compact, margin layer on desktop), `useAnnotationHighlights.ts`, `AnnotationSourceMarkers.tsx`, InputArea annotationCards slot.

## Risk
Transcript is virtualized: unrendered passages have no position. Margin aligns only to rendered rows; notes on unrendered rows show "N notes above/below" markers that jump via the virtualizer positioning command.

## Depends on
WS4 margin slot for desktop. Mobile chip + sheet can ship first.

Plan: https://claude.ai/artifact/YQKAGZzRCgeWgFRUpTaKZD (private). Audit: https://claude.ai/artifact/15ZfvdhqPTrJ9ko3KshkTB. Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
