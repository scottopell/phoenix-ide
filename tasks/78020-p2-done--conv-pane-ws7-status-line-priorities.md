# Conversation pane WS7: status line leads with working/stuck and context left

Mid-turn the user decides two things from the status bar: is it working or stuck, and how much context is left. Model/effort sits on the desktop identity line at equal weight with run state, and on the Coordinator the Watching/Running/Auto summary sits beside them.

## Behavior
- Desktop: order is run state + elapsed (including the required `sub-agents (N/M done)` progress label, REQ-CONV-007), the single state indicator, which already carries connection precedence, last-known activity and watchdog text in one slot (REQ-WPV-004/005); do not add a separate connection chip, context used / limit, next wake (WS3), and the PR identity/status badge (`specs/pr-association/requirements.md`, REQ-WAB-008) stays visible. Model, effort, Running (count of live Coordinator Bash commands, `GlobalLiveCommands` in `CoordinatorPage.tsx`; not a sub-agent count), Watching (subscriptions; REQ-WPV-005 keeps subscription details in the activity disclosure), Auto and the automatic continuation control sit behind one "details" control. On the Coordinator, the existing `statebar-conversation-extension` toggle becomes the one details control; it absorbs the model/effort/speed control. On ordinary conversations, add the same details control holding only model/effort/speed. Render one generic details toggle and popover independent of `conversationExtension`: on the Coordinator its contents are model/effort/speed, then the current `summary` (Watching/Running/Auto), then the existing `details`; the visible toggle label is "Details", not the summary; `requiresAttention` still auto-opens it. The `composerClearance` measurement runs whenever the control exists, so an ordinary conversation's popover clears a tall composer. Slug/back link, mode label and detail, title, project, branch/base, task title, `StateBarMonitoredBadge`, `StateBarPrBadge` and `ActivePrSelector` stay in the primary lines unchanged. The model dialog launched from details must restore focus to a visible control (the details toggle if the popover closed).
- Mobile: collapsed primary row keeps the slug/back link and files button, and shows run state + elapsed (elapsed never clipped), a non-interactive context readout (percentage text/bar span, no `ContextIndicator` menu, since the collapsed header is `role=button`), and the existing WS3 `ReminderWakeGlyph` (already mounted; keep it; REQ-REM-008); the interactive `ContextIndicator` stays in the expanded drawer's runtime section; the rest stays in the existing expanded drawer.
- Coordinator page: `CoordinatorQuestionDock` keeps its current zone at the top of the page above the transcript; no relocation. `AutomaticContinuationControl` is already in the Coordinator `stateBarExtension.details`; on ordinary conversations it lives in the `ProductConversationPage.tsx` header. Leave it in the `ProductConversationPage` header on ordinary conversations: moving it would require porting the `requiresAttention` auto-open path to satisfy REQ-CONV-024's failure-visibility clause. Out of scope for WS7.

## Investigate
Elapsed counter (REQ-WPV-003) is computed correctly, but `formatWorkingReason` appends it at the end of the label and `#state-text` (`ui/src/index.css`, `max-width: 150px; text-overflow: ellipsis`) and `.statebar-mobile-status` (`StateBar.css`, `max-width: 34vw`/`48vw`) clip it, producing "awaiting LLM response…" on every conversation, not just the Coordinator. Make the elapsed segment non-truncatable (separate span, `flex-shrink: 0`) and truncate only the reason text. `stateBarExtension` does not alter `stateText` on main. Do not change the `llm_requesting` label to match REQ-CONV-007's stale "thinking..." (REQ-WPV-007 governs).

## Constraint
REQ-WAB-012 and REQ-WAB-002 require the StateBar active-PR selector to remain available, and REQ-WAB-008 keeps the compact PR status badge in the StateBar; both stay in the primary line, never behind details.

## Where
`ui/src/components/StateBar.tsx` / `StateBar.css`, `ui/src/index.css` (`#state-text`), `ui/src/pages/CoordinatorPage.tsx`, `ui/src/pages/ProductConversationPage.tsx`, `AutomaticContinuationControl.tsx`.

## Depends on
WS3 status item (merged). WS4 (78017) changes the page grid; StateBar spans the full pane width outside WS4's grid. Re-capture at 1100px after WS4 merges and check the extension popover's `#input-area` / `composerClearance` positioning.

## Sequencing (Wave 2)
ADR numbers are pre-assigned to avoid collisions: ADR-303 is taken (compact system-input summary); WS4 (78017) uses ADR-304, WS6a (78019) ADR-305, WS5 (78018) ADR-306. Each worker adds only its own row to `specs/adrs/README.md` and rebases on conflict.
Merge order on shared files: WS4 lands first. WS5's `conversationChapters.ts` / `ConversationNav.tsx` / REQ-CONV-023 edits and WS7's `ProductConversationPage.tsx` edits rebase onto WS4. `StateBar` stays full pane width, outside WS4's rail/column/margin grid.

## Done when
StateBar tests assert: (a) desktop primary region contains state text with elapsed, `ContextIndicator`, `ReminderWakeStatus`, PR badge/selector, and does not contain the model control until details is opened; (b) compact collapsed row contains state text with elapsed, context readout and reminder glyph, and tapping the context readout expands the bar rather than opening a menu; (c) Coordinator details still contains `AutomaticContinuationControl`, `GlobalActiveWatches`, `GlobalLiveCommands`, and `requiresAttention` still auto-opens it; (d) an ordinary conversation with a tall composer shows the popover above `#input-area`; (e) a 1100px capture of `llm_requesting` at 12s shows the elapsed time.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
