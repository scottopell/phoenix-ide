# ADR-305: Compact annotations use a chip and sheet

- **Status:** Accepted; closing the sheet when the viewport crosses 1024px superseded by ADR-311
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

Focus follows the note being worked on: Done and Escape return to its row, and deletion moves to an adjacent row. The chip receives focus when the sheet closes, or when the annotation being edited leaves the draft while others remain. The composer receives focus when no notes remain, after the sheet is dismissed. A jump closes the open modal only when the passage is found.

The sheet is bottom-anchored and sized by its content, so dropping a row would slide another row's Remove under the pointer, and a repeated tap would delete a note the user never read. Two alternatives were rejected. Ignoring clicks with `event.detail > 1` misses slow double taps. Ignoring clicks for an interval only guesses how slow a tap can be. Instead, rows hold their place until the sheet closes, and a departed row leaves an inert placeholder. For the same reason the sheet stays open when its last note goes: closing would expose the composer's Send control at the same point. Replacing the sheet and the editor with each other cannot hold positions, so there a destructive control ignores activations within 24px of the tap that caused the replacement. That guard is positional, and lasts until a pointer press elsewhere or a key press; ignoring only one activation would let a third tap through.

Grouped markers list every number vertically in the gutter instead of showing the first number and "+". With no strips on screen, the marker is the only visible identity of a note. Neighbouring groups shift vertically rather than overlap, so a marker can sit a few lines from its passage when notes are dense.

When visible numbers do not fit the transcript height at 18px each, they tighten to as little as 10px. Beyond that the lowest ones are clipped rather than covering the header or composer.

In-flight rows open the editor read-only, as ADR-255 permits. Their remove control uses `aria-disabled` rather than `disabled`, so a row that becomes locked does not drop keyboard focus.

The editor belongs to both tiers and stays mounted when the viewport crosses the boundary, so typing cannot continue into the composer.

For the compact layout only, this supersedes ADR-255's strip stack and its rules for where focus goes after dismissal and deletion. ADR-255 continues to govern wider layouts. Its modal editing, autosave, numbering, in-flight inspection and source-navigation decisions still apply on both tiers, as do ADR-254's draft ownership and submission-batch decisions that it carries forward.

## Consequences

- **Positive:** Composer height no longer grows with the number of notes. Every number in a group is visible beside its passage.
- **Negative:** Opening a note takes one extra tap. Removing the last note in the sheet leaves an empty sheet to dismiss. A deliberate first tap on Delete or Remove at the point that just swapped dialogs is ignored until the user presses elsewhere or uses the keyboard. Crossing the boundary closes an open sheet.
- **Neutral:** Desktop presentation is unchanged; the editor staying open across the boundary is shared by both tiers. No backend, persistence or message-delivery change.

## References

- [ADR-255](255_compact-annotation-stack-with-modal-editing.md)
- [Prose feedback requirements](../prose-feedback/requirements.md)
- `DraftAnnotationCards`, `AnnotationSourceMarkers`, `SelectionDialog`
