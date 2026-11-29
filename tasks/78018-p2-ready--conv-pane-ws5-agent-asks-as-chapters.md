# Conversation pane WS5: agent asks become navigation chapters

The user wants agent questions (pending or answered) in navigation alongside their own prompts and key replies. Key replies already exist as the `prose` chapter kind.

## Behavior
- New `ask` ChapterKind. Two question mechanisms exist: blocking `ask_user_question` (REQ-AUQ-001..009) and non-blocking Coordinator questions answered outside the transcript (REQ-AUQ-010..013, CoordinatorQuestionDock); both render through QuestionPanel. Decide and document which produce chapters (default: both, pending vs answered).
- An ask is a tool_use inside an `agent_turn` unit that may already yield a `prose` chapter with the same `unitIndex` and `messageId`. ConversationNav keys pills by `target.messageId` and scroll-spy by `unitIndex`, so give ask chapters a distinct key and a defined scroll-spy rule instead of colliding.
- Desktop rail: question marker; pending asks styled stronger than answered.
- Mobile strip: same marker; a pending ask is visible on load.

## Where
- `ui/src/conversation/conversationChapters.ts`, `ConversationNav.tsx` pill styles, rail styles (WS4).
- Spec: REQ-CONV-023 chapter kinds.

## Depends on
WS4 (78017) for rail styles; the strip pill can ship first.

## Done when
Chapter tests for pending and answered asks; captures on mobile and desktop.

Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
