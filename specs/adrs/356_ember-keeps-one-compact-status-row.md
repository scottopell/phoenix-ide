# ADR-356: Ember keeps one compact status row

- **Status:** Accepted; partially supersedes ADR-355
- **Date:** 2026-12-03
- **Affects:** REQ-REM-008, REQ-CONV-007

## Context

ADR-355 placed context usage and reminder status on a second row on narrow phones. The user asked to keep one row and chose an icon for reminder status and a Files action in the drawer.

## Options considered

1. Put context usage and reminders on a second row when an indicator is visible.
2. Shorten the run-state label to make room for the wake summary and Files.
3. Use an icon for reminder status and put Files and the wake summary in the drawer.

## Decision

Use option 3 on Ember's compact layout. Keep the name, run state, elapsed time and context usage on one row. An icon signals a reminder state that needs attention or has a scheduled wake. The drawer shows the count and wake time and includes the project files action when files are available. Reminder acceptance continues to determine the due count under ADR-355.

## Consequences

The compact row uses less horizontal space. Reading the wake time or browsing project files takes one additional tap from the collapsed footer.
