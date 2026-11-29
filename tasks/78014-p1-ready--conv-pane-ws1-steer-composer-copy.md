# Conversation pane WS1: composer copy matches steering semantics

Sending while the agent works is a steering message applied at the agent's next step; Stop flushes it immediately. A "queue after the whole turn" mode does not exist. Stop exists only where `canCancelConversationState` is true (not in `awaiting_llm` / `awaiting_continuation`), and `isAgentWorking` also covers `awaiting_continuation`, `awaiting_recovery` and `provisioning`; check the steering copy is truthful in each of those states against the steering drain hooks. The composer still says "Queue follow-up".

## Behavior
- Desktop: while working, placeholder "Steer the agent…"; Send title "Steer (applied at next step) (Enter)", aria-label "Steer" (no key hint in the accessible name).
- Mobile: same, shortened to "Steer…" at <=480px.
- Both: the composer quick action (lightning; pages pass `composerQuickAction`, InputArea receives it as `quickAction`) is hidden whenever `isAgentWorking` is true; states that are neither idle nor working (e.g. error) keep today's behavior.

## Placeholder precedence
Existing `awaiting_llm` ("Preparing request...") and cancelling ("Stopping...") placeholders keep precedence; Steer copy applies only where the composer accepts a steering message.

## Where
- `ui/src/components/InputArea.tsx` (placeholder, Send title/aria-label, quick-action render condition).
- Spec `specs/conversation-ui/requirements.md`: REQ-CONV-003 names queueing twice ("queues the composed message as a follow-up", "send, queue, and cancellation actions") and REQ-CONV-008 names "the follow-up Queue action" twice. Rewrite all four to steering semantics (drain on entering LlmRequesting after a tool round and on entering Idle, including after cancellation; see steering-messages.allium / executor `is_steering_drain_hook`).
- `specs/conversation-ui/executive.md` REQ-CONV-003 row.
- Spec `specs/global-recall/requirements.md` REQ-GR-010: the compact composer action has no idle condition today; add it (only producer is `COORDINATOR_QUICK_ACTION`).

## Done when
InputArea tests assert the new copy and that the quick action is absent whenever `agentWorking` is true.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
