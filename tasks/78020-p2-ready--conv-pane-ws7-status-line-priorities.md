# Conversation pane WS7: status line leads with working/stuck and context left

Mid-turn the user decides two things from the status bar: is it working or stuck, and how much context is left. Model, effort, Watching/Running, Auto and continuation sit at equal weight today.

## Behavior
- Desktop: order is run state + elapsed (including the required `sub-agents (N/M done)` progress label, REQ-CONV-007), the connection chip and heartbeat-watchdog indicator (REQ-WPV-004/005, stay primary), context used / limit, next wake (WS3), and the PR identity/status badge (`specs/pr-association/requirements.md`, REQ-WAB-008) stays visible. Model, effort, Running (count of live Coordinator Bash commands, `GlobalLiveCommands` in `CoordinatorPage.tsx`; not a sub-agent count), Watching (subscriptions; REQ-WPV-005 keeps subscription details in the activity disclosure), Auto and the automatic continuation control sit behind one "details" control.
- Mobile: collapsed primary row keeps the slug/back link and files button, and shows run state + elapsed, context, and the WS3 next-wake/due item (REQ-REM-008 requires due reminders to stay discoverable in the compact summary); the rest stays in the existing expanded drawer.
- Coordinator page: `CoordinatorQuestionDock` keeps its current zone at the top of the page above the transcript; no relocation. `AutomaticContinuationControl` is already in the Coordinator `stateBarExtension.details`; on ordinary conversations it lives in the `ProductConversationPage.tsx` header. Decide whether it moves into the details control there.

## Investigate
Elapsed counter exists (REQ-WPV-003: exactly one elapsed counter in the StateBar, fed by `phaseStateUpdatedAt`; REQ-WPV-005: the same status projection in Global and ordinary conversation StateBars) but a Coordinator screenshot showed "awaiting LLM response…" with no time. Find whether the coordinator `stateBarExtension` hides it; that would violate REQ-WPV-005.

## Constraint
`specs/work-actions-bar/requirements.md` requires the StateBar PR selector to remain available; moving items behind "details" must not hide it.

## Where
`ui/src/components/StateBar.tsx` / `StateBar.css`, `ui/src/pages/CoordinatorPage.tsx`, `ui/src/pages/ProductConversationPage.tsx`, `AutomaticContinuationControl.tsx`.

## Depends on
WS3 status item.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
