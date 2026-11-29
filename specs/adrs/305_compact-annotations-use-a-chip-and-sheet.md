# ADR-305: Compact annotations use a chip and sheet

- **Status:** Accepted
- **Date:** 2026-11-29
- **Affects:** REQ-PF-019

## Context

ADR-255 keeps pending annotations in an overlapping strip stack above the composer at every width. Composer heights in the 390x844 design captures range from 153px with one annotation to 285px with eight, about a third of the screen. The stack also separates each note from the passage it describes. Annotation is a core journey on phones and tablets, where transcript height is scarce.

ADR-255 rejected a count badge because it hides each annotation's identity and adds a selection step. Numbered source markers beside the passages, introduced with the stack, now carry identity in the transcript.

## Options considered

1. **Keep the stack on the compact layout.** Every note stays one tap away, at the height above.
2. **Replace it with a count chip that opens a sheet.** The idle cost is constant. Reaching a note takes one more tap.
3. **Replace it with markers only**, with no composer control. This costs no height, but a note on an unrendered or unavailable passage becomes unreachable.

## Decision

Option 2 at widths up to 1024px, the existing compact-layout boundary. The composer shows only "N notes attached", and that chip opens the shared `SelectionDialog`, which is a bottom sheet at this width. Rows list notes in creation order with number, excerpt and comment, plus jump and remove controls. Selecting a row replaces the sheet with the existing annotation editor, so two modals never stack. The chip has no bulk removal.

Focus follows the note being worked on: Done and Escape return to its row, deletion moves to an adjacent row, and the composer receives focus when no notes remain. The chip receives focus when the sheet closes, or when the annotation being edited leaves the draft while others remain. A jump closes the open modal only when the passage is found.

Grouped markers list every number vertically in the gutter instead of showing the first number and "+". With no strips on screen, the marker is the only visible identity of a note. Neighbouring groups shift vertically rather than overlap, so a marker can sit a few lines from its passage when notes are dense.

In-flight rows use `aria-disabled` rather than `disabled`, so a row that becomes locked does not drop keyboard focus. They cannot open the editor; jump stays available.

This supersedes ADR-255's presentation for the compact layout only. ADR-255 continues to govern wider layouts, and its draft ownership, autosave, numbering and submission-batch decisions still apply everywhere.

## Consequences

- **Positive:** Composer height no longer grows with the number of notes. Every number in a group is visible beside its passage.
- **Negative:** Opening a note takes one extra tap. An in-flight note's full quotation cannot be inspected on the compact layout. Crossing the 1024px boundary closes an open sheet or editor; edits are already saved.
- **Neutral:** Desktop presentation is unchanged. No backend, persistence or message-delivery change.

## References

- [ADR-255](255_compact-annotation-stack-with-modal-editing.md)
- [Prose feedback requirements](../prose-feedback/requirements.md)
- `DraftAnnotationCards`, `AnnotationSourceMarkers`, `SelectionDialog`
