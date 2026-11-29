# Conversation pane WS7: status line leads with working/stuck and context left

Mid-turn the user decides two things from the status bar: is it working or stuck, and how much context is left. Model, effort, Watching/Running, Auto and continuation sit at equal weight today.

## Behavior
- Desktop: order is run state + elapsed, context used / limit, next wake (WS3). Model, effort, sub-agent counts, Watching (subscriptions; REQ-WPV-005 keeps subscription details in the activity disclosure), Auto and the automatic continuation control sit behind one "details" control.
- Mobile: collapsed primary row shows run state + elapsed and context; the rest stays in the existing expanded drawer.
- Coordinator page: question dock stays its own zone above the composer; continuation control joins the status line.

## Investigate
Elapsed counter exists (REQ-WPV-003: exactly one elapsed counter in the StateBar, fed by `phaseStateUpdatedAt`; REQ-WPV-005: the same status projection in Global and ordinary conversation StateBars) but a Coordinator screenshot showed "awaiting LLM response…" with no time. Find whether the coordinator `stateBarExtension` hides it; that would violate REQ-WPV-005.

## Constraint
`specs/work-actions-bar/requirements.md` requires the StateBar PR selector to remain available; moving items behind "details" must not hide it.

## Where
`ui/src/components/StateBar.tsx` / `StateBar.css`, `ui/src/pages/CoordinatorPage.tsx`, `AutomaticContinuationControl.tsx`.

## Depends on
WS3 status item.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
