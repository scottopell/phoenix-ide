# ADR-357: Compact status labels use a width budget

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** REQ-CONV-007, REQ-WPV-003/005/007, REQ-REM-008

## Context

At 320 CSS pixels with a long timer, `awaiting LLM response` and `waiting LLM API` clipped in Ember's compact row. `model wait` fit in both Chromium and WebKit. In an ordinary conversation a long reminder summary could leave zero width for the status label.

## Options considered

1. Ellipsize the full activity text in the compact row.
2. Add a second row for longer labels and details.
3. Use short labels in one row and keep full detail in the status drawer.

## Decision

Limit compact status labels to 14 characters including spaces, with 10 to 12 as the copy target. Budget 90 CSS pixels for the label and at least 50 for the separately sized timer when present. At phone widths a reminder uses an icon, giving the status priority. The compact label reflects observed activity, including the distinction between an in-flight request awaiting its first token and a streaming response.

The runtime drawer retains detailed status text, the retry modifier and the last observed activity during reconnect. A frozen elapsed value is shown with its owning activity in the details.

## Consequences

Short labels fit beside elapsed time on phones and can be checked independently of long details. Opening the drawer exposes the full wording and retry context.
