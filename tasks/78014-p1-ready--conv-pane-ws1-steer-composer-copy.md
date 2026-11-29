# Conversation pane WS1: composer copy matches steering semantics

Sending while the agent works is a steering message applied at the agent's next step; Stop flushes it immediately. A "queue after the whole turn" mode does not exist. The composer still says "Queue follow-up".

## Behavior
- Desktop: placeholder "Steer the agent…"; Send tooltip/aria "Steer (applied at next step) · Enter" while working.
- Mobile: same, shortened to "Steer…" at <=480px.
- Both: the composer quick action (lightning, `composerQuickAction`) is hidden while the agent is working; shown only when idle.

## Where
- `ui/src/components/InputArea.tsx` (placeholder, Send title/aria-label, quick-action render condition).
- `specs/conversation-ui/requirements.md` REQ-CONV-003 if it names "queue".

## Done when
InputArea tests assert the new copy and that the quick action is absent whenever `agentWorking` is true.

Plan: https://claude.ai/artifact/YQKAGZzRCgeWgFRUpTaKZD (private). Audit: https://claude.ai/artifact/15ZfvdhqPTrJ9ko3KshkTB. Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
