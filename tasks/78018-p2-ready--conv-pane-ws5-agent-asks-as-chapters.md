# Conversation pane WS5: agent asks become navigation chapters

The user wants agent questions (pending or answered) in navigation alongside their own prompts and key replies. Key replies already exist as the `prose` chapter kind.

## Behavior
- New `ask` ChapterKind. Two question mechanisms exist: blocking `ask_user_question` (REQ-AUQ-001..009) and non-blocking Coordinator questions answered outside the transcript (REQ-AUQ-010..013, CoordinatorQuestionDock); both render through QuestionPanel. Default scope: blocking `ask_user_question` only, derived from loaded history. Coordinator questions belong to the Coordinator identity, not the asking transcript (REQ-AUQ-010); their open/answered state lives in the question list API (REQ-AUQ-011/012), and the asking tool_use may be in unloaded or deleted history (REQ-CONV-026). Include them only if sourced from the question list API, as a separate follow-up.
- An answered blocking ask is followed by an answers input persisted by the `UserQuestionResponse` arm in `crates/phoenix-state-machine/src/transition.rs`. Its text depends on who answered ("Here are my answers:" for a user, "The Coordinator answered your questions for the user:" when the source origin is `internal_conversation`), and its origin is the source origin unchanged (`user_api`, `internal_conversation`, `slack_gateway`, ...; see the question-response path in `send_chat_service.rs`). It is not `coordinator_question_reply`. Do not match on text prefix or origin. No structural link is persisted today: the answer message stores only content, a fresh message_id and origin, the ask tool_result is a fixed "Awaiting user response…" text for every outcome, and a dismissal is a hidden `[ask-user-question-dismissed]` marker. So this task includes the backend change: persist a question-resolution reference (ask tool_use id) on the answer input and on the dismissal marker, in the state machine and DB, with wire types and `./dev.py codegen`, and derive answered/dismissed from that reference. Add those crates to Where.
- Dismissed asks (`UserQuestionDismissed`, which persists only a hidden marker) are a third state; define how the nav shows them (e.g. closed, no reply entry). Define which entry the nav shows so an answered ask does not appear twice.
- An ask is a tool_use inside an `agent_turn` unit that may already yield a `prose` chapter with the same `unitIndex` and `messageId`. ConversationNav keys pills by `target.messageId` and scroll-spy by `unitIndex`, so give ask chapters a distinct key and a defined scroll-spy rule instead of colliding.
- Desktop rail: question marker; pending vs answered styling is static history styling, not a live status indicator. REQ-CONV-007 keeps live "working/waiting" status in the StateBar, so name REQ-CONV-007 in the spec rewrite if the marker reflects pending state.
- Mobile strip: same marker; a pending ask is visible on load.

## Where
- `ui/src/conversation/conversationChapters.ts`, `ConversationNav.tsx` pill styles, rail styles (WS4).
- Spec: REQ-CONV-023 chapter kinds and REQ-CONV-026 (lists prompt, prose, context-boundary kinds for its selection rules).

## Depends on
WS4 (78017) for rail styles; the strip pill can ship first.

## Done when
Chapter tests for pending and answered asks; captures on mobile and desktop.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
