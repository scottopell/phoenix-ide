# Conversation pane WS2: machine inputs leave navigation and collapse in transcript

"System input · Ember tracking" and "Sub-agent results" chips crowd user prompts out of the conversation nav, and their cards interrupt reading. The user finds their own messages through the nav to re-ground; these inputs are skipped past.

## Behavior (both platforms)
- Chapters exclude machine-made inputs by typed provenance (`origin.kind`): `subscription_event` (already excluded), `system_generated` (includes "Sub-agent results (N completed)", persisted by `persist_sub_agent_results` in `crates/phoenix-ide/src/runtime/executor.rs`), and `scheduled_reminder`.
- Every other kind stays navigable, including `internal_conversation`, `remote_conversation` and `remote_coordinator`: `internal_conversation` is also the origin of the opening objective of any conversation created by the Coordinator or another conversation (`ProductCreationOrigin::InternalConversation` in `crates/phoenix-db/src/product_creation.rs`), so excluding it would drop that first prompt from nav. `unknown_historical` stays too.
- Exhaustive match, no default branch. Presentation classes in `inputOriginPresentation.ts` (which styles remote kinds as `meta`) are separate from navigability; leave them.
- Transcript: system-input cards render as one muted line (e.g. "system input · Ember tracking · 39 active"), expandable in place. Mobile tap target >= 44px (REQ-CONV-010).
- Mobile top strip gets the same filter automatically.
- The collapsed one-line form applies at both densities, including "Sub-agent results" observations. REQ-CONV-022 requires full fidelity at full density, so rewrite its full-density clause to carve out machine-generated system inputs (expandable to full fidelity). `scheduled_reminder` inputs are not collapsed. Update `specs/conversation-ui/executive.md`.

## Where
- `ui/src/conversation/conversationChapters.ts` (`buildConversationChapters`).
- System-input card rendering in `ui/src/components/MessageComponents.tsx` / `EmberTrackingCard.tsx`.
- Spec: REQ-CONV-023 chapter rule excludes machine-generated inputs (system-generated and scheduled-reminder provenance, plus subscription events) by typed provenance. Say "compact layout" rather than restating a pixel width.
- Spec: Ember tracking observations are `system_generated` (`crates/phoenix-db/src/coordinator_tracking.rs`), and `specs/coordinator-tracking/requirements.md` REQ-TRACK-005 keeps them as navigation stops with compact labels (`emberTrackingLabel`, `conversationChapters.test.ts` "Ember tracking chapters"). Product decision: machine-generated inputs, tracking included, are not navigation stops. Rewrite that REQ-TRACK-005 clause and `specs/coordinator-tracking/executive.md`, and record the decision in a new ADR. Message anchors stay exact.
- The collapsed one-line card must keep captured counts and the optional captured review topic (REQ-TRACK-005). REQ-TRACK-005 also says unknown system inputs keep their generic presentation; the collapsed line becomes that generic presentation, so say so in the rewrite.

## Done when
Chapter tests cover each origin kind, including an `internal_conversation` opening prompt that must remain a chapter; card collapse test; captures show the strip without system chips.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
