# ADR-349: The composer spans the conversation pane

- **Status:** Accepted; partially supersedes ADR-304
- **Date:** 2026-12-01
- **Affects:** REQ-CONV-014

## Context

ADR-304 put a navigation rail to the left of the transcript and a margin to its right on desktop. It applied the rail and margin widths to the composer as horizontal padding, so the message input lined up with the reading column. Under the rail that padding is an empty strip beside the input at the bottom of the pane: the rail ends above the composer row, yet the input still gives up the rail's width (150px or 180px) and the margin's (36px or 240px). The user asked for the input to reach the pane's left edge and for the rail to take no room from it.

## Options considered

1. **Keep the composer on the reading column** (ADR-304). The input's center matches the text above it; the input loses the rail's and margin's widths, and the strip under the rail stays empty.
2. **Span the pane with no width cap.** The input starts at the pane's left edge under the rail and ends at its right edge under the margin, as it did before the rail existed. On a very wide pane the input is much wider than the 800px reading column.
3. **Span the pane up to a cap.** Bounds the input's width, but a cap must anchor to one side: centered, it reopens a gap under the rail; left-anchored, it leaves a gap at the right edge that the margin no longer explains.

## Decision

Option 2. The composer row spans the conversation pane at every desktop tier, with the same 12px padding it has without a rail. The rail and the margin end above the composer row and reserve no width there. This is the composer's width before the rail was introduced, and the only form with no empty strip beside the input.

The composer's pending-annotation chip and the jump-to-newest control stay on the reading column: they refer to transcript content, and REQ-PF-019 places annotation UI with the passage column. The chip's container applies the rail and margin widths as its own padding inside the full-width composer. The autocomplete popover starts at the input's left edge and is no wider than the reading column.

## Consequences

- **Positive:** The input gains the rail's and margin's width; no dead space sits under the rail. The composer looks the same with the rail and the strip.
- **Negative:** The input's center no longer matches the reading column's when the rail and margin differ in width. On a very wide pane, such as 2560px with panels collapsed, the input is far wider than the text above it.
- **Neutral:** Compact layouts and the StateBar are unchanged. The rail still publishes `--conversation-inset-start` and `--conversation-inset-end` on the page; the composer itself no longer reads them.

## References

- ADR-304 (composer alignment superseded), ADR-311
- `ConversationNavStack`, `DraftAnnotationCards`, `InputArea`
- `specs/conversation-ui/requirements.md` REQ-CONV-014
