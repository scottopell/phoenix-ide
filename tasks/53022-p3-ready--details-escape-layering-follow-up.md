# Status-line Details: Escape layering and test gaps

Follow-up to the status-line work (task 78020, PR #1237, merged as a50e8981b). The two Escape
defects come from the independent review of that PR. They were checked here by reading the merged
code, not reproduced again.

## 1. A document-level Escape dialog over Details: one Escape closes both

`StateBar` closes Details from a `document` bubble-phase `keydown` listener. `ShortcutHelpPanel`
listens on the same node and phase. Its `stopPropagation()` does not stop other listeners on
`document`. Details was opened first, so its listener runs first; focus is normally on body, so the
`role="dialog"` check, which looks only at the event target, does not see the panel. The panel does
not check `defaultPrevented`, so both close.

Other components with the same kind of `document` Escape listener and no `defaultPrevented` check
include `ConfirmDialog`, `RenameDialog` and `SettingsDropdown`. Which of them can be open over
Details needs checking.

Expected: Escape closes only the topmost layer; the next Escape closes Details; the route stays.

## 2. Coordinator: reminder popover open, focus on body, Escape closes Details underneath

`ReminderWakeStatus` handles Escape through React `onKeyDown` on its own anchor, so an Escape
targeted at body never reaches it. With Details open, `StateBar`'s document listener accepts a body
target and closes Details, leaving the reminder popover open.

Expected: the reminder popover closes first and Details stays open.

## 3. Three surviving unit mutants

The review of PR #1237's merged head (870322633) reports three mutants that the unit tests do not
kill. The review text was not available when this task was written, so the mutants are not listed
here. Get them from that review before starting, and add a test that kills each one.

## Direction

Prefer one shared layering mechanism over another per-component check. `topmostEscape.ts` was a
single-owner registration rather than a stack when Details was built, which is why Details does not
use it; check its current form first. Keep these properties: Escape with focus on body closes
Details without leaving the conversation, and the rail hover card takes the first Escape.

## Done when

- Tests with the real global shortcut cover 1 and 2, fail on a50e8981b, and assert which layer
  closed, that the other stayed open, and that the route did not change.
- Both are checked in Chromium and WebKit.
- The three mutants in 3 each fail a test.
