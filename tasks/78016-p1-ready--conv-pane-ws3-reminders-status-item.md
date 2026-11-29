# Conversation pane WS3: reminders panel becomes a single status item

The RemindersPanel ("50 due · 3 cancelled") sits above the composer at top-level prominence, but the user never inspects it. The one question it should answer: "will this conversation wake itself?"

## Behavior
- Remove the RemindersPanel mount from the conversation composer zone.
- Desktop: status line shows "next wake HH:MM" when a reminder is scheduled, nothing otherwise. Click opens a popover with due/scheduled reminders and cancel.
- Mobile: collapsed StateBar shows a clock glyph + time when scheduled; expanded drawer holds the list (next to the terminal launcher).

## Where
- `ui/src/pages/ConversationPage.tsx` (RemindersPanel mount for root conversations).
- `ui/src/components/StateBar.tsx` / `StateBar.css`; reuse `ui/src/reminders/reminderTime.ts`.
- `specs/reminders` UI requirements.

## Check first
`useReminderDueNotifications` and `useReminderRefresh` must not depend on the panel being mounted; lift to page level if they do.

## Done when
Panel absent from composer zone; status item tests for scheduled / none / due; reminders spec updated.

Plan: https://claude.ai/artifact/YQKAGZzRCgeWgFRUpTaKZD (private). Audit: https://claude.ai/artifact/15ZfvdhqPTrJ9ko3KshkTB. Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
