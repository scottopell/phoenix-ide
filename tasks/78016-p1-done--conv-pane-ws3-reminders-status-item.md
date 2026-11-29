# Conversation pane WS3: reminders panel becomes a single status item

The RemindersPanel ("50 due · 3 cancelled") sits above the composer at top-level prominence, but the user never inspects it. The one question it should answer: "will this conversation wake itself?"

## Behavior
- Remove the RemindersPanel mount from the conversation composer zone.
- Desktop: one status item. Shows the next scheduled wake when one exists and a due count when due reminders exist (both when both apply); renders nothing only when neither exists. `due` is a terminal already-fired state in reminders.allium, so it is not covered by "scheduled". Click opens a popover with due and scheduled reminders and both actions the panel offers today, cancel and reschedule (REQ-REM-006, revision-checked). Read-only/archived (`readOnly={isArchived || readOnly}`) shows the list with actions disabled; this is a deliberate change from the panel, which hid them. Background refresh keeps the popover or drawer open (REQ-REM-008 expansion-choice clause).
- Failure states: the panel also shows load failure ("Status unavailable"), unconfirmed mutations, action errors and "saved — awaiting refresh". The item stays visible with an unknown/failed state when the list cannot load (showing nothing would falsely say "won't wake itself"); errors and pending mutations stay visible in the popover/drawer.
- Time format: time of day for today, weekday + time within 7 days, short date beyond. `reminderTime.ts` only has full date/time formatting; add a compact formatter with tests. Buckets use the reminder's saved timezone (REQ-REM-003), as `formatReminderTime` does.
- The item appears on every root conversation including /global (Coordinator), as the panel did; check REQ-GR-010's subordinate-surface limits.
- Mobile: collapsed StateBar shows a clock glyph + next wake and/or due count; expanded drawer holds the list (next to the terminal launcher).

## Where
- `ui/src/pages/ConversationPage.tsx` (RemindersPanel mount for root conversations).
- `specs/reminders/executive.md` (describes the collapsible panel).
- `ui/src/components/StateBar.tsx` / `StateBar.css`; reuse `ui/src/reminders/reminderTime.ts`.
- Spec `specs/reminders/requirements.md` REQ-REM-008: due reminders must stay discoverable in the compact summary, and the requirement mandates the shared collapsible-panel interaction that this task replaces; rewrite it explicitly. Rewrite explicitly its clause that schedule details appear only after deliberate expansion, to allow next-wake time and due count collapsed. Keep its other clauses: no client-clock promotion of scheduled reminders to due, background refresh takes no focus and keeps reading position, empty list reserves no row.

## Check first
`useReminderDueNotifications` is already mounted in DesktopLayout. `useReminderRefresh` is called by RemindersPanel, coordinatorQuestions and `useReminderDueNotifications`; keep refresh working for the new status item once the panel is gone.

## Done when
Panel absent from composer zone; status item tests for scheduled / none / due; reminders spec updated.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
