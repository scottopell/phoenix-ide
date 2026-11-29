# Conversation pane WS5: agent asks become navigation chapters

The user wants agent questions (pending or answered) in navigation alongside their own prompts and key replies. Key replies already exist as the `prose` chapter kind.

## Behavior
- New `ask` ChapterKind derived from the ask-user tool call / QuestionPanel source.
- Desktop rail: question marker; pending asks styled stronger than answered.
- Mobile strip: same marker; a pending ask is visible on load.

## Where
- `ui/src/conversation/conversationChapters.ts`, `ConversationNav.tsx` pill styles, rail styles (WS4).
- Spec: REQ-CONV-023 chapter kinds.

## Done when
Chapter tests for pending and answered asks; captures on mobile and desktop.

Plan: https://claude.ai/artifact/YQKAGZzRCgeWgFRUpTaKZD (private). Audit: https://claude.ai/artifact/15ZfvdhqPTrJ9ko3KshkTB. Tiers: compact <=1024px, desktop-narrow 1025-1279px, desktop-wide >=1280px.
Verify: vitest for touched components; Ladle fixture + QA captures at 390x844, 1024x768, 1100x800, 1600x1000, light and dark; compare 390px before/after (mobile is the reference layout and must not regress).
