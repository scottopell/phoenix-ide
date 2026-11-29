# ADR-303: A collapsed system input's summary may wrap to two lines on narrow screens

- **Status:** Accepted; amends ADR-302
- **Date:** 2026-11-29
- **Affects:** REQ-CONV-023a

## Context

ADR-302 collapses each system-generated input to one muted, expandable line at both view densities. The collapsed line names the input's origin and carries a short summary. For an Ember tracking observation that summary is the captured counts plus the captured review topic (REQ-TRACK-005), and the review topic is the one fact a reader scans for.

On a phone-width screen (390px) the origin label and timestamp leave roughly 190px for the summary. A single ellipsized line cuts the summary inside the counts, so the review topic is never visible without expanding the row. The single-line rule, written for desktop widths, defeats the summary's purpose at narrow widths.

## Options considered

1. **Keep one line; reorder or shorten the summary at narrow widths** — topic first, counts dropped. Keeps the row height. A typical topic alone still exceeds the available width, so it would still be cut, and dropping counts hides information that is visible on desktop.
2. **Hide the origin label at narrow widths** — buys about 100px. Still truncates typical topics, and removes the provenance cue REQ-CONV-023a requires.
3. **At narrow widths, move the summary under the origin/time line and allow two lines** — the row grows by about one text line, stays visually muted and collapsed, and the full summary including the topic fits in nearly all cases. Longer summaries still clamp.

## Decision

Option 3. At widths of 768px and below, at either density, the collapsed system-input row places its summary on its own line beneath the origin label and timestamp, clamped to two lines. Above that width the row remains a single line.

## Consequences

- REQ-CONV-023a permits a two-line summary under the origin line at narrow widths; everything else in ADR-302 stands.
- The settled-reading QA harness checks summary line count (one line above 768px, at most two at or below) instead of a single fixed row-height ceiling.
- Rows are taller on phones and small tablets; a short summary that would have fit on one line still sits on its own line at those widths.
