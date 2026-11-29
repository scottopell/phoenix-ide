# Conversation pane WS2: machine inputs leave navigation and collapse in transcript

"System input · Ember tracking" and "Sub-agent results" chips crowd user prompts out of the conversation nav, and their cards interrupt reading. The user finds their own messages through the nav to re-ground; these inputs are skipped past.

## Behavior (both platforms)
- Chapters exclude machine-made inputs by typed provenance (`origin.kind`): `system_generated`, `scheduled_reminder`, `internal_conversation` results, `subscription_event` (already excluded). Keep user words arriving another way: `user_api`, `coordinator_question_reply`, `slack_gateway`, remote user origins. Confirm each remaining origin kind explicitly; no default branch.
- Transcript: system-input cards render as one muted line (e.g. "system input · Ember tracking · 39 active"), expandable in place. Mobile tap target >= 44px (REQ-CONV-010).
- Mobile top strip gets the same filter automatically.

## Where
- `ui/src/conversation/conversationChapters.ts` (`buildConversationChapters`).
- System-input card rendering in `ui/src/components/MessageComponents.tsx` / `EmberTrackingCard.tsx`.
- Spec: REQ-CONV-023 chapter rule becomes "every user-authored prompt" defined by typed provenance.

## Done when
Chapter tests cover each origin kind; card collapse test; captures show the strip without system chips.

Plan: https://claude.ai/artifact/YQKAGZzRCgeWgFRUpTaKZD (private). Audit: https://claude.ai/artifact/15ZfvdhqPTrJ9ko3KshkTB. Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
