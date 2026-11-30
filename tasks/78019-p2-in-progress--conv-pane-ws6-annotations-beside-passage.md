# Conversation pane WS6: annotations beside their passages

Annotations are a core feedback journey. Pending annotation cards currently stack above the composer, eating vertical space and detaching the note from its source passage. Note creation (select, annotate) is unchanged.

## Spec conflict (must resolve in this task)
`specs/prose-feedback/requirements.md` REQ-PF-019 requires pending annotations as a compact overlapping stack above the composer (even for one annotation), 44px selectable strips, focus return to a strip, a hidden-above/below indicator, and desktop alignment with the reading column. Each phase rewrites only the tier it ships. 6a: rewrite REQ-PF-019 to be tier-dependent: compact layout (<=1024px, `useIsCompactLayout`) presents pending annotations as a composer chip plus sheet; desktop (>1024px) keeps the existing overlapping stack aligned with the reading column, unchanged. Record 6a in ADR-305, superseding ADR-255 (`specs/adrs/255_compact-annotation-stack-with-modal-editing.md`) for the compact layout only and leaving ADR-255 governing desktop. 6b rewrites the desktop clauses and supersedes ADR-255's desktop presentation in its own ADR. Update `specs/prose-feedback/executive.md` per phase. Keep the accessibility properties (44px targets, focus return, hidden-above/below indicator) in the new design, plus stable per-annotation numbers, source-to-number pairing and removing an annotation together with its highlight (the mobile marker must keep per-note numbers, not just a count). Map REQ-PF-019's edit/delete flow (selecting a note opens a modal with an editable comment; delete returns focus to an adjacent note or the composer) onto each tier.

## Behavior
- Desktop-wide (>=1280px): margin cards aligned to the quoted passage, stacked to avoid overlap.
- Desktop-narrow (1025-1279px): icon markers in a gutter; click opens the card as a popover.
- Compact (<=1024px, 6a): annotated passages keep the existing highlight and `AnnotationSourceMarkers` number markers (stable per-note numbers; a grouped marker exposes all its numbers, not only the first plus '+'); composer chip "N notes attached" opens a bottom sheet listing notes with jump-to-passage and remove.
- Compact flow: the sheet is a `SelectionDialog` (already a bottom sheet at <=1024px) listing notes in creation order with number, source excerpt and comment preview, rows >=44px, and above/below hidden counts when the list scrolls. Selecting a row replaces the sheet with the existing `AnnotationEditor` (one modal at a time); Done/Escape returns to the sheet with focus on that row. Delete (in the editor or the row's remove control) focuses the adjacent row, or the chip, or `#message-input` when no annotations remain. Jump-to-passage closes the sheet only when `draft.returnToSource` finds the passage, otherwise shows the existing unavailable notice. In-flight rows (`submission !== null`) show 'Sending…' with edit and remove disabled.
- Compact (6a): composer shows only the chip "N notes attached" in place of the stack; the chip opens the sheet and has no bulk-remove action. Desktop: unchanged in 6a (existing stack); 6b replaces the stack with the chip once margin cards exist.
- 6b note: when the viewport is >1024px but the pane is too narrow for WS4's margin, use the compact chip and sheet.

## Where
- `ui/src/components/DraftAnnotationCards.tsx` (chip + sheet on compact, margin layer on desktop), `useAnnotationHighlights.ts`, `AnnotationSourceMarkers.tsx`, InputArea annotationCards slot.

## Risk
Transcript is virtualized: unrendered passages have no position. Margin aligns only to rendered rows; notes on unrendered rows show "N notes above/below" markers that jump via the virtualizer positioning command.

## Depends on
WS4 margin slot for desktop (6b). Compact chip + sheet (6a) ships first.

## Sequencing (Wave 2)
ADR numbers are pre-assigned to avoid collisions: ADR-303 is taken (compact system-input summary); WS4 (78017) uses ADR-304, WS6a (78019) ADR-305, WS5 (78018) ADR-306. Each worker adds only its own row to `specs/adrs/README.md` and rebases on conflict.
Merge order on shared files: WS4 lands first. WS5's `conversationChapters.ts` / `ConversationNav.tsx` / REQ-CONV-023 edits and WS7's `ProductConversationPage.tsx` edits rebase onto WS4. `StateBar` stays full pane width, outside WS4's rail/column/margin grid.

## 6a Done when
`DraftAnnotationCards.test.tsx` covers chip count, sheet open, row→editor→Done focus return, delete focus fallback (row/chip/composer), jump-to-passage close-on-found, and in-flight lock under a compact `matchMedia`; existing desktop stack tests pass unchanged. Extend `ui/scripts/capture-annotations.mjs` `layouts` with 1024x768 (compact) and keep 1440x900 as the desktop no-change check; update `docs/qa/annotations.md` counts; compare 390x844 before/after in light and dark.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
