# iOS: status indicator and readable state row (audit Phase 1c)

Every row shows the same 8pt circle with color as the only signal, and the conversation's state row reads like protocol output. Implement the REQ-IOS-024 state indicator and the REQ-IOS-011 wording rules.

## Scope
- `StateDot` and `ConversationRow` in `Views/ConversationListView.swift`; `Views/StateViews.swift`.
- The reason word comes from list data the client already has (`Conversation.stateType`). The ProductConversation presentation does not carry a reason, so a row without state data shows needs-you with no reason. No wire change.
- List order and sections stay as they are.

## Done when
- A fixture list scenario shows every state, including `context_exhausted` both as needs-action (reason "context full") and as done; a grayscale capture keeps them distinct; VoiceOver labels are asserted.
- Fixture captures show one readable status line per state and none duplicating a card.
- Opening a needs-you row (REQ-IOS-011) lands with its card in view.
