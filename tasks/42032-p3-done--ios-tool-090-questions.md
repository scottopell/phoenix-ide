Part of 04007. Renderers for the question tools as transcript rows: `ask_user_question` (the question and its options, and the answer once given; the live answering stays with QuestionCard), and the coordinator's `post_user_question`, `list_user_questions`, `withdraw_user_question` and `answer_conversation_question`. Cover: pending, answered, withdrawn, error.

## Resolution (2026-12-11)

- **ask_user_question:** the call's card shows each question and its options, and where the ask stands: waiting, answered (chosen options marked, an answer of the user's own shown), dismissed, or refused.
- **The join is structural:**
  - the message that settled an ask names the ask's message in `question_resolution` (REQ-AUQ-014), which the app now decodes;
  - a refused ask has an error result for its call;
  - an ask with neither is shown as waiting, never matched by text.
- **What was chosen** is read from the settling message's own answer lines. That message's bubble is drawn as before.
- **post_user_question:** its card shows the questions; its result says it was posted, as its answer comes later in a message of its own.
- **list_user_questions, withdraw_user_question and answer_conversation_question** get cards from their JSON results. answer_conversation_question's call shows the answers given.
- Fixture `questions`; `QuestionToolTests`.
